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
    /// Runs agentcfg in a terminal and types the given answers.
    fn in_terminal(&self, args: &str, answers: &str) -> String {
        let command = format!("{} {args}", env!("CARGO_BIN_EXE_agentcfg"));
        let mut child = Command::new("script")
            .args(["-qec", &command, "/dev/null"])
            .env("HOME", self.home())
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
    /// Runs `upload` and returns its output without colors.
    fn upload(&self, answers: &str) -> String {
        without_color(&self.in_terminal("upload", answers))
    }
    /// Lets this machine push to the remote.
    fn allow_upload(&self) {
        self.git(&["config", "receive.denyCurrentBranch", "updateInstead"]);
        self.write(
            ".gitconfig",
            "[user]\n\tname = Me\n\temail = me@example.com\n",
        );
    }
    fn repo(&self, rel: &str) -> String {
        fs::read_to_string(self.remote().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }
    fn repo_json(&self, rel: &str) -> Value {
        serde_json::from_str(&self.repo(rel)).unwrap()
    }
    fn log(&self) -> String {
        let log = Command::new("git")
            .args(["log", "--format=%an %s%n%b"])
            .current_dir(self.remote())
            .output();
        all(&log.unwrap())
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
    m.in_terminal(
        &format!("init {} --no-service", m.remote().display()),
        answers,
    )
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
    assert!(out.contains("Kept 2 local edits. To share"), "{out}");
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

#[track_caller]
fn has(text: &str, parts: &[&str]) {
    for part in parts {
        assert!(text.contains(part), "missing {part:?} in:\n{text}");
    }
}

#[test]
fn upload_sends_edits_back_to_where_they_came_from() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&["--profile", "server"]);
    let edited = m
        .read(".codex/AGENTS.md")
        .replace("be brief", "be brief\nbe nice")
        + "more codex\n";
    m.write(".codex/AGENTS.md", &edited);
    m.write(
        ".claude/settings.json",
        r#"{"model": "haiku", "env": {"A": "1"}}"#,
    );
    m.write(
        ".gemini/config/skills/a/SKILL.md",
        &(SKILL.to_string() + "extra\n"),
    );
    m.write(".gemini/config/skills/a/new.md", "new\n");
    m.write(".gemini/config/skills/a/.env", "PASSWORD=x\n");
    let hook = m.path(".local/share/agentcfg/hooks/run.sh");
    fs::write(&hook, "#!/bin/sh\necho hi\n").unwrap();

    let out = m.upload("a\ny\n");
    has(
        &out,
        &[
            "Edited\n",
            "~/.claude/settings.json",
            "model \"opus\" to \"haiku\"",
            "~/.codex/AGENTS.md",
            "~/.gemini/config/skills/a",
            "2 files",
            "~ common/AGENTS.md",
            "~ common/codex/extra.md",
            "+ common/skills/a/new.md",
            "Uploaded 4 changes in commit",
        ],
    );
    assert!(!out.contains("Only on this machine"), "{out}");
    assert_eq!(m.repo("common/AGENTS.md"), "be brief\nbe nice\n");
    assert_eq!(m.repo("common/codex/extra.md"), "codex only\nmore codex\n");
    assert_eq!(m.repo("server/AGENTS.md"), "no gui\n");
    assert_eq!(
        m.repo_json("common/claude/settings.json"),
        json!({"model": "haiku", "env": {"A": "1"}})
    );
    assert_eq!(
        m.repo("common/skills/a/SKILL.md"),
        SKILL.to_string() + "extra\n"
    );
    assert!(!m.remote().join("common/skills/a/.env").exists());
    assert_eq!(m.repo("common/hooks/run.sh"), "#!/bin/sh\necho hi\n");
    has(
        &m.log(),
        &["Me Upload 4 changes from ", "- ~/.claude/settings.json"],
    );

    // The other agents on this machine have the changes too, and nothing counts as an edit.
    assert!(m.read(".claude/CLAUDE.md").contains("be nice"));
    assert!(m.read(".claude/skills/a/SKILL.md").contains("extra"));
    assert!(m.path(".gemini/config/skills/a/.env").exists());
    let out = m.ok(&["sync"]);
    assert!(out.contains("Up to date") && !out.contains("Kept"), "{out}");
    assert!(m.backups().is_empty(), "{:?}", m.backups());
    assert!(m.upload("").contains("Nothing to upload"));
}

#[test]
fn upload_adds_new_items_and_keeps_secrets_here() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&["--profile", "desktop"]);
    m.write(
        ".claude/skills/notes/SKILL.md",
        "---\nname: notes\ndescription: d\n---\n",
    );
    m.write(
        ".agents/skills/notes/SKILL.md",
        "---\nname: notes\ndescription: d\n---\n",
    );
    m.write(".claude.json", r#"{"projects": {}, "mcpServers": {
        "linear": {"type": "http", "url": "https://linear.example/mcp", "headers": {"Authorization": "Bearer lin-t0ken"}},
        "docs": {"command": "other"}
    }}"#);
    m.write(
        ".codex/config.toml",
        &(m.read(".codex/config.toml")
            + "
[mcp_servers.search]
command = \"search\"
args = [\"--fast\"]
startup_timeout_sec = 30
[mcp_servers.search.env]
SEARCH_API_KEY = \"abc 123\"
[mcp_servers.search.tools.find]
approval_mode = \"approve\"
[projects.\"/x\"]
trust_level = \"trusted\"
[tui]
theme = \"dark\"
"),
    );
    m.write(
        ".claude/settings.json",
        r#"{"model": "opus", "env": {"A": "1", "MY_TOKEN": "abcdefgh1"}, "theme": "dark"}"#,
    );

    let out = m.upload("a\nc\ny\n");
    has(
        &out,
        &[
            "Only on this machine\n",
            "Skill       notes",
            "Claude Code, Codex, OpenCode\n",
            "MCP server  linear",
            "MCP server  search",
            "Setting     theme = \"dark\"",
            "Setting     tui.theme = \"dark\"",
            "Can't be uploaded\n",
            "env.MY_TOKEN looks like a password or token.",
            "Upload new items to [c]ommon or [d]esktop?",
            "These values stay on this machine, in ~/.config/agentcfg/secrets.env: LINEAR_TOKEN, SEARCH_API_KEY",
            "On your other machines, set these in ~/.config/agentcfg/secrets.env: LINEAR_TOKEN",
            "claude mcp remove --scope user linear",
        ],
    );
    for secret in ["lin-t0ken", "abc 123", "abcdefgh1", "projects", "approve"] {
        assert!(!out.contains(secret), "{secret} in {out}");
    }
    let servers = &m.repo_json("common/mcp.json")["mcpServers"];
    assert_eq!(
        servers["linear"],
        json!({"url": "https://linear.example/mcp", "headers": {"Authorization": "Bearer ${LINEAR_TOKEN}"}})
    );
    assert_eq!(
        servers["search"],
        json!({"command": "search", "args": ["--fast"], "env": {"SEARCH_API_KEY": "${SEARCH_API_KEY}"}})
    );
    assert!(
        servers["docs"]["url"].is_string(),
        "a server from the repo stays: {servers}"
    );
    let codex = m.repo("common/codex/config.toml");
    has(&codex, &["startup_timeout_sec = 30", "theme = \"dark\""]);
    assert!(
        !codex.contains("projects") && !codex.contains("approve"),
        "{codex}"
    );
    has(
        &m.read(".config/agentcfg/secrets.env"),
        &[
            "DOCS_TOKEN=s3cr3t-value\n",
            "LINEAR_TOKEN=lin-t0ken\n",
            "SEARCH_API_KEY=abc 123\n",
        ],
    );
    assert_eq!(m.mode(".config/agentcfg/secrets.env"), 0o600);

    // Every agent now has the server, with the real value, and Codex keeps what it added.
    let opencode = m.json(".config/opencode/opencode.json");
    assert_eq!(
        opencode["mcp"]["servers"]["search"]["environment"]["SEARCH_API_KEY"],
        "abc 123"
    );
    has(
        &m.read(".codex/config.toml"),
        &[
            "Bearer lin-t0ken",
            "approval_mode = \"approve\"",
            "trust_level",
        ],
    );
    assert!(m.path(".gemini/config/skills/notes/SKILL.md").exists());
    let out = m.ok(&["sync"]);
    assert!(out.contains("Up to date") && !out.contains("Kept"), "{out}");
    let grep = Command::new("git")
        .args(["grep", "-lE", "lin-t0ken|abc 123|s3cr3t|abcdefgh1", "HEAD"])
        .current_dir(m.remote())
        .output()
        .unwrap();
    assert_eq!(all(&grep), "");
}

#[test]
fn upload_to_a_profile_and_only_the_chosen_items() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&["--profile", "desktop"]);
    m.write(
        ".claude/settings.json",
        r#"{"model": "haiku", "env": {"A": "1"}, "theme": "dark"}"#,
    );
    let out = m.upload("9\n2\nx\nd\nd\ny\n");
    has(
        &out,
        &[
            "Type numbers such as 1 3",
            "Type c or d.",
            "+ desktop/claude/settings.json",
            "Uploaded 1 change",
        ],
    );
    assert_eq!(
        m.repo_json("desktop/claude/settings.json"),
        json!({"theme": "dark"})
    );
    assert_eq!(m.repo_json("common/claude/settings.json")["model"], "opus");
    assert_eq!(m.json(".claude/settings.json")["model"], "haiku");
    assert!(m.ok(&["sync"]).contains("Kept 1 local edit"));
}

#[test]
fn upload_changes_only_the_edited_part_of_a_server() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&[]);
    let codex = m
        .read(".codex/config.toml")
        .replace("https://docs.example/mcp", "https://docs.example/v2");
    m.write(
        ".codex/config.toml",
        &codex.replace("startup_timeout_sec = 9", "startup_timeout_sec = 20"),
    );
    let file = ".gemini/config/mcp_config.json";
    m.write(file, &m.read(file).replace("fast", "slow"));
    let out = m.upload("a\ny\n");
    has(
        &out,
        &["MCP server docs", "MCP server local", "Uploaded 2 changes"],
    );
    assert!(!out.contains("s3cr3t"), "{out}");
    let servers = &m.repo_json("common/mcp.json")["mcpServers"];
    assert_eq!(
        servers["docs"],
        json!({"url": "https://docs.example/v2", "headers": {"Authorization": "Bearer ${DOCS_TOKEN}"}})
    );
    assert_eq!(servers["local"]["env"]["MODE"], "slow");
    assert!(
        m.repo("common/codex/config.toml")
            .contains("startup_timeout_sec = 20")
    );
    has(
        &m.read(".config/opencode/opencode.json"),
        &["docs.example/v2", "slow", "s3cr3t-value"],
    );
}

#[test]
fn upload_combines_with_newer_commits_or_stops() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.push(&[(
        "common/AGENTS.md",
        "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
    )]);
    m.init(&[]);
    m.write(
        ".claude/CLAUDE.md",
        &m.read(".claude/CLAUDE.md").replace("seven", "SEVEN"),
    );
    m.write(
        ".codex/AGENTS.md",
        &m.read(".codex/AGENTS.md").replace("four", "FOUR"),
    );
    m.push(&[
        (
            "common/AGENTS.md",
            "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n",
        ),
        ("common/claude/settings.json", r#"{"model": "new"}"#),
    ]);
    has(&m.upload("a\ny\n"), &["Uploaded 2 changes"]);
    assert_eq!(
        m.repo("common/AGENTS.md"),
        "ONE\ntwo\nthree\nFOUR\nfive\nsix\nSEVEN\n"
    );
    assert_eq!(m.json(".claude/settings.json")["model"], "new");
    assert!(
        m.read(".gemini/AGENTS.md")
            .contains("ONE\ntwo\nthree\nFOUR")
    );

    let mine = m.read(".claude/CLAUDE.md").replace("two", "TWO mine");
    m.write(".claude/CLAUDE.md", &mine);
    m.push(&[("common/AGENTS.md", "ONE\ntwo theirs\nthree\n")]);
    let before = m.log();
    has(
        &m.upload("1\ny\n"),
        &["Couldn't combine your changes with newer changes"],
    );
    assert_eq!(m.log(), before);
    assert_eq!(m.read(".claude/CLAUDE.md"), mine);
    // The checkout is whole again.
    assert!(m.ok(&["status"]).contains("~/.claude/CLAUDE.md"));
}

#[test]
fn upload_can_be_canceled_and_fails_safely() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    let edited = m.read(".claude/CLAUDE.md") + "mine\n";
    m.write(".claude/CLAUDE.md", &edited);
    let before = m.log();
    for answers in ["n\n", "\n", "", "1\nn\n", "a\nd\n"] {
        assert!(m.upload(answers).contains("Canceled."), "{answers:?}");
    }
    assert!(
        m.fails(&["upload"])
            .contains("Run `agentcfg upload` in a terminal")
    );
    // This machine has no git identity, and later no permission to push.
    has(&m.upload("1\ny\n"), &["git config --global user.name"]);
    m.write(
        ".gitconfig",
        "[user]\n\tname = Me\n\temail = me@example.com\n",
    );
    has(
        &m.upload("1\ny\n"),
        &["Couldn't push to", "your own git login"],
    );
    assert_eq!(m.log(), before);
    assert_eq!(m.read(".claude/CLAUDE.md"), edited);
    assert!(m.ok(&["sync"]).contains("Kept 1 local edit"));

    // Two edits of the same line can't be combined.
    m.allow_upload();
    m.write(
        ".codex/AGENTS.md",
        &m.read(".codex/AGENTS.md").replace("be brief", "be bold"),
    );
    m.write(".claude/CLAUDE.md", &edited.replace("be brief", "be loud"));
    has(&m.upload("a\ny\n"), &["Upload one of them at a time"]);
    assert_eq!(m.log(), before);
}

#[test]
fn upload_signs_when_the_machines_need_it() {
    let m = Machine::new();
    m.git(&["config", "receive.denyCurrentBranch", "updateInstead"]);
    let key = m.path("key");
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status();
    assert!(made.unwrap().success());
    m.write("signers", &format!("me@example.com {}", m.read("key.pub")));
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
    m.init(&["--allowed-signers", m.path("signers").to_str().unwrap()]);
    m.write(
        ".claude/CLAUDE.md",
        &(m.read(".claude/CLAUDE.md") + "mine\n"),
    );
    let user = "[user]\n\tname = Me\n\temail = me@example.com\n";
    m.write(".gitconfig", user);
    let before = m.log();
    has(&m.upload("1\ny\n"), &["Couldn't create the commit"]);
    assert_eq!(m.log(), before);
    m.write(
        ".gitconfig",
        &format!(
            "{user}\tsigningkey = {}\n[gpg]\n\tformat = ssh\n",
            key.display()
        ),
    );
    has(&m.upload("1\ny\n"), &["Uploaded 1 change"]);
    assert!(m.ok(&["sync"]).contains("Up to date"));
}

/// Everything that git has in the remote, in every commit and message.
fn pushed(m: &Machine) -> String {
    let log = Command::new("git")
        .args(["log", "-p", "--format=%B"])
        .current_dir(m.remote())
        .output();
    all(&log.unwrap())
}

/// Installs a script that the remote runs during a push.
fn remote_hook(m: &Machine, name: &str, script: &str) {
    let hook = m.remote().join(".git/hooks").join(name);
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn upload_never_sends_or_shows_a_secret() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&[]);
    m.write(".claude.json", r#"{"mcpServers": {
        "gh": {"command": "docker", "args": ["run", "-e", "GITHUB_TOKEN=0123456789abcdef-1", "img"]},
        "exa": {"command": "exa", "args": ["--api-key", "shortkey-2", "--mode", "fast"]},
        "zap": {"url": "https://mcp.example/s/Zk3kq9Xw2LmN8vRt5YpB1c33333/mcp"},
        "cookie": {"url": "https://c.example/mcp", "headers": {"Cookie": "session=secret-4", "Accept": "text/plain"}},
        "db": {"command": "db", "env": {"DB_PASS": "secret-5", "DATABASE_URL": "postgres://app:S3cr$tsecret-6@h/x", "LOG": "1"}},
        "hook": {"command": "h", "env": {"SLACK": "https://hooks.slack.com/services/T0/B0/secret-7"}},
        "one": {"command": "one", "env": {"API_KEY": "secret-8"}},
        "two": {"command": "two", "env": {"API_KEY": "secret-9"}}
    }}"#);
    m.write(".gemini/config/mcp_config.json", &m.read(".gemini/config/mcp_config.json").replacen(
        "\"mcpServers\": {",
        "\"mcpServers\": {\"auth\": {\"serverUrl\": \"https://a.example\", \"oauth\": {\"clientSecret\": \"secret-10\"}},",
        1,
    ));
    m.write(".claude/settings.json", r#"{"model": "opus", "env": {"A": "1", "DB_PASSWORD": "pw-11"},
        "hooks": {"Stop": [{"hooks": [{"type": "http", "url": "https://x", "headers": {"Authorization": "Bearer secret-12"}}]}]},
        "statusLine": {"type": "command", "command": "curl -H 'X-Api-Key: secret-13' x"}}"#);
    m.write(".claude/skills/cfg/SKILL.md", SKILL);
    m.write(
        ".claude/skills/cfg/config.json",
        r#"{"api_key": "secret-14"}"#,
    );
    let secrets = ["def-1", "key-2", "c33333", "secret-", "pw-11", "S3cr"];
    let out = m.upload("d\na\nd\ny\n");
    has(
        &out,
        &[
            "mcp.json doesn't support `oauth.clientSecret`.",
            "Setting env.DB_PASSWORD = ***",
            "Skill cfg",
            "Uploaded 8 changes",
        ],
    );
    let pushed = pushed(&m);
    for secret in secrets {
        assert!(!out.contains(secret), "{secret} in {out}");
        assert!(!pushed.contains(secret), "{secret} in {pushed}");
    }
    let servers = &m.repo_json("common/mcp.json")["mcpServers"];
    assert_eq!(
        servers["gh"]["args"],
        json!(["run", "-e", "GITHUB_TOKEN=${GITHUB_TOKEN}", "img"])
    );
    assert_eq!(
        servers["exa"]["args"],
        json!(["--api-key", "${EXA_API_KEY}", "--mode", "fast"])
    );
    assert_eq!(servers["zap"]["url"], "${ZAP_URL}");
    assert_eq!(
        servers["cookie"]["headers"],
        json!({"Cookie": "${COOKIE_COOKIE}", "Accept": "text/plain"})
    );
    assert_eq!(servers["db"]["env"]["LOG"], "1");
    // Two servers with the same variable name keep their own values.
    let opencode = m.json(".config/opencode/opencode.json");
    let env = |name: &str| opencode["mcp"]["servers"][name]["environment"].clone();
    assert_eq!(env("one")["API_KEY"], "secret-8");
    assert_eq!(env("two")["API_KEY"], "secret-9");
    assert_eq!(
        env("db")["DATABASE_URL"],
        "postgres://app:S3cr$tsecret-6@h/x"
    );
    assert_eq!(
        opencode["mcp"]["servers"]["zap"]["url"],
        "https://mcp.example/s/Zk3kq9Xw2LmN8vRt5YpB1c33333/mcp"
    );
}

#[test]
fn upload_keeps_the_references_of_a_server() {
    let m = Machine::new();
    m.allow_upload();
    m.write(".config/agentcfg/secrets.env", "TOK=pa55wd\n");
    m.push(&[("common/mcp.json", r#"{"mcpServers": {"srv": {"command": "srv",
        "args": ["--token", "${TOK}", "--dir", "${AGENTCFG_HOOKS}/data", "--mode", "${MODE:-fast}"]}}}"#),
        ("common/codex/config.toml", "model = \"gpt\"\n")]);
    m.init(&[]);
    let file = ".gemini/config/mcp_config.json";
    m.write(
        file,
        &m.read(file)
            .replace("\"--mode\"", "\"--verbose\", \"--mode\""),
    );
    has(&m.upload("1\ny\n"), &["Uploaded 1 change"]);
    assert_eq!(
        m.repo_json("common/mcp.json")["mcpServers"]["srv"]["args"],
        json!([
            "--token",
            "${TOK}",
            "--dir",
            "${AGENTCFG_HOOKS}/data",
            "--verbose",
            "--mode",
            "${MODE:-fast}"
        ])
    );

    // A new token belongs in secrets.env, where every machine has its own.
    m.write(file, &m.read(file).replace("pa55wd", "n3w-pw"));
    let out = m.upload("1\ny\n");
    has(
        &out,
        &["Only a secret changed. Set TOK in ~/.config/agentcfg/secrets.env and sync."],
    );
    assert!(!out.contains("n3w-pw"), "{out}");
    m.write(".config/agentcfg/secrets.env", "TOK=n3w-pw\n");
    m.ok(&["sync"]);
    has(&m.read(".codex/config.toml"), &["n3w-pw"]);
}

#[test]
fn an_edit_during_an_upload_is_kept() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&[]);
    m.write(
        ".claude/CLAUDE.md",
        &(m.read(".claude/CLAUDE.md") + "first\n"),
    );
    // The remote edits the file in the middle of the upload, like a person who keeps typing.
    remote_hook(
        &m,
        "pre-receive",
        &format!("echo second >> '{}'", m.path(".claude/CLAUDE.md").display()),
    );
    has(&m.upload("1\ny\n"), &["Uploaded 1 change"]);
    assert!(m.read(".claude/CLAUDE.md").ends_with("first\nsecond\n"));
    assert!(m.ok(&["sync"]).contains("Kept 1 local edit"));
}

#[test]
fn a_secret_is_saved_before_the_push() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&[]);
    m.write(
        ".codex/config.toml",
        &(m.read(".codex/config.toml")
            + "
[mcp_servers.new]
url = \"https://n.example/mcp\"
http_headers = { Authorization = \"Bearer new-t0ken\" }
"),
    );
    // If the upload stopped right after the push, only what the remote sees here would be left.
    let (from, to) = (m.path(".config/agentcfg/secrets.env"), m.path("seen"));
    remote_hook(
        &m,
        "pre-receive",
        &format!("cp '{}' '{}'", from.display(), to.display()),
    );
    has(&m.upload("1\ny\n"), &["Uploaded 1 change"]);
    has(
        &m.read("seen"),
        &["DOCS_TOKEN=s3cr3t-value\nNEW_TOKEN=new-t0ken\n"],
    );
    has(&m.repo("common/mcp.json"), &["Bearer ${NEW_TOKEN}"]);
}

#[test]
fn a_partial_upload_backs_up_the_rest_of_a_generated_file() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&[]);
    let file = ".claude/skills/agentcfg/.mcp.json";
    let mut value = m.json(file);
    value["mcpServers"]["local"]["args"] = json!(["--y"]);
    value["mcpServers"]["mine"] = json!({"command": "mine"});
    m.write(file, &value.to_string());
    fs::set_permissions(m.path(file), fs::Permissions::from_mode(0o644)).unwrap();
    m.ok(&["sync"]);
    assert_eq!(m.mode(file), 0o600, "it holds a secret");
    let out = m.upload("1\ny\n");
    has(&out, &["MCP server  mine", "Uploaded 1 change"]);
    assert_eq!(
        m.repo_json("common/mcp.json")["mcpServers"]["local"]["args"],
        json!(["--y"])
    );
    assert!(
        m.backups()
            .iter()
            .any(|p| fs::read_to_string(p).unwrap().contains("mine"))
    );
}

#[test]
fn line_endings_do_not_move_instructions() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&["--profile", "server"]);
    let text = m
        .read(".claude/CLAUDE.md")
        .replace("be brief", "be brief\nnew")
        .replace('\n', "\r\n");
    m.write(".claude/CLAUDE.md", &text);
    has(&m.upload("a\ny\n"), &["Uploaded 1 change"]);
    assert_eq!(m.repo("common/AGENTS.md"), "be brief\nnew\n");
    assert_eq!(m.repo("server/AGENTS.md"), "no gui\n");
}

#[test]
fn an_edit_of_a_profile_server_stays_in_the_profile() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.push(&[(
        "server/mcp.json",
        r#"{"mcpServers": {"local": {"command": "srv2", "args": ["--z"]}}}"#,
    )]);
    m.init(&["--profile", "server"]);
    let common = m.repo("common/mcp.json");
    let file = ".gemini/config/mcp_config.json";
    let mut value = m.json(file);
    value["mcpServers"]["local"] =
        json!({"command": "srv2", "args": ["--z", "--v"], "env": {"MODE": "slow"}});
    m.write(file, &value.to_string());
    has(
        &m.upload("a\ny\n"),
        &["~ server/mcp.json", "Uploaded 1 change"],
    );
    assert_eq!(m.repo("common/mcp.json"), common);
    assert_eq!(
        m.repo_json("server/mcp.json")["mcpServers"]["local"],
        json!({"command": "srv2", "args": ["--z", "--v"], "env": {"MODE": "slow"}})
    );
    assert!(m.ok(&["sync"]).contains("Up to date"));
}

#[test]
fn codex_approvals_survive_an_upload_and_the_same_change_in_the_repo() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.init(&[]);
    let approval = "\n[mcp_servers.docs.tools.find]\napproval_mode = \"approve\"\n";
    let edit = |from: &str, to: &str| m.read(".codex/config.toml").replace(from, to);
    m.write(
        ".codex/config.toml",
        &(edit("docs.example/mcp", "docs.example/v2") + approval),
    );
    has(&m.upload("a\ny\n"), &["Uploaded 1 change"]);
    has(&m.read(".codex/config.toml"), &["approval_mode"]);
    m.write(
        ".codex/config.toml",
        &edit("docs.example/v2", "docs.example/v3"),
    );
    let mcp = m
        .repo("common/mcp.json")
        .replace("docs.example/v2", "docs.example/v3");
    m.push(&[("common/mcp.json", &mcp)]);
    m.ok(&["sync"]);
    has(
        &m.read(".codex/config.toml"),
        &["approval_mode", "docs.example/v3"],
    );
    assert!(!m.ok(&["status"]).contains("Local edits that were replaced"));
}

#[test]
fn a_group_of_settings_replaced_by_one_value_is_an_edit() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    let file = ".config/opencode/opencode.json";
    m.push(&[(
        "common/opencode/opencode.json",
        r#"{"permission": {"edit": "ask", "bash": "ask"}}"#,
    )]);
    m.init(&[]);
    let mut value = m.json(file);
    value["permission"] = json!("allow");
    m.write(file, &value.to_string());
    assert!(m.ok(&["sync"]).contains("Kept 1 local edit"));
    assert_eq!(m.json(file)["permission"], "allow");
    has(&m.upload("1\ny\n"), &["Uploaded 1 change"]);
    assert_eq!(
        m.repo_json("common/opencode/opencode.json"),
        json!({"permission": "allow"})
    );

    value["permission"] = json!({"edit": "deny"});
    m.write(file, &value.to_string());
    m.push(&[("common/opencode/opencode.json", r#"{"permission": "deny"}"#)]);
    m.ok(&["sync"]);
    assert_eq!(m.json(file)["permission"], "deny");
    assert!(
        m.backups()
            .iter()
            .any(|p| fs::read_to_string(p).unwrap().contains("\"edit\""))
    );
}

#[test]
fn upload_leaves_nothing_out_silently() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.push(&[
        ("common/skills/a/dist/x.js", "1\n"),
        ("common/skills/a/.hidden", "1\n"),
    ]);
    m.init(&[]);
    m.write(".claude/skills/a/dist/x.js", "2\n");
    m.write(".claude/skills/a/.hidden", "2\n");
    m.write(".claude/skills/b/SKILL.md", SKILL);
    m.write(".claude/skills/b/dist/run.js", "run\n");
    m.write(".claude/skills/b/.env", "X=1\n");
    m.write(".claude/skills/b/node_modules/x/i.js", "x\n");
    let hooks = m
        .read(".codex/hooks.json")
        .replace("hooks/run.sh", "hooks/guard.sh");
    m.write(".codex/hooks.json", &hooks);
    let guard = m.path(".local/share/agentcfg/hooks/guard.sh");
    fs::write(&guard, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&guard, fs::Permissions::from_mode(0o755)).unwrap();
    m.write(".claude.json", r#"{"mcpServers": {"n": {"command": "n", "args": ["--port", 8080]}, "my.srv": {"command": "x"}}}"#);
    let out = m.upload("a\ny\n");
    has(
        &out,
        &[
            "without .env, node_modules",
            "MCP server n  Its `args` must be text.",
            "MCP server my.srv  Rename it.",
            "+ common/hooks/guard.sh",
            "Uploaded 3 changes",
        ],
    );
    assert_eq!(m.repo("common/skills/a/dist/x.js"), "2\n");
    assert_eq!(m.repo("common/skills/a/.hidden"), "2\n");
    assert_eq!(m.repo("common/skills/b/dist/run.js"), "run\n");
    assert!(
        m.repo("common/codex/hooks.json")
            .contains("${AGENTCFG_HOOKS}/guard.sh")
    );
    assert!(!m.ok(&["sync"]).contains("Kept"));

    fs::remove_file(m.path(".claude.json")).unwrap();
    m.write(".codex/config.toml", "a = = 1");
    let out = m.upload("");
    assert!(
        out.contains(".codex/config.toml: Couldn't read it") && !out.contains("matches"),
        "{out}"
    );
}

#[test]
fn a_name_in_the_repo_never_gets_the_secret_of_another_server() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    let other = r#"{"mcpServers": {"other": {"url": "https://other.example/mcp", "headers": {"X-Key": "${API_KEY}"}}}}"#;
    m.push(&[("laptop/mcp.json", other), ("server/mcp.json", other)]);
    m.init(&["--profile", "server"]);
    m.write(
        ".claude.json",
        r#"{"mcpServers": {"mine": {"command": "mine", "env": {"API_KEY": "my-private-1"}}}}"#,
    );
    has(&m.upload("1\nc\ny\n"), &["Uploaded 1 change"]);
    let mine = &m.repo_json("common/mcp.json")["mcpServers"]["mine"];
    assert_eq!(mine["env"]["API_KEY"], "${MINE_API_KEY}");
    assert!(!m.read(".codex/config.toml").contains("other.example"));

    // The same, but the other server arrives while the upload waits.
    m.write(
        ".claude.json",
        r#"{"mcpServers": {"next": {"command": "next", "env": {"NEXT_TOKEN": "my-private-2"}}}}"#,
    );
    m.push(&[("server/mcp.json", &other.replace("API_KEY", "NEXT_TOKEN"))]);
    let before = m.log();
    has(
        &m.upload("1\nc\ny\n"),
        &["the config repo now uses NEXT_TOKEN for something else"],
    );
    assert_eq!(m.log(), before);
    assert!(
        !m.read(".config/agentcfg/secrets.env")
            .contains("NEXT_TOKEN")
    );
    m.ok(&["sync"]);
    assert!(!m.read(".codex/config.toml").contains("my-private-2"));
}

#[test]
fn secrets_in_unusual_places_stay_here() {
    let m = Machine::new();
    m.write(
        ".config/agentcfg/secrets.env",
        "DB_PASS=letmein\nDOCS_HOST=docs.example\nDOCS_TOKEN=x1\n",
    );
    m.allow_upload();
    let mcp = MCP.replace("\"--x\"", "\"--conn=host=a;user=u;pw=${DB_PASS}\"");
    m.push(&[("common/mcp.json", &mcp)]);
    m.init(&[]);
    let file = ".gemini/config/mcp_config.json";
    m.write(file, &m.read(file).replace("host=a;", "host=b;"));
    m.write(".claude.json", r#"{"mcpServers": {
        "pg": {"command": "pg", "args": ["--apitoken", "summer-rain"], "env": {"PGPASSWORD": "summer-rain", "BASIC_AUTH": "admin:summer-rain"}},
        "exa": {"command": "exa", "env": {"EXA_API_KEY": "${EXA_API_KEY:-summer-rain}"}}
    }}"#);
    let codex = m.read(".codex/config.toml");
    m.write(
        ".codex/config.toml",
        &format!("notify = [\"push\", \"--token\", \"summer-rain\"]\n{codex}"),
    );
    m.write(
        ".claude/settings.json",
        r#"{"model": "opus", "env": {"A": "1", "PGPASSWORD": "summer-rain"}}"#,
    );
    for (name, file, text) in [
        (
            "s1",
            "deploy.sh",
            "#!/bin/sh\nexport DB_PASSWORD=summer-rain\n",
        ),
        ("s2", "run.py", "password = \"summer-rain\"\n"),
        ("s3", ".netrc", "machine x password summer-rain\n"),
    ] {
        m.write(
            &format!(".claude/skills/{name}/SKILL.md"),
            "---\nname: s\n---\nSee docs.example.\n",
        );
        m.write(&format!(".claude/skills/{name}/{file}"), text);
    }
    let out = m.upload("d\na\nd\ny\n");
    has(
        &out,
        &[
            "MCP server exa  Set EXA_API_KEY in secrets.env",
            "Setting notify = ***",
            "Skill s1  skills/s1/deploy.sh line 2 looks like it has a password or token.",
            "Skill s2  skills/s2/run.py line 1",
            "Skill       s3",
            "without .netrc",
            "Uploaded 3 changes",
        ],
    );
    let pushed = pushed(&m);
    for secret in ["summer-rain", "letmein"] {
        assert!(!out.contains(secret), "{secret} in {out}");
        assert!(!pushed.contains(secret), "{secret} in {pushed}");
    }
    assert!(
        m.repo("common/mcp.json")
            .contains("host=b;user=u;pw=${DB_PASS}")
    );
    assert_eq!(
        m.json(file)["mcpServers"]["pg"]["env"]["BASIC_AUTH"],
        "admin:summer-rain"
    );
}

#[test]
fn a_syntax_error_does_not_show_the_line() {
    let m = Machine::new();
    m.secret();
    m.init(&[]);
    m.write(".codex/config.toml", "model = \"x\"\n[mcp_servers.a]\nhttp_headers = { Authorization = \"Bearer hunter2-secret }\n");
    m.write(
        ".config/opencode/opencode.json",
        "{\"a\": \"hunter2-secret\", b: hunter2-secret }",
    );
    let out = m.fails(&["sync"])
        + &m.upload("n\n")
        + &m.fails(&["doctor"])
        + &m.read(".local/state/agentcfg/state.json");
    has(&out, &["Line 3 isn't valid TOML"]);
    assert!(!out.contains("hunter2"), "{out}");
}

#[test]
fn upload_refuses_edits_that_would_land_on_other_harnesses_or_profiles() {
    let m = Machine::new();
    m.secret();
    m.allow_upload();
    m.push(&[
        (
            "common/codex/config.toml",
            "[mcp_servers.local]\nargs = [\"--codex\"]\n",
        ),
        (
            "server/mcp.json",
            r#"{"mcpServers": {"local": {"env": {"MODE": "server"}}}}"#,
        ),
    ]);
    m.init(&["--profile", "server"]);
    m.write(
        ".codex/config.toml",
        &m.read(".codex/config.toml")
            .replace("\"--codex\"", "\"--codex\", \"--more\""),
    );
    let file = ".gemini/config/mcp_config.json";
    let mut value = m.json(file);
    value["mcpServers"]["local"]
        .as_object_mut()
        .unwrap()
        .remove("env");
    m.write(file, &value.to_string());
    let before = m.log();
    has(
        &m.upload("a\ny\n"),
        &[
            "Edit mcp_servers.local in codex/config.toml in the config repo.",
            "Several folders set local.env.MODE. Remove it in the config repo.",
        ],
    );
    assert_eq!(m.log(), before);
}

#[test]
fn ordinary_settings_and_skills_can_be_uploaded() {
    let m = Machine::new();
    m.write(
        ".config/agentcfg/secrets.env",
        "DOCS_TOKEN=s3cr3t-value\nDOCS_HOST=docs.example\nGH_USER=octo4\n",
    );
    m.allow_upload();
    m.init(&[]);
    m.write(
        ".codex/config.toml",
        &(m.read(".codex/config.toml")
            + "
[model_providers.router]
base_url = \"https://router.example/v1\"
env_key = \"OPENROUTER_API_KEY\"
env_http_headers = { Authorization = \"ROUTER_AUTH\" }
[storage]
cli_auth_credentials_store = \"keyring\"
"),
    );
    m.write(
        ".claude/settings.json",
        r#"{"model": "opus", "env": {"A": "1"},
        "permissions": {"allow": ["mcp__7f3c9a1e-1b2c-4d5e-8f90-0123456789ab__search"]}}"#,
    );
    m.write(".claude/skills/web/SKILL.md", "---\nname: web\n---\nOpen http://localhost:5173/@vite/client or ask octo4 at docs.example.\n");
    m.write(
        ".claude/skills/web/package.json",
        "{\n  \"cookie\": \"^0.6.0\",\n  \"key\": \"Enter\"\n}\n",
    );
    m.write(".claude/skills/web/run.py", "rows = sorted(rows, key=itemgetter(1))\ntoken = tokens[index1]\nurl = \"postgres://postgres:postgres@localhost:5432/app\"\n");
    m.write(".claude.json", r#"{"mcpServers": {
        "gh": {"url": "https://gh.example/mcp", "headers": {"X-MCP-Readonly": "true", "X-MCP-Toolsets": "repos,issues"}},
        "pin": {"command": "uvx", "args": ["--from", "git+https://github.com/o/r@8f14e45fceea167a5a36dedd4bea25438f14e45f", "--pass-through", "all"],
                "env": {"TEAM_ID": "7f3c9a1e-1b2c-4d5e-8f90-0123456789ab"}}
    }}"#);
    let out = m.upload("a\ny\n");
    has(&out, &["Uploaded 6 changes"]);
    assert!(
        !out.contains("Can't be uploaded") && !out.contains("These values stay"),
        "{out}"
    );
}

#[test]
fn a_password_that_is_an_ordinary_word_does_not_rewrite_other_text() {
    let m = Machine::new();
    m.write(
        ".config/agentcfg/secrets.env",
        "DB_PASSWORD=postgres\nADMIN_PASS=app\nDOCS_TOKEN=x\n",
    );
    m.allow_upload();
    m.init(&[]);
    m.write(".claude.json", r#"{"mcpServers": {
        "pg": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-postgres", "postgresql://localhost/app", "--conn=db=postgres;pw=postgres"]},
        "bridge": {"command": "npx", "args": ["mcp-remote", "https://x.example/mcp", "--header", "Authorization:${AUTH_HEADER}"],
                   "env": {"AUTH_HEADER": "Bearer mcp_Xk29-abQ7-fLw81-Zp", "API_KEY_PROD": "summer-rain"}}
    }}"#);
    m.write(
        ".claude/skills/db/SKILL.md",
        "---\nname: db\n---\nUse the postgres app.\n",
    );
    let out = m.upload("a\ny\n");
    has(&out, &["Uploaded 3 changes", "AUTH_HEADER"]);
    let servers = &m.repo_json("common/mcp.json")["mcpServers"];
    assert_eq!(
        servers["pg"]["args"],
        json!([
            "-y",
            "@modelcontextprotocol/server-postgres",
            "postgresql://localhost/app",
            "--conn=db=postgres;pw=${DB_PASSWORD}"
        ])
    );
    assert_eq!(
        servers["bridge"]["env"],
        json!({"AUTH_HEADER": "${AUTH_HEADER}", "API_KEY_PROD": "${API_KEY_PROD}"})
    );
    for secret in ["Xk29", "summer-rain"] {
        assert!(
            !out.contains(secret) && !pushed(&m).contains(secret),
            "{secret}"
        );
    }
    has(
        &m.read(".codex/config.toml"),
        &["Bearer mcp_Xk29-abQ7-fLw81-Zp", "pw=postgres"],
    );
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
