//! Implements `agentcfg doctor`, which checks what a sync needs and what makes a harness ignore it.

use crate::apply::{State, compare};
use crate::config::{Config, Harness, Paths};
use crate::count;
use crate::git::Repo;
use crate::harness::Plan;
use crate::preview::{BOLD, GREEN, RED, YELLOW, paint};
use crate::secrets::Secrets;
use crate::service::{self, SERVICE, TIMER, lingering, systemctl};
use anstream::println;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Report {
    failed: bool,
}

impl Report {
    fn ok(&self, text: impl AsRef<str>) {
        println!("  {}       {}", paint(GREEN, "OK"), text.as_ref());
    }
    fn warn(&self, text: impl AsRef<str>) {
        println!("  {}  {}", paint(YELLOW, "Warning"), text.as_ref());
    }
    fn fail(&mut self, text: impl AsRef<str>) {
        self.failed = true;
        println!("  {}    {}", paint(RED, "Error"), text.as_ref());
    }
}

/// Returns false if something is broken.
pub fn run(paths: &Paths) -> Result<bool> {
    let mut report = Report::default();
    println!("{}", paint(BOLD, "Sync"));
    let config = match Config::load(paths) {
        Ok(config) => config,
        Err(e) => {
            report.fail(format!("{e:#}"));
            return Ok(false);
        }
    };
    check_sync(paths, &config, &mut report);
    println!("{}", paint(BOLD, "Background sync"));
    check_service(paths, &mut report);
    println!("{}", paint(BOLD, "Harnesses"));
    check_harnesses(paths, &config, &mut report)?;
    Ok(!report.failed)
}

fn check_sync(paths: &Paths, config: &Config, report: &mut Report) {
    match Repo::open(config, paths).and_then(|repo| repo.fetch()) {
        Ok(commit) => report.ok(format!(
            "Reached the config repo. The newest commit is {}.",
            &commit[..8]
        )),
        Err(e) => report.fail(format!("{e:#}")),
    }
    let file = paths.secrets();
    if let Ok(meta) = std::fs::metadata(&file)
        && meta.permissions().mode() & 0o077 != 0
    {
        let file = paths.show(&file);
        report.warn(format!(
            "Other users can read {file}. Run `chmod 600 {file}`."
        ));
    }
    let state = match State::load(paths) {
        Ok(state) => state,
        Err(e) => return report.fail(format!("{e:#}")),
    };
    if let Some(error) = &state.last_error {
        report.fail(format!("The last sync failed: {error}"));
    }
    if state.commit.is_none() {
        return report.fail("Nothing synced yet. Run `agentcfg sync`.");
    }
    // Another command may have been stopped halfway.
    if let Some(commit) = &state.commit
        && let Err(e) = Repo::open(config, paths).and_then(|repo| repo.checkout(commit))
    {
        return report.fail(format!("{e:#}"));
    }
    let plan = Secrets::load(&paths.secrets()).and_then(|s| Plan::build(paths, config, &s));
    match plan {
        Err(e) => report.fail(format!("{e:#}")),
        Ok(plan) => {
            for warning in &plan.warnings {
                report.warn(warning);
            }
            let outcome = compare(&plan, &state);
            for (path, problem) in &outcome.problems {
                report.fail(format!("{}: {problem}", paths.show(path)));
            }
            if outcome.problems.is_empty() && outcome.changes.is_empty() {
                report.ok(match outcome.kept.len() {
                    0 => "Files match the last synced commit.".to_string(),
                    number => format!(
                        "Files match the last synced commit, except for {}. To share, run `agentcfg upload`.",
                        count(number as i64, "local edit")
                    ),
                });
            } else if !outcome.changes.is_empty() {
                report.warn(format!(
                    "The next sync will undo {}. Run `agentcfg diff` to see them.",
                    count(outcome.changes.len() as i64, "local change")
                ));
            }
        }
    }
}

fn check_service(paths: &Paths, report: &mut Report) {
    match systemctl(&["is-active", TIMER]) {
        Ok(_) => report.ok("Background sync is on."),
        Err(_) => report.fail(format!(
            "Background sync is off. {}",
            service::how_to_turn_on(paths)
        )),
    }
    if let Ok(result) = systemctl(&["show", SERVICE, "--property=Result", "--value"])
        && result != "success"
    {
        report.fail(format!(
            "The last background sync failed ({result}). Run `journalctl --user -u agentcfg` to see why."
        ));
    }
    match lingering() {
        Some(true) => report.ok("Background sync keeps running after you log out."),
        Some(false) => report.warn(format!(
            "Background sync stops when you log out. To keep it on, {}.",
            service::how_to_linger()
        )),
        None => {
            report.warn("Couldn't check whether background sync keeps running after you log out.")
        }
    }
}

fn check_harnesses(paths: &Paths, config: &Config, report: &mut Report) -> Result<()> {
    let state = State::load(paths).unwrap_or_default();
    for (harness, program) in [
        (Harness::Claude, "claude"),
        (Harness::Codex, "codex"),
        (Harness::Antigravity, "agy"),
        (Harness::Opencode, "opencode"),
    ] {
        if !config.has(harness) {
            continue;
        }
        let Some(version) = version(program) else {
            report.warn(format!("Couldn't find `{program}`. Install it, or remove it from `harnesses` in your settings."));
            continue;
        };
        if harness == Harness::Opencode
            && version
                .trim_start_matches(|c: char| !c.is_ascii_digit())
                .starts_with("1.")
        {
            report.fail(format!("{version} isn't supported. Install OpenCode 2."));
            continue;
        }
        report.ok(format!("Found `{program}`: {version}"));
        if harness == Harness::Codex {
            for home in &config.homes.codex {
                let home = paths.expand(home)?;
                if home.join("AGENTS.override.md").exists() {
                    let file = paths.show(&home.join("AGENTS.override.md"));
                    report.warn(format!(
                        "{file} hides the synced instructions. Remove it to use them."
                    ));
                }
                let hooks = home.join("hooks.json");
                if state.manages(&hooks) {
                    match untrusted_hooks(&home, &hooks) {
                        Ok(0) => report.ok("Codex runs all synced hooks."),
                        Ok(number) => report.warn(format!(
                            "Codex is skipping {}. Open Codex and run /hooks to approve.",
                            count(number as i64, "new or changed hook")
                        )),
                        Err(e) => report.warn(format!(
                            "Couldn't check whether Codex runs the synced hooks: {e:#}"
                        )),
                    }
                }
            }
        }
    }
    Ok(())
}

fn version(program: &str) -> Option<String> {
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    Some(
        text.lines()
            .next()
            .unwrap_or("unknown version")
            .trim()
            .to_string(),
    )
}

/// Asks Codex itself, because trust is stored against a hash that Codex computes.
fn untrusted_hooks(home: &Path, file: &Path) -> Result<usize> {
    let mut child = Command::new("codex")
        .arg("app-server")
        .env("CODEX_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().context("Couldn't talk to Codex")?;
    let stdout = child.stdout.take().context("Couldn't talk to Codex")?;
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let mut ask = || -> Result<Value> {
        let client = json!({ "name": "agentcfg", "version": env!("CARGO_PKG_VERSION") });
        for message in [
            json!({ "id": 1, "method": "initialize", "params": { "clientInfo": client } }),
            json!({ "method": "initialized" }),
            json!({ "id": 2, "method": "hooks/list", "params": { "cwds": ["/"] } }),
        ] {
            writeln!(stdin, "{message}")?;
        }
        stdin.flush()?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = receive.recv_timeout(left).context("Codex didn't answer")?;
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["id"] == 2 {
                if let Some(error) = message.get("error") {
                    bail!("{error}");
                }
                return Ok(message);
            }
        }
    };
    let answer = ask();
    let _ = child.kill();
    let _ = child.wait();
    let answer = answer?;
    let hooks = answer["result"]["data"][0]["hooks"]
        .as_array()
        .context("Couldn't read the answer from Codex")?;
    let file = file.canonicalize()?;
    Ok(hooks
        .iter()
        .filter(|hook| {
            let source = hook["sourcePath"].as_str().map(Path::new);
            source.and_then(|s| s.canonicalize().ok()).as_ref() == Some(&file)
                && !matches!(hook["trustStatus"].as_str(), Some("trusted" | "managed"))
        })
        .count())
}
