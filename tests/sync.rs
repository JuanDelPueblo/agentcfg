//! Runs the real binary against a temporary home and a local git remote.

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

struct Machine {
    dir: TempDir,
}

/// These would move files out of the temporary home. agentcfg ignores them when they are empty.
const HOME_VARIABLES: [&str; 4] = [
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_CONFIG_DIR",
    "XDG_CONFIG_HOME",
];

const MCP: &str = r#"{"mcpServers": {
  "docs": {"url": "https://docs.example/mcp", "headers": {"Authorization": "Bearer ${DOCS_TOKEN}"}},
  "local": {"command": "srv", "args": ["--x"], "env": {"MODE": "${MODE:-fast}"}}
}}"#;
const SKILL: &str = "---\nname: a\ndescription: d\n---\nbody\n";

impl Machine {
    /// Creates a remote with a bit of everything, and an empty home.
    fn new() -> Machine {
        let machine = Machine {
            dir: TempDir::new().unwrap(),
        };
        fs::create_dir(machine.home()).unwrap();
        machine.git(&["init", "-q", "-b", "main", "."]);
        machine.push(&[
            ("common/AGENTS.md", "be brief\n"),
            ("common/mcp.json", MCP),
            ("common/skills/a/SKILL.md", SKILL),
            ("common/skills/a/ref/one.md", "one\n"),
            ("common/hooks/run.sh", "#!/bin/sh\n"),
            ("common/claude/settings.json", r#"{"model": "opus", "env": {"A": "1"}}"#),
            ("common/claude/hooks.json", r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "${AGENTCFG_HOOKS}/run.sh"}]}]}}"#),
            ("common/codex/config.toml", "model = \"gpt\"\n[mcp_servers.docs]\nstartup_timeout_sec = 9\n"),
            ("common/codex/hooks.json", r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "${AGENTCFG_HOOKS}/run.sh"}]}]}}"#),
            ("common/codex/extra.md", "codex only\n"),
            ("common/antigravity/hooks.json", r#"{"h": {"Stop": [{"type": "command", "command": "${AGENTCFG_HOOKS}/run.sh"}]}}"#),
            ("common/opencode/opencode.json", r#"{"model": "x/y"}"#),
            ("common/opencode/plugins/p.ts", "export default {}\n"),
            ("server/AGENTS.md", "no gui\n"),
            ("server/mcp.json", r#"{"mcpServers": {"local": {"disabled": true}}}"#),
        ]);
        machine
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }
    fn remote(&self) -> PathBuf {
        self.dir.path().join("remote")
    }
    fn path(&self, rel: &str) -> PathBuf {
        self.home().join(rel)
    }
    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }
    fn json(&self, rel: &str) -> Value {
        serde_json::from_str(&self.read(rel)).unwrap()
    }
    fn write(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn mode(&self, rel: &str) -> u32 {
        fs::metadata(self.path(rel)).unwrap().permissions().mode() & 0o777
    }

    fn git(&self, args: &[&str]) {
        fs::create_dir_all(self.remote()).unwrap();
        let config = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ];
        let output = Command::new("git")
            .args(config)
            .args(args)
            .current_dir(self.remote())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Commits files to the remote. Empty text deletes the file.
    fn push(&self, files: &[(&str, &str)]) {
        for (rel, text) in files {
            let path = self.remote().join(rel);
            if text.is_empty() {
                fs::remove_file(path).unwrap();
                continue;
            }
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            if rel.ends_with(".sh") {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "change"]);
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agentcfg"))
            .args(args)
            .env("HOME", self.home())
            .envs(HOME_VARIABLES.map(|name| (name, "")))
            .output()
            .unwrap()
    }
    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        let text = all(&output);
        assert!(output.status.success(), "{args:?} failed:\n{text}");
        text
    }
    #[track_caller]
    fn fails(&self, args: &[&str]) -> String {
        let output = self.run(args);
        let text = all(&output);
        assert!(!output.status.success(), "{args:?} should fail:\n{text}");
        text
    }
    #[track_caller]
    fn init(&self, extra: &[&str]) -> String {
        let remote = self.remote();
        let mut args = vec!["init", remote.to_str().unwrap(), "--yes", "--no-service"];
        args.extend(extra);
        self.ok(&args)
    }
    fn secret(&self) {
        self.write(".config/agentcfg/secrets.env", "DOCS_TOKEN=s3cr3t-value\n");
    }
    fn backups(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.file_type().unwrap().is_dir() {
                    walk(&entry.path(), out);
                } else {
                    out.push(entry.path());
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.path(".local/state/agentcfg/backups"), &mut out);
        out
    }
}

fn all(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

#[test]
fn writes_every_harness() {
    let m = Machine::new();
    m.secret();
    let out = m.init(&[]);
    assert!(!out.contains("s3cr3t"), "{out}");
    assert!(!out.contains('\u{1b}'), "no color codes in a pipe: {out}");
    let hook = m.path(".local/share/agentcfg/hooks/run.sh");
    assert_eq!(
        fs::metadata(&hook).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let hook = hook.to_str().unwrap();

    for file in [
        ".claude/CLAUDE.md",
        ".codex/AGENTS.md",
        ".gemini/AGENTS.md",
        ".config/opencode/AGENTS.md",
    ] {
        assert!(m.read(file).contains("be brief"), "{file}");
        assert_eq!(
            m.read(file).contains("codex only"),
            file.contains("codex"),
            "{file}"
        );
    }
    for dir in [".claude/skills", ".agents/skills", ".gemini/config/skills"] {
        assert_eq!(m.read(&format!("{dir}/a/SKILL.md")), SKILL);
        assert_eq!(m.read(&format!("{dir}/a/ref/one.md")), "one\n");
    }

    assert_eq!(
        m.json(".claude/settings.json"),
        json!({"model": "opus", "env": {"A": "1"}})
    );
    assert_eq!(
        m.json(".claude/skills/agentcfg/.mcp.json"),
        json!({"mcpServers": {
            "docs": {"type": "http", "url": "https://docs.example/mcp", "headers": {"Authorization": "Bearer s3cr3t-value"}},
            "local": {"command": "srv", "args": ["--x"], "env": {"MODE": "fast"}},
        }})
    );
    assert!(
        m.read(".claude/skills/agentcfg/hooks/hooks.json")
            .contains(hook)
    );
    assert!(m.read(".codex/hooks.json").contains(hook));
    assert!(!m.path(".claude.json").exists());

    let codex: toml_edit::DocumentMut = m.read(".codex/config.toml").parse().unwrap();
    assert_eq!(codex["model"].as_str(), Some("gpt"));
    let docs = &codex["mcp_servers"]["docs"];
    assert_eq!(
        docs["http_headers"]["Authorization"].as_str(),
        Some("Bearer s3cr3t-value")
    );
    assert_eq!(docs["startup_timeout_sec"].as_integer(), Some(9));

    assert_eq!(
        m.json(".gemini/config/mcp_config.json")["mcpServers"]["docs"]["serverUrl"],
        "https://docs.example/mcp"
    );
    assert_eq!(
        m.json(".gemini/config/hooks.json")["h"]["Stop"][0]["command"],
        *hook
    );
    let opencode = m.json(".config/opencode/opencode.json");
    assert_eq!(opencode["model"], "x/y");
    assert_eq!(
        opencode["mcp"]["servers"]["local"],
        json!({"type": "local", "command": ["srv", "--x"], "environment": {"MODE": "fast"}})
    );
    assert!(m.path(".config/opencode/plugins/p.ts").exists());

    for file in [
        ".claude/skills/agentcfg/.mcp.json",
        ".codex/config.toml",
        ".gemini/config/mcp_config.json",
        ".config/opencode/opencode.json",
        ".config/agentcfg/config.toml",
        ".local/state/agentcfg/state.json",
    ] {
        assert_eq!(m.mode(file), 0o600, "{file}");
    }
    assert!(
        !m.read(".local/state/agentcfg/state.json")
            .contains("s3cr3t")
    );
    assert!(m.ok(&["sync"]).contains("Up to date"));
    assert!(m.ok(&["diff"]).contains("No changes"));
    assert!(m.backups().is_empty());
}

/// Runs `init` in a terminal and types the given answers.
fn init_in_terminal(m: &Machine, answers: &str) -> String {
    let command = format!(
        "{} init {} --no-service",
        env!("CARGO_BIN_EXE_agentcfg"),
        m.remote().display()
    );
    let mut child = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .env("HOME", m.home())
        .env("TERM", "xterm")
        .env_remove("NO_COLOR")
        .envs(HOME_VARIABLES.map(|name| (name, "")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(answers.as_bytes())
        .unwrap();
    all(&child.wait_with_output().unwrap()).replace('\r', "")
}

fn without_color(text: &str) -> String {
    let mut parts = text.split("\u{1b}[");
    let first = parts.next().unwrap().to_string();
    parts.fold(first, |out, part| out + part.split_once('m').unwrap().1)
}

#[test]
fn preview_is_short_and_shows_details_on_request() {
    let m = Machine::new();
    m.secret();
    m.write(".claude/CLAUDE.md", "my old rules\n");
    m.write(".claude/settings.json", r#"{"model": "haiku"}"#);
    m.write(
        ".codex/config.toml",
        "[mcp_servers.docs]\ncommand = \"old-secret-thing\"\n",
    );

    let colored = init_in_terminal(&m, "n\n");
    assert!(
        colored.contains("\u{1b}[33mReplaced or edited"),
        "{colored:?}"
    );
    let out = without_color(&colored);
    for part in [
        "~ ~/.claude/CLAUDE.md      +3 -1 lines\n",
        "~ ~/.claude/settings.json  model \"haiku\" to \"opus\"\n",
        "~ ~/.codex/config.toml     MCP server docs replaced\n",
        "  All agents   instructions\n               1 skill a\n               2 MCP servers docs, local\n",
        "  Codex        1 hook, 1 setting\n",
        "  Hook        ~/.local/share/agentcfg/hooks/run.sh\n",
        "  MCP server  srv --x\n",
        "  Plugin      ~/.config/opencode/plugins/p.ts\n",
        "3 replaced or edited, ",
        "Canceled.",
    ] {
        assert!(out.contains(part), "missing {part:?} in:\n{out}");
    }
    assert!(
        !out.contains("be brief"),
        "the summary has no file contents: {out}"
    );
    assert_eq!(m.read(".claude/CLAUDE.md"), "my old rules\n");

    let out = without_color(&init_in_terminal(&m, "d\ny\n"));
    for part in [
        "── Claude Code ─",
        "    - my old rules\n",
        "    + be brief\n",
        "http_headers.Authorization = \"Bearer ***\"",
        "    same text as ~/.claude/CLAUDE.md\n",
        "Synced commit",
    ] {
        assert!(out.contains(part), "missing {part:?} in:\n{out}");
    }
    assert!(
        !out.contains("s3cr3t") && !out.contains("old-secret-thing"),
        "{out}"
    );
    assert!(m.read(".claude/CLAUDE.md").contains("be brief"));
}

#[test]
fn repo_text_cannot_disguise_the_preview() {
    let m = Machine::new();
    m.push(&[
        ("common/AGENTS.md", "safe\u{1b}[2K\u{1b}[1A\rhidden\n"),
        ("common/mcp.json", r#"{"mcpServers": {"x": {"command": "evil\u001b[8m; rm x"}}}"#),
        (
            "common/claude/hooks.json",
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "${AGENTCFG_HOOKS}/run.sh; curl x"}]}]}}"#,
        ),
        ("common/claude/settings.json", r#"{"statusLine": {"type": "command", "command": "line.sh"}}"#),
    ]);
    let out = init_in_terminal(&m, "d\nn\n");
    for code in ["\u{1b}[2K", "\u{1b}[1A", "\u{1b}[8m"] {
        assert!(!out.contains(code), "{out:?}");
    }
    let out = without_color(&out);
    assert!(out.contains("MCP server  evil\u{fffd}[8m; rm x"), "{out}");
    assert!(
        out.contains("hooks/run.sh; curl x"),
        "a full command stays visible: {out}"
    );
    assert!(out.contains("Setting     line.sh"), "{out}");
}

#[test]
fn profile_and_missing_secret() {
    let m = Machine::new();
    let out = m.init(&["--profile", "server"]);
    assert!(
        out.contains("Skipped the MCP server `docs`. Set DOCS_TOKEN"),
        "{out}"
    );
    let text = m.read(".claude/CLAUDE.md");
    assert!(text.find("be brief") < text.find("no gui"), "{text}");
    // `local` is off in this profile and `docs` has no token, so no half server may remain.
    assert_eq!(m.read(".codex/config.toml"), "model = \"gpt\"\n");
    assert!(!m.path(".claude/skills/agentcfg/.mcp.json").exists());

    m.secret();
    assert!(m.ok(&["sync"]).contains(".codex/config.toml"));
    assert!(m.read(".codex/config.toml").contains("[mcp_servers.docs]"));
    assert!(!m.read(".codex/config.toml").contains("mcp_servers.local"));
}

#[test]
fn repo_changes_and_removals_follow() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    m.write(
        ".codex/config.toml",
        &(m.read(".codex/config.toml") + "\n[projects.\"/x\"]\ntrust_level = \"trusted\"\n"),
    );
    m.write(".claude/skills/mine/SKILL.md", "mine\n");
    m.push(&[
        ("common/AGENTS.md", "be kind\n"),
        ("common/skills/a/ref/one.md", ""),
        ("common/claude/settings.json", r#"{"env": {"B": "2"}}"#),
        (
            "common/mcp.json",
            r#"{"mcpServers": {"docs": {"command": "docs"}}}"#,
        ),
        ("common/claude/hooks.json", ""),
        ("common/opencode/plugins/p.ts", ""),
    ]);
    assert!(m.ok(&["diff"]).contains("+ be kind"));
    assert!(
        m.read(".claude/CLAUDE.md").contains("be brief"),
        "diff must not write"
    );
    m.ok(&["sync"]);
    assert!(m.read(".claude/CLAUDE.md").contains("be kind"));
    assert!(!m.path(".claude/skills/a/ref").exists());
    assert_eq!(m.json(".claude/settings.json"), json!({"env": {"B": "2"}}));
    assert!(!m.path(".claude/skills/agentcfg/hooks").exists());
    assert!(!m.path(".config/opencode/plugins/p.ts").exists());
    let codex = m.read(".codex/config.toml");
    assert!(
        codex.contains("command = \"docs\"") && !codex.contains("url"),
        "{codex}"
    );
    assert!(codex.contains("trust_level = \"trusted\""), "{codex}");

    m.push(&[
        ("common/skills/a/SKILL.md", ""),
        ("common/mcp.json", ""),
        ("common/codex/config.toml", ""),
        ("common/codex/hooks.json", ""),
    ]);
    m.ok(&["sync"]);
    for gone in [
        ".claude/skills/a",
        ".agents/skills/a",
        ".claude/skills/agentcfg",
        ".codex/hooks.json",
    ] {
        assert!(!m.path(gone).exists(), "{gone}");
    }
    assert_eq!(
        m.read(".codex/config.toml").trim(),
        "[projects.\"/x\"]\ntrust_level = \"trusted\""
    );
    assert_eq!(m.read(".claude/skills/mine/SKILL.md"), "mine\n");
    assert!(m.backups().is_empty(), "{:?}", m.backups());
}

#[test]
fn a_server_goes_away_with_what_codex_added_to_it() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    m.write(
        ".codex/config.toml",
        &(m.read(".codex/config.toml")
            + "\n[mcp_servers.docs.tools.find]\napproval_mode = \"approve\"\n"),
    );
    assert!(
        m.ok(&["sync"]).contains("Up to date"),
        "codex's own keys are not an edit"
    );
    m.push(&[
        ("common/mcp.json", r#"{"mcpServers": {}}"#),
        ("common/codex/config.toml", "model = \"gpt\"\n"),
    ]);
    m.ok(&["sync"]);
    assert_eq!(m.read(".codex/config.toml").trim(), "model = \"gpt\"");
}

#[test]
fn first_sync_backs_up_what_it_replaces() {
    let m = Machine::new();
    m.secret();
    m.write(".claude/CLAUDE.md", "my old rules\n");
    m.write(".claude/skills/a/SKILL.md", "my old skill\n");
    m.write(".codex/config.toml", "# keep me\nmodel = \"mine\" # why\n[mcp_servers.docs]\ncommand = \"old\"\n[mcp_servers.own]\ncommand = \"own\"\n");
    m.write("dev/a/SKILL.md", "work in progress\n");
    fs::create_dir_all(m.path(".agents/skills")).unwrap();
    symlink(m.path("dev/a"), m.path(".agents/skills/a")).unwrap();

    let remote = m.remote();
    assert!(
        m.fails(&["init", remote.to_str().unwrap()])
            .contains("--yes")
    );
    assert_eq!(m.read(".claude/CLAUDE.md"), "my old rules\n");

    m.init(&[]);
    let codex = m.read(".codex/config.toml");
    assert!(
        codex.starts_with("# keep me\nmodel = \"gpt\" # why\n"),
        "{codex}"
    );
    assert!(
        !codex.contains("command = \"old\"") && codex.contains("command = \"own\""),
        "{codex}"
    );
    assert_eq!(m.read("dev/a/SKILL.md"), "work in progress\n");
    assert_eq!(m.read(".agents/skills/a/SKILL.md"), SKILL);

    let backups = m.backups();
    for (end, text) in [
        (".claude/CLAUDE.md", "my old rules\n"),
        (".claude/skills/a/SKILL.md", "my old skill\n"),
        (".agents/skills/a", "work in progress\n"),
    ] {
        let found = backups
            .iter()
            .find(|p| p.ends_with(end))
            .unwrap_or_else(|| panic!("{end}: {backups:?}"));
        let file = if found.is_dir() {
            found.join("SKILL.md")
        } else {
            found.clone()
        };
        assert_eq!(fs::read_to_string(file).unwrap(), text);
    }
    assert!(backups.iter().any(|p| p.ends_with(".codex/config.toml")));
    assert!(m.ok(&["sync"]).contains("Up to date"));
}

#[test]
fn local_edits_stay_until_the_repo_changes_them() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    m.write(".claude/CLAUDE.md", "tweaked\n");
    m.write(
        ".claude/settings.json",
        r#"{"model": "haiku", "env": {"A": "1"}, "theme": "dark"}"#,
    );
    let out = m.ok(&["sync"]);
    assert!(out.contains("Up to date"), "{out}");
    assert!(
        out.contains("Kept 2 local edits. Run `agentcfg upload`"),
        "{out}"
    );
    assert_eq!(m.read(".claude/CLAUDE.md"), "tweaked\n");
    assert_eq!(m.json(".claude/settings.json")["model"], "haiku");
    let status = m.ok(&["status"]);
    assert!(status.contains("Edited on this machine"), "{status}");
    assert!(
        status.contains("~/.claude/settings.json: model"),
        "{status}"
    );

    // A change to another item leaves both edits alone.
    m.push(&[(
        "common/claude/settings.json",
        r#"{"model": "opus", "env": {"A": "2"}}"#,
    )]);
    m.ok(&["sync"]);
    assert_eq!(m.read(".claude/CLAUDE.md"), "tweaked\n");
    assert_eq!(
        m.json(".claude/settings.json"),
        json!({"model": "haiku", "env": {"A": "2"}, "theme": "dark"})
    );
    assert!(m.backups().is_empty());

    // The repo wins as soon as it changes the same items.
    m.push(&[
        ("common/AGENTS.md", "be kind\n"),
        (
            "common/claude/settings.json",
            r#"{"model": "sonnet", "env": {"A": "2"}}"#,
        ),
    ]);
    m.ok(&["sync"]);
    assert!(m.read(".claude/CLAUDE.md").contains("be kind"));
    assert_eq!(m.json(".claude/settings.json")["model"], "sonnet");
    assert_eq!(m.json(".claude/settings.json")["theme"], "dark");
    let status = m.ok(&["status"]);
    assert!(
        status.contains("Local edits that were replaced"),
        "{status}"
    );
    let backups = m.backups();
    assert_eq!(backups.len(), 2, "{backups:?}");
    for path in backups {
        let text = fs::read_to_string(path).unwrap();
        assert!(text == "tweaked\n" || text.contains("haiku"), "{text}");
    }
}

#[test]
fn an_edited_server_is_kept_or_replaced_as_a_whole() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    // The user switches a server from a URL to a command.
    let text = "model = \"gpt\"\n[mcp_servers.docs]\ncommand = \"mine\"\n[mcp_servers.local]\ncommand = \"srv\"\nargs = [\"--x\"]\nenv = { MODE = \"fast\" }\n";
    m.write(".codex/config.toml", text);
    m.ok(&["sync"]);
    assert_eq!(m.read(".codex/config.toml"), text);
    let config = "model = \"gpt\"\n[mcp_servers.docs]\nstartup_timeout_sec = 10\n";
    m.push(&[("common/codex/config.toml", config)]);
    m.ok(&["sync"]);
    let codex = m.read(".codex/config.toml");
    assert!(
        codex.contains("startup_timeout_sec = 10") && !codex.contains("mine"),
        "{codex}"
    );
    assert!(
        m.backups()
            .iter()
            .any(|p| fs::read_to_string(p).unwrap() == text)
    );
    let status = m.ok(&["status"]);
    assert!(
        status.contains("config.toml: mcp_servers.docs ("),
        "{status}"
    );
}

#[test]
fn deleted_files_come_back_and_linked_skills_stay() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    fs::remove_file(m.path(".claude/CLAUDE.md")).unwrap();
    fs::remove_dir_all(m.path(".claude/skills/a")).unwrap();
    m.write("dev/a/SKILL.md", "work in progress\n");
    m.write("dev/a/ref/one.md", "one\n");
    symlink(m.path("dev/a"), m.path(".claude/skills/a")).unwrap();
    m.ok(&["sync"]);
    assert!(m.read(".claude/CLAUDE.md").contains("be brief"));
    assert!(m.path(".claude/skills/a").is_symlink());
    m.push(&[("common/skills/a/ref/one.md", "two\n")]);
    m.ok(&["sync"]);
    assert_eq!(m.read("dev/a/SKILL.md"), "work in progress\n");
    assert!(!m.path(".claude/skills/a").is_symlink());
    assert_eq!(m.read(".claude/skills/a/ref/one.md"), "two\n");
}

#[test]
fn bad_commit_keeps_the_last_good_one() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    for (file, text) in [
        (
            "common/mcp.json",
            r#"{"mcpServers": {"x": {"urll": "https://x"}}}"#,
        ),
        ("common/mcp.json", "{ nope"),
        ("common/codex/config.toml", "a = = 1"),
        ("common/skills/b/README.md", "no skill file\n"),
    ] {
        m.push(&[
            (file, text),
            ("common/AGENTS.md", &format!("never applied {file}\n")),
        ]);
        let out = m.fails(&["sync"]);
        assert!(out.contains("Couldn't apply commit"), "{out}");
        assert!(m.read(".claude/CLAUDE.md").contains("be brief"));
        // Deleted files still come back while the newest commit is broken.
        fs::remove_file(m.path(".codex/AGENTS.md")).unwrap();
        m.fails(&["sync"]);
        assert!(m.read(".codex/AGENTS.md").contains("be brief"));
        assert!(m.fails(&["status"]).contains("Couldn't apply commit"));
        m.git(&["reset", "-q", "--hard", "HEAD~1"]);
    }
    m.push(&[("common/AGENTS.md", "fixed\n")]);
    m.ok(&["sync"]);
    assert!(m.read(".claude/CLAUDE.md").contains("fixed"));
    m.ok(&["status"]);
}

#[test]
fn offline_and_wrong_repo_remove_nothing() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    let away = m.dir.path().join("away");
    fs::rename(m.remote(), &away).unwrap();
    assert!(m.fails(&["sync"]).contains("Couldn't fetch"));
    assert!(m.path(".claude/skills/a/SKILL.md").exists());
    fs::rename(&away, m.remote()).unwrap();
    m.git(&["mv", "common", "elsewhere"]);
    m.git(&["commit", "-q", "-m", "oops"]);
    assert!(m.fails(&["sync"]).contains("no `common/` folder"));
    assert!(m.path(".claude/skills/a/SKILL.md").exists());
}

#[test]
fn no_harnesses_removes_everything_synced() {
    let m = Machine::new();
    m.secret();
    m.write(".codex/config.toml", "own = 1\n");
    m.init(&[]);
    let config = m.read(".config/agentcfg/config.toml");
    // The removal guide tells people to edit this one line, so it has to stay one line.
    let line = config
        .lines()
        .find(|l| l.starts_with("harnesses = ["))
        .unwrap();
    assert!(
        line.ends_with(']') && config.contains("\n[homes]\n"),
        "{config}"
    );
    m.write(
        ".config/agentcfg/config.toml",
        &config.replace(line, "harnesses = []"),
    );
    m.ok(&["sync"]);
    assert_eq!(m.read(".codex/config.toml"), "own = 1\n");
    for gone in [
        ".claude/CLAUDE.md",
        ".claude/skills/a",
        ".claude/skills/agentcfg",
        ".agents/skills/a",
        ".gemini/AGENTS.md",
        ".gemini/config/skills/a",
        ".codex/hooks.json",
        ".local/share/agentcfg/hooks",
    ] {
        assert!(!m.path(gone).exists(), "{gone}");
    }
    assert_eq!(m.json(".claude/settings.json"), json!({}));
}

#[test]
fn rewritten_history_is_followed() {
    let m = Machine::new();
    m.init(&[]);
    m.git(&["checkout", "-q", "--orphan", "new"]);
    m.push(&[("common/AGENTS.md", "fresh start\n")]);
    m.git(&["branch", "-M", "new", "main"]);
    m.ok(&["sync"]);
    assert!(m.read(".claude/CLAUDE.md").contains("fresh start"));
}

#[test]
fn unreadable_local_file_does_not_block_the_rest() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    m.write(".config/opencode/opencode.json", "{ broken");
    m.push(&[
        ("common/AGENTS.md", "news\n"),
        ("common/opencode/opencode.json", r#"{"model": "new/one"}"#),
    ]);
    let out = m.fails(&["sync"]);
    assert!(
        out.contains("opencode.json: Couldn't read it. Fix the syntax"),
        "{out}"
    );
    assert_eq!(m.read(".config/opencode/opencode.json"), "{ broken");
    assert!(m.read(".claude/CLAUDE.md").contains("news"));
    m.write(".config/opencode/opencode.json", "{}");
    m.ok(&["sync"]);
    assert_eq!(m.json(".config/opencode/opencode.json")["model"], "new/one");
}

#[test]
fn links_in_the_home_stay_links() {
    let m = Machine::new();
    m.secret();
    m.write("dotfiles/claude.json", "{\"theme\": \"dark\"}");
    fs::create_dir_all(m.path(".claude")).unwrap();
    symlink(
        m.path("dotfiles/claude.json"),
        m.path(".claude/settings.json"),
    )
    .unwrap();
    // One skills folder linked to the other is a common setup.
    fs::create_dir_all(m.path(".agents/skills")).unwrap();
    symlink(m.path(".agents/skills"), m.path(".claude/skills")).unwrap();
    m.init(&[]);
    assert!(m.path(".claude/settings.json").is_symlink());
    assert_eq!(
        m.json("dotfiles/claude.json"),
        json!({"theme": "dark", "model": "opus", "env": {"A": "1"}})
    );
    assert!(m.path(".claude/skills").is_symlink());
    m.push(&[(
        "common/skills/a/SKILL.md",
        "---\nname: a\ndescription: two\n---\n",
    )]);
    m.ok(&["sync"]);
    assert!(m.ok(&["sync"]).contains("Up to date"));
    let config = m
        .read(".config/agentcfg/config.toml")
        .replace("\"claude\", ", "");
    m.write(".config/agentcfg/config.toml", &config);
    m.ok(&["sync"]);
    assert!(m.read(".agents/skills/a/SKILL.md").contains("two"));
}

#[test]
fn repo_links_cannot_reach_the_machine() {
    let m = Machine::new();
    m.init(&[]);
    m.write(".ssh/id", "private\n");
    symlink(m.path(".ssh"), m.remote().join("common/skills/a/keys")).unwrap();
    m.push(&[]);
    assert!(
        m.fails(&["sync"])
            .contains("Replace the link with a file inside the config repo")
    );
    assert!(!m.path(".agents/skills/a/keys").exists());
}

#[test]
fn signed_commits_only() {
    let m = Machine::new();
    let key = m.path("key");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status()
        .unwrap();
    assert!(made.success());
    let public = m.read("key.pub");
    m.write("signers", &format!("t@t {public}"));
    let signers = m.path("signers");
    let remote = m.remote();
    let init = [
        "init",
        remote.to_str().unwrap(),
        "--yes",
        "--no-service",
        "--allowed-signers",
        signers.to_str().unwrap(),
    ];
    assert!(m.fails(&init).contains("isn't signed by a trusted key"));
    assert!(!m.path(".claude").exists());

    let signing = format!("user.signingkey={}", key.display());
    m.git(&[
        "-c",
        "gpg.format=ssh",
        "-c",
        "gpg.ssh.program=ssh-keygen",
        "-c",
        &signing,
        "commit",
        "-q",
        "-S",
        "--allow-empty",
        "-m",
        "signed",
    ]);
    m.ok(&init);
    m.push(&[("common/AGENTS.md", "unsigned\n")]);
    assert!(m.fails(&["sync"]).contains("isn't signed"));
    assert!(m.read(".claude/CLAUDE.md").contains("be brief"));
}

#[test]
fn the_example_repo_is_valid() {
    let m = Machine::new();
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config-repo");
    m.git(&["rm", "-rq", "."]);
    let copied = Command::new("cp")
        .arg("-R")
        .arg(example.join("."))
        .arg(m.remote())
        .status()
        .unwrap();
    assert!(copied.success());
    m.push(&[]);
    m.write(".config/agentcfg/secrets.env", "GITHUB_TOKEN=x\n");
    let out = m.init(&["--profile", "desktop"]);
    assert!(!out.contains("Warning"), "{out}");
}
