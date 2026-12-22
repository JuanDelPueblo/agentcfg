//! Finds the changes on this machine that `agentcfg upload` can send.
//!
//! An edit in a synced file goes back to the repo file that the text or key came from. Skills, MCP
//! servers and settings that only exist on this machine become new items.

use super::server::{
    Protector, Server, check_for_secrets, is_secret_name, references, secret_problem,
};
use super::{Action, Edit, Item};
use crate::apply::{self, KeptEdit, State};
use crate::config::{Config, Harness, Paths};
use crate::count;
use crate::doc::{self, Doc, Format, KeyPath, leaves};
use crate::harness::{Kind, PLUGIN, Plan};
use crate::preview::{DIM, GREEN, RED, clean, line_counts, paint};
use crate::secrets::Secrets;
use crate::source::{File, HEADER, Source, Tree};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Finds everything on this machine that the config repo doesn't have.
pub struct Finder<'a> {
    paths: &'a Paths,
    config: &'a Config,
    secrets: &'a Secrets,
    source: Source,
    plan: Plan,
}

/// A settings file of a harness, and the file in the repo that its keys belong to.
struct SettingsFile {
    agent: Harness,
    path: PathBuf,
    rel: String,
    format: Format,
    kind: &'static str,
    /// Keys that hold MCP servers, or state of this machine that no other machine should get.
    skip: &'static [&'static str],
}

impl<'a> Finder<'a> {
    pub fn new(paths: &'a Paths, config: &'a Config, secrets: &'a Secrets) -> Result<Self> {
        Ok(Finder {
            paths,
            config,
            secrets,
            source: Source::open(paths, config)?,
            plan: Plan::build(paths, config, secrets)?,
        })
    }

    pub fn find(&self, state: &State) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        for kept in apply::compare(&self.plan, state).kept {
            let label = kept
                .path
                .ancestors()
                .find_map(|path| self.plan.labels.get(path));
            let Some(label) = label else { continue };
            let item = match (&kept.edit, &label.kind) {
                // Skills are compared as whole folders below.
                (_, Kind::Skill(_)) => continue,
                (
                    KeptEdit::File {
                        synced, current, ..
                    },
                    kind,
                ) => self.edited_file(&kept.path, kind, label.agents[0], synced, current)?,
                (KeptEdit::Keys(keys), _) => self.edited_keys(&kept.path, label.agents[0], keys)?,
            };
            items.push(Item {
                agents: label.agents.clone(),
                ..item
            });
        }
        items.extend(self.edited_skills()?);
        items.sort_by(|a, b| a.name.cmp(&b.name));
        let mut new = self.new_skills()?;
        new.extend(self.new_servers()?);
        new.extend(self.new_settings()?);
        new.extend(self.new_files(state)?);
        items.extend(new);
        for item in &mut items {
            self.check(item);
        }
        Ok(items)
    }

    /// Blocks an item that contains a secret, so that it can't even be chosen.
    fn check(&self, item: &mut Item) {
        if item.problem.is_some() {
            return;
        }
        for edit in &item.edits {
            let problem = match &edit.action {
                Action::Write { file, base } => {
                    let base = base.as_deref();
                    check_for_secrets(&edit.rel, base, &file.bytes, self.secrets)
                        .err()
                        .map(|_| "It contains what looks like a password or token.".to_string())
                }
                Action::Set(key, value) => {
                    let literal = |v: &Value| {
                        v.as_str().is_some_and(|v| {
                            v.len() >= 8 && !v.contains("${") && !v.contains("{env:")
                        })
                    };
                    let named = leaves(&json!({ "value": value }))
                        .iter()
                        .any(|(path, value)| {
                            let name = path.last().filter(|_| path.len() > 1).or(key.last());
                            name.is_some_and(|name| is_secret_name(name)) && literal(value)
                        });
                    (named || secret_problem(&value.to_string(), self.secrets).is_some())
                        .then(|| format!("{} looks like a password or token.", key.join(".")))
                }
                Action::Remove(_) => None,
            };
            if problem.is_some() {
                item.problem = problem;
                return;
            }
        }
    }

    /// Puts `${AGENTCFG_HOOKS}` back in place of the folder on this machine.
    fn restore_hooks_folder(&self, value: &Value) -> Value {
        let folder = self.paths.hooks().to_string_lossy().into_owned();
        match value {
            Value::String(text) => text.replace(&folder, "${AGENTCFG_HOOKS}").into(),
            Value::Array(items) => items.iter().map(|v| self.restore_hooks_folder(v)).collect(),
            Value::Object(map) => {
                let entries = map
                    .iter()
                    .map(|(k, v)| (k.clone(), self.restore_hooks_folder(v)));
                Value::Object(entries.collect())
            }
            other => other.clone(),
        }
    }

    /// Returns the highest layer whose file has this key.
    fn layer_with(&self, rel: &str, key: &[String]) -> Option<String> {
        self.source
            .layers_with(rel)
            .into_iter()
            .rev()
            .find(|layer| {
                let value = self.source.layer_value(layer, rel).unwrap_or(Value::Null);
                key.iter()
                    .try_fold(&value, |value, key| value.get(key))
                    .is_some()
            })
    }

    fn edited_file(
        &self,
        path: &Path,
        kind: &Kind,
        agent: Harness,
        synced: &[u8],
        current: &[u8],
    ) -> Result<Item> {
        let mut item = Item {
            name: self.paths.show(path),
            note: line_counts(synced, current),
            accept: vec![(path.to_path_buf(), vec![path.to_path_buf()])],
            ..Item::default()
        };
        let folder = agent.folder();
        match kind {
            Kind::Instructions => {
                let parts = self.source.instruction_parts(folder)?;
                let texts: Vec<&str> = parts.iter().map(|(_, text)| text.trim()).collect();
                let Ok(current) = std::str::from_utf8(current) else {
                    item.problem = Some("It isn't a text file.".into());
                    return Ok(item);
                };
                for ((file, old), new) in parts.iter().zip(split_instructions(&texts, current)) {
                    if new == old.trim() {
                        continue;
                    }
                    let start = &old[..old.len() - old.trim_start().len()];
                    let end = &old[old.trim_end().len()..];
                    let end = if end.is_empty() { "\n" } else { end };
                    let (layer, rel) = file.split_once('/').context("a file without a layer")?;
                    let bytes = format!("{start}{new}{end}").into_bytes();
                    item.edits.push(Edit {
                        layer: Some(layer.into()),
                        rel: rel.into(),
                        action: Action::Write {
                            file: File { bytes, mode: 0o644 },
                            base: Some(old.clone().into_bytes()),
                        },
                    });
                }
                if item.edits.is_empty() {
                    item.problem = Some("Only the layout or the first line changed.".into());
                }
            }
            Kind::HookScripts | Kind::Plugin => {
                let (root, rel) = match kind {
                    Kind::HookScripts => (self.paths.hooks(), "hooks"),
                    _ => (
                        self.paths
                            .expand(&self.config.homes.opencode)?
                            .join("plugins"),
                        "opencode/plugins",
                    ),
                };
                let rel = format!("{rel}/{}", path.strip_prefix(&root)?.display());
                item.edits.push(Edit {
                    layer: self.source.layers_with(&rel).pop(),
                    rel,
                    action: Action::Write {
                        file: read_file(path)?,
                        base: Some(synced.to_vec()),
                    },
                });
            }
            Kind::ClaudePlugin if path.ends_with(".mcp.json") => {
                let parse = |bytes: &[u8]| -> Value {
                    serde_json::from_slice(bytes).unwrap_or(Value::Null)
                };
                let (synced, current) = (parse(synced), parse(current));
                if current.is_null() {
                    item.problem = Some("Couldn't read it. Fix the syntax.".into());
                }
                for (name, new) in current["mcpServers"].as_object().into_iter().flatten() {
                    match synced["mcpServers"].get(name) {
                        Some(old) if old != new => {
                            self.edited_server(&mut item, agent, name, old, new)?
                        }
                        _ => {}
                    }
                }
            }
            Kind::Hooks | Kind::ClaudePlugin if !path.ends_with("plugin.json") => {
                let rel = format!("{folder}/hooks.json");
                let layers = self.source.layers_with(&rel);
                let value: Value = serde_json::from_slice(current).unwrap_or(Value::Null);
                match (&layers[..], value.get("hooks")) {
                    ([layer], Some(hooks)) => item.edits.push(Edit {
                        layer: Some(layer.clone()),
                        rel,
                        action: Action::Set(vec!["hooks".into()], self.restore_hooks_folder(hooks)),
                    }),
                    (_, None) => item.problem = Some("Couldn't read it. Fix the syntax.".into()),
                    _ => {
                        item.problem = Some(format!(
                            "It combines {}. Edit those files in the config repo.",
                            layers
                                .iter()
                                .map(|l| format!("{l}/{rel}"))
                                .collect::<Vec<_>>()
                                .join(" and ")
                        ));
                    }
                }
            }
            _ => item.problem = Some("agentcfg generates this file.".into()),
        }
        if item.edits.is_empty() && item.problem.is_none() {
            item.problem = Some("Edit it in the config repo.".into());
        }
        Ok(item)
    }

    fn edited_keys(&self, path: &Path, agent: Harness, keys: &[apply::KeyChange]) -> Result<Item> {
        let mut item = Item {
            name: self.paths.show(path),
            ..Item::default()
        };
        let mut notes = Vec::new();
        let file = self
            .settings_files()?
            .into_iter()
            .find(|file| file.path == path);
        let tables = self.plan.shared.get(path).map(|keys| &keys.tables);
        let hooks = file.as_ref().is_some_and(|file| file.kind == "Hook");
        for change in keys {
            let (Some(old), Some(new)) = (&change.old, &change.new) else {
                continue;
            };
            let name = change.key.join(".");
            if tables.is_some_and(|tables| tables.contains(&change.key)) && !hooks {
                let name = change.key.last().context("a table without a name")?;
                self.edited_server(&mut item, agent, name, old, new)?;
                notes.push(format!("MCP server {}", clean(name)));
                continue;
            }
            let Some(file) = &file else { continue };
            let short = |value: &Value| {
                let text = clean(&self.secrets.redact(&value.to_string()));
                if text.chars().count() > 30 {
                    text.chars().take(30).chain("...".chars()).collect()
                } else {
                    text
                }
            };
            notes.push(if hooks {
                format!("Hook {}", clean(&name))
            } else {
                let (old, new) = (paint(RED, short(old)), paint(GREEN, short(new)));
                format!("{} {old} {} {new}", clean(&name), paint(DIM, "to"))
            });
            item.edits.push(Edit {
                layer: self.layer_with(&file.rel, &change.key),
                rel: file.rel.clone(),
                action: Action::Set(change.key.clone(), self.restore_hooks_folder(new)),
            });
        }
        if notes.len() > 2 {
            let more = notes.len() - 2;
            notes.truncate(2);
            notes.push(paint(DIM, format!("and {more} more")));
        }
        item.note = notes.join(", ");
        Ok(item)
    }

    /// Compares a server with its synced version, and changes only what differs. This keeps the
    /// `${NAME}` references in the parts that were not edited.
    fn edited_server(
        &self,
        item: &mut Item,
        agent: Harness,
        name: &str,
        old: &Value,
        new: &Value,
    ) -> Result<()> {
        let (Some(old), Some(new)) = (Server::read(agent, old), Server::read(agent, new)) else {
            item.problem = Some(format!(
                "The MCP server {name} needs either a command or a URL."
            ));
            return Ok(());
        };
        let rel = "mcp.json";
        let top = vec!["mcpServers".to_string(), name.to_string()];
        let at = |field: &str| [top.clone(), vec![field.to_string()]].concat();
        let owner = self
            .layer_with(rel, &at("command"))
            .or_else(|| self.layer_with(rel, &at("url")));
        let mut protector = Protector {
            server: name,
            known: self.secrets,
            new: Vec::new(),
        };
        let mut set = |layer: Option<String>, rel: &str, key: KeyPath, value: Option<Value>| {
            let action = match value {
                Some(value) => Action::Set(key, value),
                None => Action::Remove(key),
            };
            item.edits.push(Edit {
                layer: layer.or(Some("common".into())),
                rel: rel.into(),
                action,
            });
        };
        let Some(owner) = owner else {
            // This harness has a server that is not in mcp.json.
            let (rel, parent) = match agent {
                Harness::Codex => ("codex/config.toml", vec!["mcp_servers"]),
                _ => ("opencode/opencode.json", vec!["mcp", "servers"]),
            };
            let mut key: KeyPath = parent.into_iter().map(String::from).collect();
            key.push(name.to_string());
            item.problem = Some(format!(
                "Edit {} in {rel} in the config repo.",
                key.join(".")
            ));
            return Ok(());
        };
        if old.command.is_some() != new.command.is_some() {
            let mut server = new.clone();
            protector.server(&mut server);
            set(Some(owner), rel, top, Some(server.standard()));
        } else {
            let layer = |key: &KeyPath| self.layer_with(rel, key).unwrap_or(owner.clone());
            if new.command != old.command {
                let value = new.command.as_deref().map(|v| protector.plain(v).into());
                set(Some(layer(&at("command"))), rel, at("command"), value);
            }
            if new.url != old.url {
                let value = new.url.as_deref().map(|v| protector.plain(v).into());
                set(Some(layer(&at("url"))), rel, at("url"), value);
            }
            if new.args != old.args {
                let args: Vec<String> = new.args.iter().map(|arg| protector.plain(arg)).collect();
                let value = (!args.is_empty()).then(|| json!(args));
                set(Some(layer(&at("args"))), rel, at("args"), value);
            }
            for (field, old, new) in [
                ("env", &old.env, &new.env),
                ("headers", &old.headers, &new.headers),
            ] {
                for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
                    if old.get(key) != new.get(key) {
                        let path = [at(field), vec![key.clone()]].concat();
                        let value = new.get(key);
                        let value =
                            value.map(|v| protector.named(key, v, field == "headers").into());
                        set(Some(layer(&path)), rel, path, value);
                    }
                }
            }
        }
        for (key, value) in &old.extra {
            let changed = new.extra.get(key);
            if changed != Some(value)
                && let Some((rel, parent)) = extra_place(agent)
            {
                let key = [parent, vec![name.to_string()], key.clone()].concat();
                set(self.layer_with(rel, &key), rel, key, changed.cloned());
            }
        }
        self.keep_secrets(item, protector.new);
        Ok(())
    }

    /// Notes which values have to be saved on this machine for the references in an item.
    fn keep_secrets(&self, item: &mut Item, new: Vec<(String, String)>) {
        item.secrets.extend(new);
        for edit in &item.edits {
            let Action::Set(_, value) = &edit.action else {
                continue;
            };
            if edit.rel != "mcp.json" {
                continue;
            }
            for name in references(value) {
                let known = self
                    .secrets
                    .get(&name)
                    .is_some_and(|value| !value.is_empty())
                    || name == "AGENTCFG_HOOKS"
                    || item.secrets.iter().any(|(n, _)| *n == name);
                if known {
                    continue;
                }
                // Claude Code and OpenCode can read variables of the shell. agentcfg can't, because
                // it runs in the background.
                match std::env::var(&name) {
                    Ok(value) if !value.is_empty() && !value.contains('\n') => {
                        item.secrets.push((name, value));
                    }
                    _ => {
                        item.missing.insert(name);
                    }
                }
            }
        }
    }

    /// The folders with skills, and the agents that read them.
    fn skill_folders(&self) -> Result<Vec<(PathBuf, Vec<Harness>)>> {
        let mut out = Vec::new();
        if self.config.has(Harness::Claude) {
            for home in &self.config.homes.claude {
                out.push((
                    self.paths.expand(home)?.join("skills"),
                    vec![Harness::Claude],
                ));
            }
        }
        let shared = [Harness::Codex, Harness::Opencode];
        let shared: Vec<Harness> = shared.into_iter().filter(|h| self.config.has(*h)).collect();
        if !shared.is_empty() {
            out.push((self.paths.home.join(".agents/skills"), shared));
        }
        if self.config.has(Harness::Antigravity) {
            let folder = self.paths.home.join(".gemini/config/skills");
            out.push((folder, vec![Harness::Antigravity]));
        }
        Ok(out)
    }

    /// Finds skills by name and content. The same skill in two folders is one entry.
    fn local_skills(&self, synced: bool) -> Result<Vec<LocalSkill>> {
        let mut out: Vec<LocalSkill> = Vec::new();
        for (folder, agents) in self.skill_folders()? {
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            let mut names: Vec<String> = entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect();
            names.sort();
            for name in names {
                let path = folder.join(&name);
                if name.starts_with('.')
                    || name == PLUGIN
                    || self.plan.folders.contains(&path) != synced
                    || !path.join("SKILL.md").is_file()
                {
                    continue;
                }
                let (files, problem) = match local_tree(&path) {
                    Ok(files) => (files, None),
                    Err(e) => (Tree::new(), Some(format!("{e:#}"))),
                };
                match out.iter_mut().find(|s| s.name == name && s.files == files) {
                    Some(same) => {
                        same.folders.push(path);
                        same.agents.extend(&agents);
                    }
                    None => out.push(LocalSkill {
                        name,
                        folders: vec![path],
                        agents: agents.clone(),
                        files,
                        problem,
                    }),
                }
            }
        }
        Ok(out)
    }

    fn edited_skills(&self) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        for skill in self.local_skills(true)? {
            let folder = &skill.folders[0];
            let mut changed = Tree::new();
            for (name, file) in &skill.files {
                let synced = self.plan.files.get(&folder.join(name));
                if synced.is_none_or(|synced| synced.bytes != file.bytes) {
                    changed.insert(name.clone(), file.clone());
                }
            }
            if changed.is_empty() && skill.problem.is_none() {
                continue;
            }
            let rel = format!("skills/{}", skill.name);
            let layer = self.source.layers_with(&rel).pop();
            let base = |name: &PathBuf| {
                self.plan
                    .files
                    .get(&folder.join(name))
                    .map(|f| f.bytes.clone())
            };
            let note = match changed.iter().next() {
                Some((name, file)) if changed.len() == 1 => {
                    let old = base(name).unwrap_or_default();
                    format!(
                        "{} {}",
                        clean(&name.to_string_lossy()),
                        line_counts(&old, &file.bytes)
                    )
                }
                _ => count(changed.len() as i64, "file"),
            };
            items.push(Item {
                name: self.paths.show(folder),
                note,
                edits: changed
                    .iter()
                    .map(|(name, file)| Edit {
                        layer: layer.clone(),
                        rel: format!("{rel}/{}", name.display()),
                        action: Action::Write {
                            file: file.clone(),
                            base: base(name),
                        },
                    })
                    .collect(),
                accept: skill.accept(),
                agents: skill.agents,
                problem: skill.problem,
                ..Item::default()
            });
        }
        Ok(items)
    }

    fn new_skills(&self) -> Result<Vec<Item>> {
        let known = self.source.skills()?;
        let skills = self.local_skills(false)?.into_iter();
        let items = skills
            .filter(|skill| !known.contains_key(&skill.name))
            .map(|skill| {
                let edits = skill.files.iter().map(|(name, file)| Edit {
                    layer: None,
                    rel: format!("skills/{}/{}", skill.name, name.display()),
                    action: Action::Write {
                        file: file.clone(),
                        base: None,
                    },
                });
                Item {
                    kind: "Skill",
                    name: skill.name.clone(),
                    note: paint(DIM, count(skill.files.len() as i64, "file")),
                    edits: edits.collect(),
                    accept: skill.accept(),
                    agents: skill.agents,
                    problem: skill.problem,
                    ..Item::default()
                }
            });
        Ok(items.collect())
    }

    fn new_servers(&self) -> Result<Vec<Item>> {
        let mut found: Vec<(Harness, String, Value, bool)> = Vec::new();
        let mut add = |agent: Harness, path: &Path, format: Format, key: &[&str], user: bool| {
            let Ok(text) = std::fs::read_to_string(path) else {
                return;
            };
            let Ok(doc) = Doc::parse(format, &text) else {
                return;
            };
            let key: KeyPath = key.iter().map(|k| k.to_string()).collect();
            let servers = doc.get(&key).unwrap_or(Value::Null);
            for (name, server) in servers.as_object().into_iter().flatten() {
                found.push((agent, name.clone(), server.clone(), user));
            }
        };
        if self.config.has(Harness::Claude) {
            for home in &self.config.homes.claude {
                let home = self.paths.expand(home)?;
                // Claude Code keeps this file beside its default folder, and inside any other one.
                let default = home == self.paths.home.join(".claude");
                let file = if default {
                    self.paths.home.join(".claude.json")
                } else {
                    home.join(".claude.json")
                };
                add(Harness::Claude, &file, Format::Json, &["mcpServers"], true);
                let plugin = home.join("skills").join(PLUGIN).join(".mcp.json");
                add(
                    Harness::Claude,
                    &plugin,
                    Format::Json,
                    &["mcpServers"],
                    false,
                );
            }
        }
        for file in self.settings_files()? {
            match file.agent {
                Harness::Codex if file.kind == "Setting" => {
                    add(
                        file.agent,
                        &file.path,
                        Format::Toml,
                        &["mcp_servers"],
                        false,
                    );
                }
                Harness::Opencode => {
                    add(
                        file.agent,
                        &file.path,
                        Format::Json,
                        &["mcp", "servers"],
                        false,
                    );
                }
                _ => {}
            }
        }
        if self.config.has(Harness::Antigravity) {
            let file = self.paths.home.join(".gemini/config/mcp_config.json");
            add(
                Harness::Antigravity,
                &file,
                Format::Json,
                &["mcpServers"],
                false,
            );
        }

        let mut known: BTreeSet<String> = self.source.servers()?.keys().cloned().collect();
        for keys in self.plan.shared.values() {
            known.extend(keys.tables.iter().filter_map(|table| table.last().cloned()));
        }
        let mut items: Vec<(Server, Item)> = Vec::new();
        for (agent, name, value, user) in found {
            if known.contains(&name) {
                continue;
            }
            let hint = user.then(|| {
                format!("Claude Code now has {name} twice. Run `claude mcp remove --scope user {name}` to remove the old one.")
            });
            let Some(server) = Server::read(agent, &value) else {
                continue;
            };
            let earlier = items.iter_mut().find(|(s, item)| {
                item.name == name && {
                    let same = |a: &Server| Server {
                        extra: BTreeMap::new(),
                        ..a.clone()
                    };
                    same(s) == same(&server)
                }
            });
            if let Some((_, item)) = earlier {
                item.agents.push(agent);
                item.hint = item.hint.take().or(hint);
                self.add_extra(item, agent, &name, &server);
                continue;
            }
            let mut protected = server.clone();
            let mut protector = Protector {
                server: &name,
                known: self.secrets,
                new: Vec::new(),
            };
            protector.server(&mut protected);
            let mut item = Item {
                kind: "MCP server",
                note: clean(&self.secrets.redact(&protected.describe())),
                name: name.clone(),
                agents: vec![agent],
                edits: vec![Edit {
                    layer: None,
                    rel: "mcp.json".into(),
                    action: Action::Set(
                        vec!["mcpServers".into(), name.clone()],
                        protected.standard(),
                    ),
                }],
                hint,
                ..Item::default()
            };
            let new = protector.new;
            if new.iter().any(|(_, value)| value.contains('\n')) {
                item.problem = Some("It has a secret with more than one line.".into());
            }
            self.keep_secrets(&mut item, new);
            self.add_extra(&mut item, agent, &name, &server);
            items.push((server, item));
        }
        Ok(items.into_iter().map(|(_, item)| item).collect())
    }

    /// Adds the options of a server that only one harness has, in that harness's own file.
    fn add_extra(&self, item: &mut Item, agent: Harness, name: &str, server: &Server) {
        for (key, value) in &server.extra {
            match extra_place(agent) {
                Some((rel, parent)) => item.edits.push(Edit {
                    layer: None,
                    rel: rel.into(),
                    action: Action::Set(
                        [parent, vec![name.to_string()], key.clone()].concat(),
                        value.clone(),
                    ),
                }),
                None => {
                    let option = format!("{} = {value}", key.join("."));
                    item.problem = Some(format!("mcp.json doesn't support `{option}`."));
                }
            }
        }
    }

    fn settings_files(&self) -> Result<Vec<SettingsFile>> {
        let mut out = Vec::new();
        let mut add = |agent: Harness, path: PathBuf, rel: &str, kind, skip| {
            let format = if rel.ends_with(".toml") {
                Format::Toml
            } else {
                Format::Json
            };
            out.push(SettingsFile {
                agent,
                path,
                rel: rel.into(),
                format,
                kind,
                skip,
            });
        };
        if self.config.has(Harness::Claude) {
            for home in &self.config.homes.claude {
                let file = self.paths.expand(home)?.join("settings.json");
                add(
                    Harness::Claude,
                    file,
                    "claude/settings.json",
                    "Setting",
                    &["$schema"][..],
                );
            }
        }
        if self.config.has(Harness::Codex) {
            for home in &self.config.homes.codex {
                let file = self.paths.expand(home)?.join("config.toml");
                let skip = &[
                    "mcp_servers",
                    "projects",
                    "notice",
                    "marketplaces",
                    "hooks.state",
                ];
                add(Harness::Codex, file, "codex/config.toml", "Setting", skip);
            }
        }
        if self.config.has(Harness::Antigravity) {
            let gemini = self.paths.home.join(".gemini");
            let file = gemini.join("antigravity-cli/settings.json");
            let skip = &["$schema", "trustedWorkspaces", "trustedFolders", "hooks"];
            add(
                Harness::Antigravity,
                file,
                "antigravity/settings.json",
                "Setting",
                skip,
            );
            let file = gemini.join("config/hooks.json");
            add(
                Harness::Antigravity,
                file,
                "antigravity/hooks.json",
                "Hook",
                &[],
            );
        }
        if self.config.has(Harness::Opencode) {
            let home = self.paths.expand(&self.config.homes.opencode)?;
            let jsonc = home.join("opencode.jsonc");
            let file = if jsonc.exists() {
                jsonc
            } else {
                home.join("opencode.json")
            };
            add(
                Harness::Opencode,
                file,
                "opencode/opencode.json",
                "Setting",
                &["$schema", "mcp"],
            );
        }
        Ok(out)
    }

    /// Finds settings that the repo doesn't set, with one item for each top-level key.
    fn new_settings(&self) -> Result<Vec<Item>> {
        let mut items: Vec<Item> = Vec::new();
        for file in self.settings_files()? {
            let Ok(text) = std::fs::read_to_string(&file.path) else {
                continue;
            };
            let value = match file.format {
                Format::Json => doc::parse_jsonc(&text),
                Format::Toml => doc::parse_toml(&text),
            };
            let Ok(value) = value else { continue };
            let owned = self.plan.shared.get(&file.path);
            let mut groups: BTreeMap<String, Vec<(KeyPath, Value)>> = BTreeMap::new();
            for (key, value) in leaves(&value) {
                let name = key.join(".");
                let skipped = file
                    .skip
                    .iter()
                    .any(|s| name == *s || name.starts_with(&format!("{s}.")));
                let known = owned.is_some_and(|owned| {
                    owned
                        .values
                        .keys()
                        .any(|k| k.starts_with(&key) || key.starts_with(k))
                        || owned.tables.iter().any(|table| key.starts_with(table))
                });
                if !skipped && !known {
                    groups.entry(key[0].clone()).or_default().push((key, value));
                }
            }
            for (name, values) in groups {
                let shown = match &values[..] {
                    [(key, value)] => {
                        let secret = key.last().is_some_and(|name| is_secret_name(name))
                            || secret_problem(&value.to_string(), self.secrets).is_some();
                        let value = if secret {
                            "***".to_string()
                        } else {
                            value.to_string()
                        };
                        let text = format!("{} = {value}", key.join("."));
                        let short: String = text.chars().take(50).collect();
                        if short == text {
                            text
                        } else {
                            format!("{short}...")
                        }
                    }
                    _ => format!("{name} ({})", count(values.len() as i64, "value")),
                };
                let home = self.paths.home.to_string_lossy();
                let values: Vec<_> = values
                    .into_iter()
                    .map(|(k, v)| (k, self.restore_hooks_folder(&v)))
                    .collect();
                let local = values
                    .iter()
                    .any(|(_, value)| value.to_string().contains(&*home));
                let item = Item {
                    kind: file.kind,
                    name: self.secrets.redact(&shown),
                    note: if local {
                        paint(DIM, "uses a path on this machine")
                    } else {
                        String::new()
                    },
                    agents: vec![file.agent],
                    edits: values
                        .into_iter()
                        .map(|(key, value)| Edit {
                            layer: None,
                            rel: file.rel.clone(),
                            action: Action::Set(key, value),
                        })
                        .collect(),
                    ..Item::default()
                };
                // Two homes of one harness often have the same setting.
                let same = |other: &Item| other.name == item.name && other.agents == item.agents;
                if !items.iter().any(same) {
                    items.push(item);
                }
            }
        }
        Ok(items)
    }

    /// Finds whole files that the repo has nothing for: instructions, Codex hooks and plugins.
    fn new_files(&self, state: &State) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        let mut instructions = Vec::new();
        for home in self.config.homes.claude.iter().take(1) {
            instructions.push((Harness::Claude, self.paths.expand(home)?.join("CLAUDE.md")));
        }
        for home in self.config.homes.codex.iter().take(1) {
            let home = self.paths.expand(home)?;
            instructions.push((Harness::Codex, home.join("AGENTS.md")));
            let hooks = home.join("hooks.json");
            if self.config.has(Harness::Codex)
                && !self.plan.files.contains_key(&hooks)
                && !state.manages(&hooks)
                && let Ok(text) = std::fs::read_to_string(&hooks)
                && let Some(value) = doc::parse_jsonc(&text)
                    .ok()
                    .and_then(|v| v.get("hooks").cloned())
            {
                items.push(Item {
                    kind: "Hook",
                    name: self.paths.show(&hooks),
                    agents: vec![Harness::Codex],
                    edits: vec![Edit {
                        layer: None,
                        rel: "codex/hooks.json".into(),
                        action: Action::Set(
                            vec!["hooks".into()],
                            self.restore_hooks_folder(&value),
                        ),
                    }],
                    ..Item::default()
                });
            }
        }
        let opencode = self.paths.expand(&self.config.homes.opencode)?;
        instructions.push((
            Harness::Antigravity,
            self.paths.home.join(".gemini/AGENTS.md"),
        ));
        instructions.push((Harness::Opencode, opencode.join("AGENTS.md")));
        for (agent, path) in instructions {
            let skip = !self.config.has(agent) || self.plan.files.contains_key(&path);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if skip || text.trim().is_empty() || text.starts_with(HEADER) {
                continue;
            }
            items.push(Item {
                kind: "Text",
                name: self.paths.show(&path),
                note: line_counts(b"", text.as_bytes()),
                agents: vec![agent],
                edits: vec![Edit {
                    layer: None,
                    rel: format!("{}/extra.md", agent.folder()),
                    action: Action::Write {
                        file: File {
                            bytes: text.into_bytes(),
                            mode: 0o644,
                        },
                        base: None,
                    },
                }],
                accept: vec![(path.clone(), vec![path])],
                ..Item::default()
            });
        }
        if self.config.has(Harness::Opencode)
            && let Ok(entries) = std::fs::read_dir(opencode.join("plugins"))
        {
            for path in entries.flatten().map(|entry| entry.path()) {
                let kind = path.extension().and_then(|e| e.to_str());
                if self.plan.files.contains_key(&path) || !matches!(kind, Some("ts" | "js")) {
                    continue;
                }
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                items.push(Item {
                    kind: "Plugin",
                    agents: vec![Harness::Opencode],
                    edits: vec![Edit {
                        layer: None,
                        rel: format!("opencode/plugins/{name}"),
                        action: Action::Write {
                            file: read_file(&path)?,
                            base: None,
                        },
                    }],
                    accept: vec![(path.clone(), vec![path])],
                    name,
                    ..Item::default()
                });
            }
        }
        Ok(items)
    }
}

/// Where the options of one MCP server go that only this harness has.
fn extra_place(agent: Harness) -> Option<(&'static str, KeyPath)> {
    match agent {
        Harness::Codex => Some(("codex/config.toml", vec!["mcp_servers".into()])),
        Harness::Opencode => Some((
            "opencode/opencode.json",
            vec!["mcp".into(), "servers".into()],
        )),
        _ => None,
    }
}

struct LocalSkill {
    name: String,
    folders: Vec<PathBuf>,
    agents: Vec<Harness>,
    files: Tree,
    problem: Option<String>,
}

impl LocalSkill {
    fn accept(&self) -> Vec<(PathBuf, Vec<PathBuf>)> {
        let files = |folder: &PathBuf| self.files.keys().map(|name| folder.join(name)).collect();
        self.folders
            .iter()
            .map(|folder| (folder.clone(), files(folder)))
            .collect()
    }
}

fn read_file(path: &Path) -> Result<File> {
    let executable = std::fs::metadata(path)?.permissions().mode() & 0o100 != 0;
    Ok(File {
        bytes: std::fs::read(path)?,
        mode: if executable { 0o755 } else { 0o644 },
    })
}

/// Reads a skill, without files that a program generated.
fn local_tree(root: &Path) -> Result<Tree> {
    const SKIP: &[&str] = &["node_modules", "venv", "__pycache__", "target", "dist"];
    let mut out = Tree::new();
    let mut size = 0;
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        if folder.components().count() > root.components().count() + 10 {
            bail!("It has too many nested folders.");
        }
        for entry in std::fs::read_dir(&folder)? {
            let path = entry?.path();
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if name.starts_with('.') || name.ends_with(".pyc") || SKIP.contains(&&*name) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                folders.push(path);
            } else if meta.is_file() {
                size += meta.len();
                if size > 5_000_000 {
                    bail!("It is larger than 5 MB.");
                }
                out.insert(path.strip_prefix(root)?.to_path_buf(), read_file(&path)?);
            }
        }
    }
    Ok(out)
}

/// Finds out which source file each line of an edited instructions file belongs to. New lines belong
/// to the text before them, or to the first text at the start of the file.
fn split_instructions(parts: &[&str], edited: &str) -> Vec<String> {
    let mut synced = format!("{HEADER}\n\n");
    // The part that each line of the synced file came from.
    let mut owner: Vec<Option<usize>> = vec![None, None];
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            synced.push('\n');
            owner.push(None);
        }
        synced += part;
        synced.push('\n');
        owner.extend(part.lines().map(|_| Some(index)));
    }
    let edited = if edited.ends_with('\n') {
        edited.to_string()
    } else {
        format!("{edited}\n")
    };
    let mut out = vec![String::new(); parts.len()];
    let mut current = 0;
    // New text that replaces several parts belongs to the first of them.
    let mut replacing = false;
    let diff = similar::TextDiff::from_lines(synced.as_str(), edited.as_str());
    for change in diff.iter_all_changes() {
        let from = change
            .old_index()
            .and_then(|line| owner.get(line).copied().flatten());
        match change.tag() {
            similar::ChangeTag::Delete => {
                if let (Some(from), false) = (from, replacing) {
                    current = from;
                    replacing = true;
                }
            }
            similar::ChangeTag::Insert => out[current] += change.value(),
            similar::ChangeTag::Equal => {
                replacing = false;
                if let Some(from) = from {
                    current = from;
                    out[current] += change.value();
                }
            }
        }
    }
    out.iter().map(|text| text.trim().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edited_instructions_go_back_to_their_parts() {
        let text = |body: &str| format!("{HEADER}\n\n{body}");
        let split = |edited: &str| split_instructions(&["a1\n\na2", "b1"], edited);
        assert_eq!(split(&text("a1\n\na2\n\nb1\n")), ["a1\n\na2", "b1"]);
        assert_eq!(
            split(&text("a1\n\nnew\na2\n\nb1\nend\n")),
            ["a1\n\nnew\na2", "b1\nend"]
        );
        assert_eq!(
            split(&text("first\na1\n\na2\n\nb1")),
            ["first\na1\n\na2", "b1"]
        );
        assert_eq!(split(&text("a1\n\nb1\n")), ["a1", "b1"]);
        assert_eq!(split("a1\n\na2\nx\n\nb1\n"), ["a1\n\na2\nx", "b1"]);
        assert_eq!(split("rewritten\n"), ["rewritten", ""]);
    }
}
