//! Finds the changes on this machine that `agentcfg upload` can send.
//!
//! An edit in a synced file goes back to the repo file that the text or key came from. Skills, MCP
//! servers and settings that only exist on this machine become new items.

use super::secret::{
    is_harmless, is_reference, is_secret_name, is_secret_setting, is_variable, secret_in_file,
    secret_in_setting,
};
use super::server::{Names, Protector, Server, references};
use super::{Accept, Action, Edit, Item};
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
    names: Names,
    /// Names that the config repo already uses.
    reserved: BTreeSet<String>,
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

impl SettingsFile {
    /// Whether the file can be parsed, or doesn't exist.
    fn readable(&self) -> bool {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return !self.path.exists();
        };
        Doc::parse(self.format, &text).is_ok()
    }
}

impl<'a> Finder<'a> {
    pub fn new(paths: &'a Paths, config: &'a Config, secrets: &'a Secrets) -> Result<Self> {
        let source = Source::open(paths, config)?;
        Ok(Finder {
            paths,
            config,
            secrets,
            reserved: source.referenced_names()?,
            source,
            plan: Plan::build(paths, config, secrets)?,
            names: Names::default(),
        })
    }

    /// Returns the changes, and the files that could not be read.
    pub fn find(&self, state: &State) -> Result<(Vec<Item>, Vec<String>)> {
        let mut items = Vec::new();
        let outcome = apply::compare(&self.plan, state);
        let mut problems: Vec<String> = outcome
            .problems
            .iter()
            .map(|(path, problem)| format!("{}: {problem}", self.paths.show(path)))
            .collect();
        for kept in outcome.kept {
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
            self.attach_scripts(item);
            self.check(item);
        }
        for file in self.settings_files()? {
            let name = self.paths.show(&file.path);
            if !file.readable() && !problems.iter().any(|p| p.starts_with(&name)) {
                problems.push(format!("{name}: Couldn't read it. Fix the syntax."));
            }
        }
        Ok((items, problems))
    }

    /// Adds the scripts that a hook runs and that the repo doesn't have. Without them, the hook would
    /// fail on every other machine.
    fn attach_scripts(&self, item: &mut Item) {
        let mut scripts = Vec::new();
        for edit in &item.edits {
            let Action::Set(_, value) = &edit.action else {
                continue;
            };
            let text = value.to_string();
            for part in text.split("${AGENTCFG_HOOKS}/").skip(1) {
                let end = |c: char| c.is_whitespace() || "\"'\\;|&<>()$`".contains(c);
                let name = part.split(end).next().unwrap_or_default();
                let rel = format!("hooks/{name}");
                let path = self.paths.hooks().join(name);
                if name.is_empty()
                    || name.contains("..")
                    || !self.source.layers_with(&rel).is_empty()
                {
                    continue;
                }
                match read_file(&path) {
                    Ok(file) => scripts.push(Edit {
                        layer: edit.layer.clone(),
                        rel,
                        action: Action::Write { file, base: None },
                    }),
                    Err(_) if edit.rel == "mcp.json" => {} // A server can also use a data folder.
                    Err(_) => item.warnings.push(format!(
                        "It runs {}, which doesn't exist.",
                        self.paths.show(&path)
                    )),
                }
            }
        }
        scripts.retain(|edit| {
            !item
                .edits
                .iter()
                .any(|other| other.rel == edit.rel && other.layer == edit.layer)
        });
        item.edits.extend(scripts);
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
                    secret_in_file(&edit.rel, base, &file.bytes, self.secrets)
                        .map(|place| format!("{place} looks like it has a password or token."))
                }
                Action::Set(key, value) => self
                    .secret_in(key, value)
                    .map(|name| format!("{name} looks like a password or token.")),
                Action::Remove(_) => None,
            };
            if problem.is_some() {
                item.problem = problem;
                return;
            }
        }
    }

    /// Returns the name of the first part of a setting that looks like a secret.
    fn secret_in(&self, key: &[String], value: &Value) -> Option<String> {
        match value {
            Value::Object(map) => map.iter().find_map(|(name, value)| {
                self.secret_in(&[key, std::slice::from_ref(name)].concat(), value)
            }),
            Value::Array(items) => {
                // In `["--token", "abc"]`, only the first part says what the second one is.
                let whole = secret_in_setting(&value.to_string(), self.secrets);
                let part = || items.iter().find_map(|value| self.secret_in(key, value));
                if whole { Some(key.join(".")) } else { part() }
            }
            Value::String(text) => {
                let name = key.last().map(String::as_str).unwrap_or_default();
                let inside = |group: &str| key.iter().rev().skip(1).any(|part| part == group);
                // Variables and headers are often called just `KEY`.
                let named = if ["env", "headers", "http_headers"].iter().any(|g| inside(g)) {
                    is_secret_name(name)
                } else {
                    is_secret_setting(name)
                };
                let literal = !text.trim().is_empty()
                    && !is_reference(text)
                    && !is_harmless(text)
                    && !is_variable(text);
                ((named && literal) || secret_in_setting(text, self.secrets)).then(|| key.join("."))
            }
            _ => None,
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
            ..Item::default()
        };
        let accept = vec![(
            path.to_path_buf(),
            vec![(path.to_path_buf(), current.to_vec())],
        )];
        let folder = agent.folder();
        match kind {
            Kind::Instructions => {
                let parts = self.source.instruction_parts(folder)?;
                let texts: Vec<&str> = parts.iter().map(|(_, text)| text.trim()).collect();
                let Ok(current) = std::str::from_utf8(current) else {
                    item.problem = Some("It isn't a text file.".into());
                    return Ok(item);
                };
                item.accept = accept;
                for ((file, old), new) in parts.iter().zip(split_instructions(&texts, current)) {
                    if new == old.trim().replace("\r\n", "\n") {
                        continue;
                    }
                    let windows = old.contains("\r\n");
                    let new = if windows {
                        new.replace('\n', "\r\n")
                    } else {
                        new
                    };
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
                item.accept = accept;
                item.edits.push(Edit {
                    layer: self.source.layers_with(&rel).pop(),
                    rel,
                    action: Action::Write {
                        file: File {
                            bytes: current.to_vec(),
                            ..read_file(path)?
                        },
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
                let other = value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(key, _)| key.as_str());
                let other: Vec<&str> = other.filter(|key| *key != "hooks").collect();
                if !other.is_empty() {
                    let names = clean(&other.join(", "));
                    item.note += &paint(DIM, format!("  without {names}"));
                }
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
        let new = match Server::read(agent, new) {
            Ok(new) => new,
            Err(e) => {
                item.problem = Some(format!("MCP server {name}: {e}"));
                return Ok(());
            }
        };
        let old = Server::read(agent, old)?;
        let rel = "mcp.json";
        let top = vec!["mcpServers".to_string(), name.to_string()];
        let at = |field: &str| [top.clone(), vec![field.to_string()]].concat();
        // A layer that defines the whole server replaces the layers below it. Those only matter for
        // other machines.
        let has = |layer: &str, key: &[String]| {
            let value = self.source.layer_value(layer, rel).unwrap_or(Value::Null);
            key.iter()
                .try_fold(&value, |value, key| value.get(key))
                .is_some()
        };
        let mut layers = Vec::new();
        let mut owner = None;
        for layer in self.source.layers_with(rel).into_iter().rev() {
            layers.push(layer.clone());
            if has(&layer, &at("command")) || has(&layer, &at("url")) {
                owner = Some(layer);
                break;
            }
        }
        let Some(owner) = owner else {
            // This harness has a server that is not in mcp.json.
            let (rel, parent) = match agent {
                Harness::Codex => ("codex/config.toml", "mcp_servers"),
                _ => ("opencode/opencode.json", "mcp.servers"),
            };
            item.problem = Some(format!("Edit {parent}.{name} in {rel} in the config repo."));
            return Ok(());
        };
        // The harness's own file can replace a part of the server for that harness alone. An edit of
        // `mcp.json` would then change every other harness, and not this one.
        if let Some((rel, parent)) = extra_place(agent) {
            let parent = [parent, vec![name.to_string()]].concat();
            let fields = [
                "command",
                "args",
                "env",
                "environment",
                "url",
                "headers",
                "http_headers",
            ];
            let own = fields.iter().any(|field| {
                let key = [parent.clone(), vec![field.to_string()]].concat();
                self.layer_with(rel, &key).is_some()
            });
            if own {
                item.problem = Some(format!(
                    "Edit {} in {rel} in the config repo.",
                    parent.join(".")
                ));
                return Ok(());
            }
        }
        let servers = self.source.servers()?;
        let repo = Server::read(Harness::Claude, servers.get(name).unwrap_or(&Value::Null))?;
        let mut protector = self.protector(name);
        protector.used = references(&repo.standard());
        let mut edits: Vec<Edit> = Vec::new();
        let mut hidden = None;
        let mut set =
            |rel: &str, key: KeyPath, value: Option<Value>, layers: Vec<String>| match value {
                Some(value) => edits.push(Edit {
                    layer: layers.first().cloned(),
                    rel: rel.into(),
                    action: Action::Set(key, value),
                }),
                // Without the value in the profile, the common one would come back. Removing that
                // one as well would change machines with another profile.
                None if layers.len() > 1 => hidden = Some(key[1..].join(".")),
                None => edits.extend(layers.into_iter().map(|layer| Edit {
                    layer: Some(layer),
                    rel: rel.into(),
                    action: Action::Remove(key.clone()),
                })),
            };
        if old.command.is_some() != new.command.is_some() {
            let mut server = new.clone();
            protector.server(&mut server);
            set(rel, top, Some(server.standard()), vec![owner]);
        } else {
            let with = |key: &KeyPath| -> Vec<String> {
                let found: Vec<String> = layers.iter().filter(|l| has(l, key)).cloned().collect();
                if found.is_empty() {
                    vec![owner.clone()]
                } else {
                    found
                }
            };
            if let Some(command) = &new.command
                && new.command != old.command
            {
                let value = protector.plain(command);
                set(rel, at("command"), Some(value.into()), with(&at("command")));
            }
            if let Some(url) = &new.url
                && new.url != old.url
            {
                let value = protector.url(repo.url.as_deref(), url);
                if repo.url.as_ref() != Some(&value) {
                    set(rel, at("url"), Some(value.into()), with(&at("url")));
                }
            }
            if new.args != old.args {
                let args = protector.args(&old.args, &repo.args, &new.args);
                if args != repo.args {
                    let value = (!args.is_empty()).then(|| json!(args));
                    set(rel, at("args"), value, with(&at("args")));
                }
            }
            for (field, old, new, repo) in [
                ("env", &old.env, &new.env, &repo.env),
                ("headers", &old.headers, &new.headers, &repo.headers),
            ] {
                for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
                    if old.get(key) == new.get(key) {
                        continue;
                    }
                    let path = [at(field), vec![key.clone()]].concat();
                    let repo = repo.get(key).map(String::as_str);
                    let value = new.get(key).map(|value| match field {
                        "env" => protector.env(key, repo, value),
                        _ => protector.header(key, repo, value),
                    });
                    if value.is_none() || value.as_deref() != repo {
                        let layers = with(&path);
                        set(rel, path, value.map(Value::from), layers);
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
                let layer = self
                    .layer_with(rel, &key)
                    .unwrap_or_else(|| "common".into());
                set(rel, key, changed.cloned(), vec![layer]);
            }
        }
        let secrets = self.paths.show(&self.paths.secrets());
        for name in &protector.rotated {
            item.warnings.push(format!(
                "The new value of {name} isn't uploaded. Set it in {secrets}, or this machine goes back to the old one."
            ));
        }
        if edits.is_empty() && item.edits.is_empty() && !protector.rotated.is_empty() {
            let names = protector.rotated.join(", ");
            item.problem = Some(format!(
                "Only a secret changed. Set {names} in {secrets} and sync."
            ));
        }
        if let Some(key) = hidden {
            item.problem = Some(format!(
                "Several folders set {key}. Remove it in the config repo."
            ));
        }
        if protector.problem.is_some() {
            item.problem = protector.problem;
        }
        item.edits.extend(edits);
        self.keep_secrets(item, protector.new);
        Ok(())
    }

    fn protector<'b>(&'b self, server: &'b str) -> Protector<'b> {
        Protector {
            server,
            known: self.secrets,
            names: &self.names,
            reserved: &self.reserved,
            used: BTreeSet::new(),
            hooks: self.paths.hooks().to_string_lossy().into_owned(),
            new: Vec::new(),
            problem: None,
            rotated: Vec::new(),
        }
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
                let value = std::env::var(&name).ok();
                let value = value.filter(|v| {
                    let usable = !v.is_empty() && !v.contains('\n');
                    // A value for a name that another server uses would start that server too.
                    usable && is_secret_name(&name) && !self.reserved.contains(&name)
                });
                match value {
                    Some(value) => item.secrets.push((name, value)),
                    None => item.warnings.push(format!(
                        "Set {name} in {}, or this MCP server is skipped.",
                        self.paths.show(&self.paths.secrets())
                    )),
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
                let synced = |name: &Path| self.plan.files.contains_key(&path.join(name));
                let (files, skipped, problem) = match local_tree(&path, synced) {
                    Ok((files, skipped)) => (files, skipped, None),
                    Err(e) => (Tree::new(), Vec::new(), Some(format!("{e:#}"))),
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
                        skipped,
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
            let note = note + &skill.skipped_note();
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
                    note: paint(DIM, count(skill.files.len() as i64, "file"))
                        + &skill.skipped_note(),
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
            let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
            let server = match Server::read(agent, &value) {
                Ok(_) if !name.chars().all(valid) => {
                    Err("Rename it. Use only letters, digits, - and _.".to_string())
                }
                Ok(server) => Ok(server),
                Err(e) => Err(e.to_string()),
            };
            let server = match server {
                Ok(server) => server,
                Err(problem) => {
                    let item = Item {
                        kind: "MCP server",
                        name,
                        agents: vec![agent],
                        problem: Some(problem),
                        ..Item::default()
                    };
                    items.push((Server::default(), item));
                    continue;
                }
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
            let mut protector = self.protector(&name);
            protector.server(&mut protected);
            let (new, problem) = (protector.new, protector.problem);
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
                problem,
                ..Item::default()
            };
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
                    let option = key.join(".");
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
                        let value = if self.secret_in(key, value).is_some() {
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
                let same = |other: &Item| {
                    other.name == item.name
                        && other.agents == item.agents
                        && other.edits == item.edits
                };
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
                accept: vec![(path.clone(), vec![(path, text.clone().into_bytes())])],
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
                let Ok(file) = read_file(&path) else {
                    continue; // A broken link has nothing to upload.
                };
                items.push(Item {
                    kind: "Plugin",
                    accept: vec![(path.clone(), vec![(path, file.bytes.clone())])],
                    agents: vec![Harness::Opencode],
                    edits: vec![Edit {
                        layer: None,
                        rel: format!("opencode/plugins/{name}"),
                        action: Action::Write { file, base: None },
                    }],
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
    /// Generated and private files that are left out.
    skipped: Vec<String>,
    problem: Option<String>,
}

impl LocalSkill {
    fn accept(&self) -> Vec<Accept> {
        let files = |folder: &PathBuf| {
            let files = self.files.iter();
            files
                .map(|(name, file)| (folder.join(name), file.bytes.clone()))
                .collect()
        };
        self.folders
            .iter()
            .map(|folder| (folder.clone(), files(folder)))
            .collect()
    }

    fn skipped_note(&self) -> String {
        if self.skipped.is_empty() {
            return String::new();
        }
        let names = clean(&self.skipped.join(", "));
        paint(DIM, format!("  without {names}"))
    }
}

fn read_file(path: &Path) -> Result<File> {
    let executable = std::fs::metadata(path)?.permissions().mode() & 0o100 != 0;
    Ok(File {
        bytes: std::fs::read(path)?,
        mode: if executable { 0o755 } else { 0o644 },
    })
}

/// Reads a skill, and lists what it leaves out: files that a program generated, and files that hold
/// secrets. Files that the repo already has are never left out.
fn local_tree(root: &Path, synced: impl Fn(&Path) -> bool) -> Result<(Tree, Vec<String>)> {
    const SKIP: &[&str] = &["node_modules", "venv", "__pycache__"];
    let mut out = Tree::new();
    let mut skipped = Vec::new();
    let mut size = 0;
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        if folder.components().count() > root.components().count() + 10 {
            bail!("It has too many nested folders.");
        }
        for entry in std::fs::read_dir(&folder)? {
            let path = entry?.path();
            let rel = path.strip_prefix(root)?.to_path_buf();
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            // Hidden files are often private, such as `.netrc` and `.envrc`.
            let private = [".pem", ".key", ".p12", ".pfx"]
                .iter()
                .any(|end| name.ends_with(end))
                || name.starts_with("id_rsa")
                || name.starts_with("id_ed25519");
            let skip = SKIP.contains(&&*name)
                || name.starts_with('.')
                || name.ends_with(".pyc")
                || private;
            if skip && !synced(&rel) {
                skipped.push(rel.to_string_lossy().into_owned());
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                skipped.push(rel.to_string_lossy().into_owned());
                continue;
            };
            if meta.is_dir() {
                folders.push(path);
            } else if meta.is_file() {
                size += meta.len();
                if size > 5_000_000 {
                    bail!("It is larger than 5 MB.");
                }
                out.insert(rel, read_file(&path)?);
            }
        }
    }
    skipped.sort();
    Ok((out, skipped))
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
    // Some editors save other line endings, which would make every line look new.
    let synced = synced.replace("\r\n", "\n");
    let mut edited = edited.replace("\r\n", "\n");
    if !edited.ends_with('\n') {
        edited.push('\n');
    }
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
            similar::ChangeTag::Insert if change.value().starts_with("<!-- agentcfg ") => {}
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
