//! `agentcfg doctor`: checks what a sync needs and what can make a harness ignore it.

use crate::apply::{State, compare};
use crate::config::{Config, Harness, Paths};
use crate::git::Repo;
use crate::harness::Plan;
use crate::secrets::Secrets;
use crate::service::{SERVICE, TIMER, lingering, systemctl};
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
        println!("  ok    {}", text.as_ref());
    }
    fn warn(&self, text: impl AsRef<str>) {
        println!("  warn  {}", text.as_ref());
    }
    fn fail(&mut self, text: impl AsRef<str>) {
        self.failed = true;
        println!("  FAIL  {}", text.as_ref());
    }
}

/// Returns false if something is broken.
pub fn run(paths: &Paths) -> Result<bool> {
    let mut report = Report::default();
    println!("Sync");
    let config = match Config::load(paths) {
        Ok(config) => config,
        Err(e) => {
            report.fail(format!("{e:#}"));
            return Ok(false);
        }
    };
    check_sync(paths, &config, &mut report);
    println!("Service");
    check_service(&mut report);
    println!("Harnesses");
    check_harnesses(paths, &config, &mut report)?;
    Ok(!report.failed)
}

fn check_sync(paths: &Paths, config: &Config, report: &mut Report) {
    match Repo::open(config, paths).and_then(|repo| repo.fetch()) {
        Ok(commit) => report.ok(format!(
            "git remote answers, newest commit {}",
            &commit[..8]
        )),
        Err(e) => report.fail(format!("{e:#}")),
    }
    let file = paths.secrets();
    if let Ok(meta) = std::fs::metadata(&file)
        && meta.permissions().mode() & 0o077 != 0
    {
        let file = paths.show(&file);
        report.warn(format!("others can read {file}: run `chmod 600 {file}`"));
    }
    let state = match State::load(paths) {
        Ok(state) => state,
        Err(e) => return report.fail(format!("{e:#}")),
    };
    if let Some(error) = &state.last_error {
        report.fail(format!("last sync: {error}"));
    }
    if state.commit.is_none() {
        return report.fail("nothing synced yet: run `agentcfg sync`");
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
                report.ok("files match the last synced commit");
            } else if !outcome.changes.is_empty() {
                report.warn(format!(
                    "{} local change(s) for the next sync to undo: see `agentcfg diff`",
                    outcome.changes.len()
                ));
            }
        }
    }
}

fn check_service(report: &mut Report) {
    match systemctl(&["is-active", TIMER]) {
        Ok(_) => report.ok("timer is running"),
        Err(e) => report.fail(format!("timer is not running: {e:#}")),
    }
    if let Ok(result) = systemctl(&["show", SERVICE, "--property=Result", "--value"])
        && result != "success"
    {
        report.fail(format!(
            "last run ended with {result}: see `journalctl --user -u agentcfg`"
        ));
    }
    match lingering() {
        Some(true) => report.ok("keeps running after logout"),
        Some(false) => report.warn(
            "stops when you log out: on a server, run `sudo loginctl enable-linger \"$(id -un)\"`",
        ),
        None => report.warn("could not tell whether user services survive logout"),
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
            report.warn(format!("{program} is not on PATH"));
            continue;
        };
        if harness == Harness::Opencode
            && version
                .trim_start_matches(|c: char| !c.is_ascii_digit())
                .starts_with("1.")
        {
            report.fail(format!(
                "{version}: OpenCode 1.x is not supported, install 2.x"
            ));
            continue;
        }
        report.ok(format!("{program}: {version}"));
        if harness == Harness::Codex {
            for home in &config.homes.codex {
                let home = paths.expand(home)?;
                if home.join("AGENTS.override.md").exists() {
                    let file = paths.show(&home.join("AGENTS.override.md"));
                    report.warn(format!("{file} hides the synced AGENTS.md"));
                }
                let hooks = home.join("hooks.json");
                if state.manages(&hooks) {
                    match untrusted_hooks(&home, &hooks) {
                        Ok(0) => report.ok("codex trusts the synced hooks"),
                        Ok(count) => report.warn(format!(
                            "codex skips {count} hook(s) until you approve them: open codex and run /hooks"
                        )),
                        Err(e) => report.warn(format!("could not check codex hook approval: {e:#}")),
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
    let mut stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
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
            let line = receive.recv_timeout(left).context("codex did not answer")?;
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
        .context("unexpected answer from codex")?;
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
