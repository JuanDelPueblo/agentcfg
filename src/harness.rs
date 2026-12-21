//! Turns the config repo into the native files of each harness. This module writes nothing.

use crate::config::{Config, Harness, Paths};
use crate::doc::{Format, KeyPath, leaves, merge};
use crate::secrets::Secrets;
use crate::source::{File, Source, Tree};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The name of the generated Claude Code plugin.
pub const PLUGIN: &str = "agentcfg";

/// The keys agentcfg owns in a file it shares with the harness or the user.
#[derive(Debug)]
pub struct Keys {
    pub format: Format,
    pub values: BTreeMap<KeyPath, Value>,
    /// The tables that agentcfg owns as a whole, because half an MCP server is worse than none.
    pub tables: BTreeSet<KeyPath>,
    /// The file can hold secrets.
    pub private: bool,
}

/// What a planned path is for, so that the preview can name it.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Instructions,
    Skill(String),
    /// The generated Claude Code plugin, which holds MCP servers and hooks.
    ClaudePlugin,
    Hooks,
    HookScripts,
    Plugin,
    Settings,
}

#[derive(Clone, Debug)]
pub struct Label {
    pub agents: Vec<Harness>,
    pub kind: Kind,
}

#[derive(Default, Debug)]
pub struct Plan {
    /// The files that agentcfg owns as a whole.
    pub files: BTreeMap<PathBuf, File>,
    /// The folders that agentcfg owns as a whole, such as one skill.
    pub folders: BTreeSet<PathBuf>,
    pub shared: BTreeMap<PathBuf, Keys>,
    /// Labels for files and folders. A label on a folder applies to everything inside it.
    pub labels: BTreeMap<PathBuf, Label>,
    pub warnings: Vec<String>,
}

enum Server {
    Local {
        command: String,
        args: Vec<String>,
        env: Map<String, Value>,
    },
    Remote {
        url: String,
        headers: Map<String, Value>,
    },
}

impl Plan {
    pub fn build(paths: &Paths, config: &Config, secrets: &Secrets) -> Result<Plan> {
        let source = Source::open(paths, config)?;
        let mut plan = Plan {
            warnings: source.warnings.clone(),
            ..Plan::default()
        };
        let (servers, known) = read_servers(&source, paths, secrets, &mut plan.warnings)?;
        let skills = source.skills()?;
        if !config.harnesses.is_empty() {
            plan.folder(&paths.hooks(), source.tree("hooks")?);
            plan.label(&paths.hooks(), &config.harnesses, Kind::HookScripts);
        }

        if config.has(Harness::Claude) {
            let settings = fill_hooks(source.settings("claude/settings.json")?, paths);
            let hooks = source.event_hooks("claude/hooks.json")?;
            let hooks = hooks.map(|h| fill_hooks(h, paths));
            for home in &config.homes.claude {
                let home = paths.expand(home)?;
                plan.instructions(&source, Harness::Claude, "claude", home.join("CLAUDE.md"))?;
                plan.skills(&skills, &home.join("skills"), &[Harness::Claude]);
                let plugin = claude_plugin(&servers, hooks.as_ref())?;
                let folder = home.join("skills").join(PLUGIN);
                plan.folder(&folder, plugin);
                plan.label(&folder, &[Harness::Claude], Kind::ClaudePlugin);
                let file = home.join("settings.json");
                plan.label(&file, &[Harness::Claude], Kind::Settings);
                plan.share(file, Format::Json, settings.clone(), &[], false)?;
            }
        }

        if config.has(Harness::Codex) {
            let mut all = json!({ "mcp_servers": map_servers(&servers, codex_server) });
            merge(
                &mut all,
                fill_hooks(source.settings("codex/config.toml")?, paths),
            );
            plan.drop_partial_servers(all.get_mut("mcp_servers"), &known);
            let hooks = source.event_hooks("codex/hooks.json")?;
            for home in &config.homes.codex {
                let home = paths.expand(home)?;
                plan.instructions(&source, Harness::Codex, "codex", home.join("AGENTS.md"))?;
                let file = home.join("config.toml");
                plan.label(&file, &[Harness::Codex], Kind::Settings);
                plan.label(&home.join("hooks.json"), &[Harness::Codex], Kind::Hooks);
                plan.share(file, Format::Toml, all.clone(), &["mcp_servers"], true)?;
                if let Some(hooks) = &hooks {
                    let hooks = fill_hooks(hooks.clone(), paths);
                    plan.files
                        .insert(home.join("hooks.json"), json_file(&hooks, 0o644)?);
                }
            }
        }

        if config.has(Harness::Antigravity) {
            let gemini = paths.home.join(".gemini");
            plan.instructions(
                &source,
                Harness::Antigravity,
                "antigravity",
                gemini.join("AGENTS.md"),
            )?;
            // T3 Code gives Antigravity its own profile and adds only this skills folder to it.
            let agent = [Harness::Antigravity];
            plan.skills(&skills, &gemini.join("config/skills"), &agent);
            plan.label(
                &gemini.join("config/mcp_config.json"),
                &agent,
                Kind::Settings,
            );
            plan.label(&gemini.join("config/hooks.json"), &agent, Kind::Hooks);
            let settings = gemini.join("antigravity-cli/settings.json");
            plan.label(&settings, &agent, Kind::Settings);
            plan.share(
                gemini.join("config/mcp_config.json"),
                Format::Json,
                json!({ "mcpServers": map_servers(&servers, antigravity_server) }),
                &["mcpServers"],
                true,
            )?;
            let hooks = fill_hooks(source.settings("antigravity/hooks.json")?, paths);
            plan.share(
                gemini.join("config/hooks.json"),
                Format::Json,
                hooks,
                &[""],
                false,
            )?;
            let settings = fill_hooks(source.settings("antigravity/settings.json")?, paths);
            let file = gemini.join("antigravity-cli/settings.json");
            plan.share(file, Format::Json, settings, &[], false)?;
        }

        if config.has(Harness::Opencode) {
            let home = paths.expand(&config.homes.opencode)?;
            plan.instructions(
                &source,
                Harness::Opencode,
                "opencode",
                home.join("AGENTS.md"),
            )?;
            let mut all = json!({ "mcp": { "servers": map_servers(&servers, opencode_server) } });
            merge(&mut all, source.settings("opencode/opencode.json")?);
            plan.drop_partial_servers(all.pointer_mut("/mcp/servers"), &known);
            let jsonc = home.join("opencode.jsonc");
            let file = if jsonc.exists() {
                jsonc
            } else {
                home.join("opencode.json")
            };
            plan.label(&file, &[Harness::Opencode], Kind::Settings);
            plan.label(&home.join("plugins"), &[Harness::Opencode], Kind::Plugin);
            plan.share(file, Format::Json, all, &["mcp", "servers"], true)?;
            for (name, file) in source.tree("opencode/plugins")? {
                plan.files.insert(home.join("plugins").join(name), file);
            }
        }

        // Codex and OpenCode both read this skills folder.
        let readers = [Harness::Codex, Harness::Opencode];
        let readers: Vec<Harness> = readers.into_iter().filter(|h| config.has(*h)).collect();
        if !readers.is_empty() {
            plan.skills(&skills, &paths.home.join(".agents/skills"), &readers);
        }
        Ok(plan)
    }

    /// A harness file can tune a server from `mcp.json`. When that server is off or skipped here,
    /// the tuning alone would be an invalid server, and Codex refuses to start with one.
    fn drop_partial_servers(&mut self, servers: Option<&mut Value>, known: &BTreeSet<String>) {
        let Some(servers) = servers.and_then(Value::as_object_mut) else {
            return;
        };
        servers.retain(|name, server| {
            let whole = server.get("command").is_some() || server.get("url").is_some();
            if !whole && !known.contains(name) {
                self.warnings.push(format!(
                    "Ignored settings for the MCP server `{name}`. Add the server to mcp.json."
                ));
            }
            whole
        });
    }

    fn label(&mut self, path: &Path, agents: &[Harness], kind: Kind) {
        let agents = agents.to_vec();
        self.labels
            .insert(path.to_path_buf(), Label { agents, kind });
    }

    fn folder(&mut self, root: &Path, tree: Tree) {
        if tree.is_empty() {
            return;
        }
        self.folders.insert(root.to_path_buf());
        for (name, file) in tree {
            self.files.insert(root.join(name), file);
        }
    }

    fn skills(&mut self, skills: &BTreeMap<String, Tree>, dir: &Path, agents: &[Harness]) {
        for (name, tree) in skills {
            self.label(&dir.join(name), agents, Kind::Skill(name.clone()));
            self.folder(&dir.join(name), tree.clone());
        }
    }

    fn instructions(
        &mut self,
        source: &Source,
        agent: Harness,
        folder: &str,
        file: PathBuf,
    ) -> Result<()> {
        self.label(&file, &[agent], Kind::Instructions);
        if let Some(text) = source.instructions(folder)? {
            let bytes = text.into_bytes();
            self.files.insert(file, File { bytes, mode: 0o644 });
        }
        Ok(())
    }

    /// `tables` is the parent whose children are owned as a whole; `[""]` means the top level.
    fn share(
        &mut self,
        file: PathBuf,
        format: Format,
        value: Value,
        tables: &[&str],
        private: bool,
    ) -> Result<()> {
        let mut owned = BTreeSet::new();
        if !tables.is_empty() {
            let parent: KeyPath = tables
                .iter()
                .filter(|t| !t.is_empty())
                .map(|t| t.to_string())
                .collect();
            let table = parent.iter().try_fold(&value, |value, key| value.get(key));
            for name in table
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(Map::keys)
            {
                let mut path = parent.clone();
                path.push(name.clone());
                owned.insert(path);
            }
        }
        let mut values = leaves(&value);
        // An empty parent only means that there are no servers.
        values.retain(|key, value| {
            !(value.as_object().is_some_and(Map::is_empty)
                && key.iter().map(String::as_str).eq(tables.iter().copied()))
        });
        if format == Format::Toml && values.values().any(has_null) {
            bail!(
                "Couldn't write {}. Remove the null value, because TOML has none.",
                file.display()
            );
        }
        if !values.is_empty() {
            let keys = Keys {
                format,
                values,
                tables: owned,
                private,
            };
            self.shared.insert(file, keys);
        }
        Ok(())
    }
}

fn has_null(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.iter().any(has_null),
        Value::Object(map) => map.values().any(has_null),
        _ => false,
    }
}

/// Replaces `${AGENTCFG_HOOKS}` with the folder the shared hook scripts are synced to.
fn fill_hooks(mut value: Value, paths: &Paths) -> Value {
    fn walk(value: &mut Value, dir: &str) {
        match value {
            Value::String(text) => *text = text.replace("${AGENTCFG_HOOKS}", dir),
            Value::Array(items) => items.iter_mut().for_each(|v| walk(v, dir)),
            Value::Object(map) => map.values_mut().for_each(|v| walk(v, dir)),
            _ => {}
        }
    }
    walk(&mut value, &paths.hooks().to_string_lossy());
    value
}

fn read_servers(
    source: &Source,
    paths: &Paths,
    secrets: &Secrets,
    warnings: &mut Vec<String>,
) -> Result<(BTreeMap<String, Server>, BTreeSet<String>)> {
    let mut out = BTreeMap::new();
    let mut known = BTreeSet::new();
    for (name, value) in source.servers()? {
        known.insert(name.clone());
        let context = || format!("Couldn't use the MCP server `{name}`");
        let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if name.is_empty() || !name.chars().all(valid) {
            bail!(
                "{}. Use only letters, digits, - and _ in the name.",
                context()
            );
        }
        let mut value = fill_hooks(value, paths);
        if value.get("disabled") == Some(&Value::Bool(true)) {
            continue;
        }
        let mut missing = BTreeSet::new();
        secrets
            .fill(&mut value, &mut missing)
            .with_context(context)?;
        // This is checked before a server is skipped, so that a typo fails on every machine.
        let server = parse_server(value).with_context(context)?;
        if missing.is_empty() {
            out.insert(name, server);
        } else {
            let names: Vec<_> = missing.into_iter().collect();
            warnings.push(format!(
                "Skipped the MCP server `{name}`. Set {} in {}.",
                names.join(", "),
                paths.show(&paths.secrets())
            ));
        }
    }
    Ok((out, known))
}

fn parse_server(value: Value) -> Result<Server> {
    let Value::Object(mut map) = value else {
        bail!("It must be a JSON object");
    };
    map.shift_remove("disabled");
    let kind = map.shift_remove("type");
    let kind = kind.as_ref().and_then(Value::as_str);
    let mut strings = |key: &str| -> Result<Map<String, Value>> {
        match map.shift_remove(key) {
            None => Ok(Map::new()),
            Some(Value::Object(map)) if map.values().all(Value::is_string) => Ok(map),
            Some(_) => bail!("`{key}` must be an object with text values"),
        }
    };
    let env = strings("env")?;
    let headers = strings("headers")?;
    let args = match map.shift_remove("args") {
        None => Vec::new(),
        Some(args) => {
            serde_json::from_value(args).context("`args` must be a list of text values")?
        }
    };
    let command = map.shift_remove("command");
    let url = map.shift_remove("url");
    if let Some(key) = map.keys().next() {
        bail!("mcp.json doesn't support `{key}`. Put it in the harness's own config file.");
    }
    match (command, url) {
        (Some(Value::String(command)), None) if headers.is_empty() => {
            if !matches!(kind, None | Some("stdio")) {
                bail!("Set its `type` to `stdio`, or remove `type`.");
            }
            Ok(Server::Local { command, args, env })
        }
        (None, Some(Value::String(url))) if env.is_empty() && args.is_empty() => {
            if !matches!(kind, None | Some("http" | "streamable-http")) {
                bail!("Set its `type` to `http`, the only one that every harness supports.");
            }
            Ok(Server::Remote { url, headers })
        }
        _ => bail!(
            "Give it a `command` with optional `args` and `env`, or a `url` with optional `headers`."
        ),
    }
}

fn map_servers(servers: &BTreeMap<String, Server>, to: fn(&Server) -> Value) -> Value {
    let mut out = Map::new();
    for (name, server) in servers {
        out.insert(name.clone(), to(server));
    }
    Value::Object(out)
}

/// Drops empty `env`, `args` and `headers`.
fn compact(mut value: Value) -> Value {
    if let Some(map) = value.as_object_mut() {
        map.retain(|_, v| v != &json!([]) && v != &json!({}));
    }
    value
}

fn claude_server(server: &Server) -> Value {
    compact(match server {
        Server::Local { command, args, env } => {
            json!({ "command": command, "args": args, "env": env })
        }
        Server::Remote { url, headers } => {
            json!({ "type": "http", "url": url, "headers": headers })
        }
    })
}

fn codex_server(server: &Server) -> Value {
    compact(match server {
        Server::Local { command, args, env } => {
            json!({ "command": command, "args": args, "env": env })
        }
        Server::Remote { url, headers } => json!({ "url": url, "http_headers": headers }),
    })
}

fn antigravity_server(server: &Server) -> Value {
    compact(match server {
        Server::Local { command, args, env } => {
            json!({ "command": command, "args": args, "env": env })
        }
        Server::Remote { url, headers } => json!({ "serverUrl": url, "headers": headers }),
    })
}

fn opencode_server(server: &Server) -> Value {
    compact(match server {
        Server::Local { command, args, env } => {
            let command: Vec<_> = std::iter::once(command).chain(args).collect();
            json!({ "type": "local", "command": command, "environment": env })
        }
        Server::Remote { url, headers } => {
            json!({ "type": "remote", "url": url, "headers": headers })
        }
    })
}

/// Claude Code keeps user MCP servers in `~/.claude.json`, which it rewrites all the time.
/// A plugin in the skills folder carries servers and hooks without touching that file.
fn claude_plugin(servers: &BTreeMap<String, Server>, hooks: Option<&Value>) -> Result<Tree> {
    let mut tree = Tree::new();
    if !servers.is_empty() {
        let file = json!({ "mcpServers": map_servers(servers, claude_server) });
        tree.insert(".mcp.json".into(), json_file(&file, 0o600)?);
    }
    if let Some(hooks) = hooks {
        tree.insert("hooks/hooks.json".into(), json_file(hooks, 0o644)?);
    }
    if !tree.is_empty() {
        let manifest = json!({
            "name": PLUGIN,
            "version": "1.0.0",
            "description": "MCP servers and hooks from your config repo",
        });
        tree.insert(
            ".claude-plugin/plugin.json".into(),
            json_file(&manifest, 0o644)?,
        );
    }
    Ok(tree)
}

fn json_file(value: &Value, mode: u32) -> Result<File> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(File { bytes, mode })
}
