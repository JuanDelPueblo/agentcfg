//! Shows changes in a terminal: a short summary, or every detail grouped by agent.
//!
//! Everything here returns text with color codes. The `anstream` macros that print it remove the
//! codes when the output is not a terminal or when `NO_COLOR` is set.

use crate::apply::{Change, KeyChange, Outcome, Why};
use crate::config::{Harness, Paths};
use crate::count;
use crate::doc::{KeyPath, leaves};
use crate::harness::{Kind, Label, Plan};
use crate::secrets::Secrets;
use anstyle::{AnsiColor, Style};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

pub const BOLD: Style = Style::new().bold();
pub const DIM: Style = Style::new().dimmed();
pub const GREEN: Style = AnsiColor::Green.on_default();
pub const YELLOW: Style = AnsiColor::Yellow.on_default();
pub const RED: Style = AnsiColor::Red.on_default();
const TITLE: Style = AnsiColor::Cyan.on_default().bold();

pub fn paint(style: Style, text: impl AsRef<str>) -> String {
    format!("{style}{}{style:#}", text.as_ref())
}

/// Replaces characters that could move the cursor, hide text, or reorder it. Text from a file must
/// not be able to disguise what the preview shows.
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\t' => c,
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                '\u{fffd}'
            }
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    /// The change touches something that agentcfg did not write.
    Replaced,
    Updated,
    New,
    Removed,
}

fn group(change: &Change) -> Group {
    match change {
        Change::MoveAside { .. } => Group::Replaced,
        Change::Remove { .. } => Group::Removed,
        Change::Write { why, .. } => match why {
            Why::New => Group::New,
            Why::LocalEdit | Why::Replace => Group::Replaced,
            _ => Group::Updated,
        },
        Change::Edit { old: None, .. } => Group::New,
        Change::Edit { backup, keys, .. } => {
            let yours = |k: &KeyChange| matches!(k.why, Why::LocalEdit | Why::Replace);
            if *backup || keys.iter().any(yours) {
                Group::Replaced
            } else {
                Group::Updated
            }
        }
    }
}

fn sign(group: Group) -> String {
    match group {
        Group::New => paint(GREEN, "+"),
        Group::Removed => paint(RED, "-"),
        Group::Replaced | Group::Updated => paint(YELLOW, "~"),
    }
}

fn verb_and_note(change: &Change) -> (&'static str, &'static str) {
    match change {
        Change::MoveAside { .. } => ("Replace", "current one backed up"),
        Change::Remove { edited: true, .. } => ("Remove", "local edit backed up"),
        Change::Remove { .. } => ("Remove", ""),
        Change::Write { why, .. } => match why {
            Why::New => ("Create", ""),
            Why::LocalEdit => ("Restore", "local edit backed up"),
            Why::Replace => ("Replace", "current one backed up"),
            _ => ("Update", ""),
        },
        Change::Edit { old: None, .. } => ("Create", ""),
        Change::Edit { backup: true, .. } => ("Edit", "current one backed up"),
        Change::Edit { .. } => ("Edit", ""),
    }
}

/// Describes one change in one line, for a sync that asks nothing.
pub fn line(change: &Change, paths: &Paths) -> String {
    let (verb, note) = verb_and_note(change);
    let path = clean(&paths.show(change.path()));
    let line = format!("{} {verb} {path}", sign(group(change)));
    if note.is_empty() {
        line
    } else {
        format!("{line}  {}", paint(DIM, note))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Status {
    New,
    Changed,
    Replaced,
    Removed,
}

/// Something in a change that a person knows by name.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Thing {
    Instructions,
    Skill(String),
    Server(String),
    Hook(String, String),
    Plugin(String),
    Setting(String),
}

pub struct Preview<'a> {
    paths: &'a Paths,
    secrets: &'a Secrets,
    plan: &'a Plan,
    agents: &'a [Harness],
    /// The changes, without the new files of a folder that is listed as replaced.
    changes: Vec<&'a Change>,
    /// Every change, for the parts that need the content of replaced folders.
    all: &'a [Change],
    problems: &'a [(PathBuf, String)],
}

impl<'a> Preview<'a> {
    pub fn new(
        paths: &'a Paths,
        secrets: &'a Secrets,
        plan: &'a Plan,
        agents: &'a [Harness],
        outcome: &'a Outcome,
    ) -> Self {
        let moved: Vec<&Path> = outcome
            .changes
            .iter()
            .filter(|c| matches!(c, Change::MoveAside { .. }))
            .map(Change::path)
            .collect();
        let mut preview = Preview {
            paths,
            secrets,
            plan,
            agents,
            changes: Vec::new(),
            all: &outcome.changes,
            problems: &outcome.problems,
        };
        let inside = |path: &Path| {
            moved
                .iter()
                .any(|root| path != *root && path.starts_with(root))
        };
        let mut changes: Vec<&Change> = outcome
            .changes
            .iter()
            .filter(|c| !inside(c.path()))
            .collect();
        changes.sort_by_key(|c| (preview.section(c), c.path().to_path_buf()));
        preview.changes = changes;
        preview
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    fn label(&self, path: &Path) -> Option<&Label> {
        path.ancestors().find_map(|path| self.plan.labels.get(path))
    }

    /// The agents that a change belongs to, as positions in the list of all agents. Changes without
    /// an agent sort last.
    fn section(&self, change: &Change) -> Vec<usize> {
        match self.label(change.path()) {
            Some(label) => {
                let position = |agent| self.agents.iter().position(|a| a == agent);
                label.agents.iter().filter_map(position).collect()
            }
            None => vec![usize::MAX],
        }
    }

    /// The summary: what is replaced, what is new, and what can run programs.
    pub fn summary(&self) -> String {
        let mut out = String::new();
        self.list(&mut out, Group::Replaced, YELLOW, "Replaced or edited");
        self.list(&mut out, Group::Updated, YELLOW, "Updated");
        self.new_things(&mut out);
        self.list(&mut out, Group::Removed, RED, "Removed");
        let programs = self.programs();
        if !programs.is_empty() {
            out += &format!("\n{}\n", paint(BOLD, "Runs programs on this machine"));
            for (kind, command) in &programs {
                out += &format!("  {kind:<10}  {command}\n");
            }
        }
        for warning in &self.plan.warnings {
            out += &format!("\n{} {}", paint(YELLOW, "Warning:"), clean(warning));
        }
        for (path, problem) in self.problems {
            let path = clean(&self.paths.show(path));
            out += &format!("\n{} {path}: {}", paint(RED, "Error:"), clean(problem));
        }
        if !self.plan.warnings.is_empty() || !self.problems.is_empty() {
            out.push('\n');
        }
        out
    }

    /// Counts the files, such as "4 replaced or edited, 13 new."
    pub fn totals(&self) -> String {
        let number = |wanted| self.changes.iter().filter(|c| group(c) == wanted).count();
        let parts: Vec<String> = [
            (number(Group::Replaced), "replaced or edited"),
            (number(Group::Updated), "updated"),
            (number(Group::New), "new"),
            (number(Group::Removed), "removed"),
        ]
        .iter()
        .filter(|(number, _)| *number > 0)
        .map(|(number, what)| format!("{number} {what}"))
        .collect();
        if parts.is_empty() {
            paint(BOLD, "No files will change.")
        } else {
            paint(BOLD, format!("{}.", parts.join(", ")))
        }
    }

    fn list(&self, out: &mut String, wanted: Group, style: Style, title: &str) {
        let changes: Vec<&&Change> = self.changes.iter().filter(|c| group(c) == wanted).collect();
        if changes.is_empty() {
            return;
        }
        *out += &format!("\n{}", paint(style, title));
        let backed_up = |c: &Change| verb_and_note(c).1.contains("backed up");
        if changes.iter().all(|c| backed_up(c)) {
            let folder = self.paths.show(&self.paths.backups());
            *out += &format!("  {}", paint(DIM, format!("a backup is kept in {folder}")));
        }
        out.push('\n');
        let names: Vec<String> = changes
            .iter()
            .map(|c| clean(&self.paths.show(c.path())))
            .collect();
        let width = names
            .iter()
            .map(|n| n.chars().count())
            .max()
            .unwrap_or(0)
            .min(44);
        for (change, name) in changes.iter().zip(&names) {
            let notes = self.notes(change);
            let mut notes = notes.iter();
            let first = notes.next().map(String::as_str).unwrap_or_default();
            let line = format!("  {} {name:<width$}  {first}", sign(wanted));
            *out += line.trim_end();
            out.push('\n');
            for note in notes {
                *out += &format!("    {:<width$}  {note}\n", "");
            }
        }
    }

    /// Says what a change does to a file that already exists.
    fn notes(&self, change: &Change) -> Vec<String> {
        let mut notes: Vec<String> = Vec::new();
        match change {
            Change::MoveAside { path } => {
                let what = if path.is_symlink() {
                    "link"
                } else {
                    "whole folder"
                };
                notes.push(paint(DIM, what));
            }
            Change::Remove { .. } => {}
            Change::Write {
                old, new, private, ..
            } if !private => notes.push(line_counts(old.as_deref().unwrap_or_default(), new)),
            Change::Write { .. } => {
                for (thing, status) in self.things(change) {
                    if let Thing::Server(name) = thing {
                        notes.push(server_note(&name, status));
                    }
                }
            }
            Change::Edit { keys, .. } => {
                let things = self.things(change);
                for (thing, status) in &things {
                    if let (Thing::Server(name), true) = (thing, *status != Status::New) {
                        notes.push(server_note(name, *status));
                    }
                }
                let tables = self.tables(change);
                for key in keys.iter().filter(|k| k.old.is_some()) {
                    if server_name(&key.key, tables).is_none() {
                        notes.push(self.key_change(key, 40));
                    }
                }
                if notes.is_empty() {
                    notes.push(paint(
                        DIM,
                        if keys.is_empty() {
                            "permissions"
                        } else {
                            "adds to it"
                        },
                    ));
                }
            }
        }
        if notes.len() > 5 {
            let more = notes.len() - 4;
            notes.truncate(4);
            notes.push(paint(DIM, format!("and {more} more")));
        }
        notes
    }

    /// Lists what each agent gets that it did not have before.
    fn new_things(&self, out: &mut String) {
        let mut added: BTreeMap<Thing, BTreeSet<usize>> = BTreeMap::new();
        let mut touched: BTreeMap<Thing, BTreeSet<usize>> = BTreeMap::new();
        for change in self.all {
            let agents = self.section(change);
            for (thing, status) in self.things(change) {
                if status == Status::New {
                    added.entry(thing.clone()).or_default().extend(&agents);
                }
                if status != Status::Removed {
                    touched.entry(thing).or_default().extend(&agents);
                }
            }
        }
        let everyone: BTreeSet<usize> = (0..self.agents.len()).collect();
        let for_all = |thing: &Thing| {
            self.agents.len() > 1 && touched.get(thing).is_some_and(|agents| *agents == everyone)
        };
        let mut rows: Vec<(&str, Vec<String>)> = Vec::new();
        let shared: Vec<&Thing> = added.keys().filter(|t| for_all(t)).collect();
        rows.push(("All agents", describe(&shared)));
        for (index, agent) in self.agents.iter().enumerate() {
            let own: Vec<&Thing> = added
                .iter()
                .filter(|(thing, agents)| agents.contains(&index) && !for_all(thing))
                .map(|(thing, _)| thing)
                .collect();
            rows.push((agent.name(), describe(&own)));
        }
        rows.retain(|(_, lines)| !lines.is_empty());
        if rows.is_empty() {
            return;
        }
        *out += &format!("\n{}\n", paint(GREEN, "New"));
        for (name, lines) in rows {
            for (index, line) in lines.iter().enumerate() {
                let name = if index == 0 { name } else { "" };
                *out += &format!("  {}  {line}\n", paint(TITLE, format!("{name:<11}")));
            }
        }
    }

    fn tables(&self, change: &Change) -> Option<&BTreeSet<KeyPath>> {
        self.plan.shared.get(change.path()).map(|keys| &keys.tables)
    }

    fn things(&self, change: &Change) -> Vec<(Thing, Status)> {
        let Some(label) = self.label(change.path()) else {
            return Vec::new();
        };
        let status = |why: &Why| match why {
            Why::New => Status::New,
            Why::Replace => Status::Replaced,
            Why::Remove => Status::Removed,
            _ => Status::Changed,
        };
        let mut out = Vec::new();
        match (change, &label.kind) {
            (Change::MoveAside { .. }, Kind::Skill(name)) => {
                out.push((Thing::Skill(name.clone()), Status::Replaced));
            }
            (Change::Write { why, .. }, Kind::Instructions) => {
                out.push((Thing::Instructions, status(why)));
            }
            (Change::Write { path, why, .. }, Kind::Skill(name)) => {
                let replaced = self.all.iter().any(
                    |c| matches!(c, Change::MoveAside { path: root } if path.starts_with(root)),
                );
                // A new file inside a known skill is a change to that skill.
                let is_new = *why == Why::New && path.ends_with("SKILL.md") && !replaced;
                let status = if is_new { Status::New } else { Status::Changed };
                out.push((Thing::Skill(name.clone()), status));
            }
            (Change::Write { path, why, .. }, Kind::Plugin) => {
                out.push((Thing::Plugin(file_name(path)), status(why)));
            }
            (Change::Write { path, old, new, .. }, Kind::Hooks | Kind::ClaudePlugin) => {
                let (old, new) = (parse(old.as_deref()), parse(Some(new)));
                if path.ends_with(".mcp.json") {
                    let (old, new) = (servers(&old), servers(&new));
                    for (name, server) in &new {
                        match old.get(name) {
                            None => out.push((Thing::Server(name.clone()), Status::New)),
                            Some(before) if before != server => {
                                out.push((Thing::Server(name.clone()), Status::Changed));
                            }
                            Some(_) => {}
                        }
                    }
                    let gone = old.keys().filter(|name| !new.contains_key(*name));
                    out.extend(gone.map(|name| (Thing::Server(name.clone()), Status::Removed)));
                } else if !path.ends_with("plugin.json") {
                    let before = hooks(&old);
                    let fresh = hooks(&new)
                        .into_iter()
                        .filter(|hook| !before.contains(hook));
                    out.extend(fresh.map(|(e, c)| (Thing::Hook(e, c), Status::New)));
                }
            }
            (Change::Edit { keys, .. }, kind) => {
                let tables = self.tables(change);
                let mut seen: BTreeMap<String, Vec<&KeyChange>> = BTreeMap::new();
                for key in keys {
                    if *kind == Kind::Hooks {
                        for (event, command) in key.new.iter().flat_map(|v| hooks_at(&key.key, v)) {
                            out.push((Thing::Hook(event, command), status(&key.why)));
                        }
                    } else if let Some(name) = server_name(&key.key, tables) {
                        seen.entry(name).or_default().push(key);
                    } else {
                        out.push((Thing::Setting(key.key.join(".")), status(&key.why)));
                    }
                }
                for (name, keys) in seen {
                    let whole =
                        |key: &&KeyChange| tables.is_some_and(|tables| tables.contains(&key.key));
                    let status = if keys.iter().any(|k| k.why == Why::Replace && whole(k)) {
                        Status::Replaced
                    } else if keys.iter().all(|k| k.new.is_none()) {
                        Status::Removed
                    } else if keys.iter().all(|k| k.why == Why::New)
                        && self.server_leaves(change, &name).len() == keys.len()
                    {
                        Status::New
                    } else {
                        Status::Changed
                    };
                    out.push((Thing::Server(name), status));
                }
            }
            _ => {}
        }
        out
    }

    /// The keys and values that a shared settings file should hold for one MCP server.
    fn server_leaves(&self, change: &Change, name: &str) -> Vec<(KeyPath, Value)> {
        let Some(keys) = self.plan.shared.get(change.path()) else {
            return Vec::new();
        };
        let Some(table) = keys
            .tables
            .iter()
            .find(|t| t.last().is_some_and(|l| l == name))
        else {
            return Vec::new();
        };
        let values = keys.values.iter().filter(|(key, _)| key.starts_with(table));
        values
            .map(|(key, value)| (key[table.len()..].to_vec(), value.clone()))
            .collect()
    }

    /// The commands that a new or changed hook, MCP server, plugin or setting can start.
    fn programs(&self) -> Vec<(&'static str, String)> {
        let mut out: Vec<(&'static str, String)> = Vec::new();
        for change in self.all {
            let kind = self.label(change.path()).map(|label| &label.kind);
            match change {
                Change::Write { path, mode, .. } if kind == Some(&Kind::HookScripts) => {
                    if mode & 0o100 != 0 {
                        out.push(("Hook", self.paths.show(path)));
                    }
                }
                Change::Write { path, .. } if kind == Some(&Kind::Plugin) => {
                    out.push(("Plugin", self.paths.show(path)));
                }
                Change::Write { new, .. } => {
                    let new = parse(Some(new));
                    for (thing, status) in self.things(change) {
                        match thing {
                            Thing::Hook(_, command) if !command.is_empty() => {
                                out.push(("Hook", self.short_hook(&command)));
                            }
                            Thing::Server(name) if status != Status::Removed => {
                                let server = servers(&new).get(&name).cloned().unwrap_or_default();
                                out.extend(command_line(&server).map(|c| ("MCP server", c)));
                            }
                            _ => {}
                        }
                    }
                }
                Change::Edit { keys, .. } => {
                    for (thing, status) in self.things(change) {
                        match thing {
                            Thing::Hook(_, command) if !command.is_empty() => {
                                out.push(("Hook", self.short_hook(&command)));
                            }
                            Thing::Server(name) if status != Status::Removed => {
                                let mut server = Map::new();
                                for (key, value) in self.server_leaves(change, &name) {
                                    server.insert(key.join("."), value);
                                }
                                let server = Value::Object(server);
                                out.extend(command_line(&server).map(|c| ("MCP server", c)));
                            }
                            _ => {}
                        }
                    }
                    if kind == Some(&Kind::Settings) {
                        let tables = self.tables(change);
                        for key in keys
                            .iter()
                            .filter(|k| server_name(&k.key, tables).is_none())
                        {
                            let commands = key.new.iter().flat_map(|v| commands_in(&key.key, v));
                            out.extend(commands.map(|c| ("Setting", c)));
                        }
                    }
                }
                _ => {}
            }
        }
        let mut seen = BTreeSet::new();
        for (_, command) in &mut out {
            *command = clean(&self.secrets.redact(command));
        }
        out.retain(|program| seen.insert(program.clone()));
        out.sort_by_key(|(kind, _)| *kind);
        out
    }

    /// Several agents often call the same script with a different argument. Plain arguments are left
    /// out, so that the script is listed once. Anything a shell would interpret stays visible.
    fn short_hook(&self, command: &str) -> String {
        let folder = self.paths.hooks();
        let plain = |c: char| c.is_ascii_alphanumeric() || " _./=-".contains(c);
        if command.starts_with(&*folder.to_string_lossy()) && command.chars().all(plain) {
            let script = command.split(' ').next().unwrap_or(command);
            return self.paths.show(Path::new(script));
        }
        command.to_string()
    }

    /// Every change in full, grouped by agent, without secrets.
    pub fn details(&self) -> String {
        let mut out = String::new();
        let mut current = None;
        let mut shown: HashMap<&[u8], &Path> = HashMap::new();
        for change in &self.changes {
            let section = self.section(change);
            if current.as_ref() != Some(&section) {
                let title = self.section_title(&section);
                let rule = "─".repeat(66usize.saturating_sub(title.chars().count()));
                out += &format!("\n{}\n", paint(TITLE, format!("── {title} {rule}")));
                current = Some(section);
            }
            out += &format!("\n{}\n", line(change, self.paths));
            match change {
                Change::MoveAside { path } => {
                    // The new content of the folder, which has no entries of its own.
                    for inner in self.all.iter().filter(|c| c.path().starts_with(path)) {
                        if let Change::Write { path: file, .. } = inner {
                            let name = file.strip_prefix(path).unwrap_or(file);
                            let name = clean(&name.to_string_lossy());
                            out += &format!("  {} {name}\n", paint(GREEN, "+"));
                            self.file_details(&mut out, inner, &mut shown);
                        }
                    }
                }
                Change::Write { .. } => self.file_details(&mut out, change, &mut shown),
                Change::Edit { keys, .. } => self.key_details(&mut out, change, keys),
                Change::Remove { .. } => {}
            }
        }
        out
    }

    fn section_title(&self, section: &[usize]) -> String {
        if section.len() > 1 && section.len() == self.agents.len() {
            return "All agents".into();
        }
        let names: Vec<&str> = section
            .iter()
            .filter_map(|i| self.agents.get(*i))
            .map(|a| a.name())
            .collect();
        if names.is_empty() {
            "Other files".into()
        } else {
            names.join(" and ")
        }
    }

    fn file_details<'b>(
        &self,
        out: &mut String,
        change: &'b Change,
        shown: &mut HashMap<&'b [u8], &'b Path>,
    ) {
        let Change::Write {
            path,
            old,
            new,
            private,
            ..
        } = change
        else {
            return;
        };
        if path.ends_with(".mcp.json") {
            let new = servers(&parse(Some(new)));
            for (thing, status) in self.things(change) {
                if let Thing::Server(name) = thing {
                    let server = new.get(&name).map(leaves).unwrap_or_default();
                    self.server_details(out, &name, status, server.into_iter().collect());
                }
            }
            return;
        }
        if old.is_none()
            && let Some(same) = shown.get(new.as_slice())
        {
            let text = format!("same text as {}", clean(&self.paths.show(same)));
            *out += &format!("    {}\n", paint(DIM, text));
            return;
        }
        shown.insert(new, path);
        // The old text can hold a secret that is no longer in `secrets.env`.
        let old = old.as_deref().filter(|_| !private).unwrap_or_default();
        let (Ok(old), Ok(new)) = (std::str::from_utf8(old), std::str::from_utf8(new)) else {
            *out += &format!("    {}\n", paint(DIM, "Not a text file"));
            return;
        };
        if old == new {
            *out += &format!("    {}\n", paint(DIM, "Only the permissions change"));
            return;
        }
        *out += &text_diff(old, new, self.secrets);
    }

    fn key_details(&self, out: &mut String, change: &Change, keys: &[KeyChange]) {
        for (thing, status) in self.things(change) {
            if let Thing::Server(name) = thing {
                self.server_details(out, &name, status, self.server_leaves(change, &name));
            }
        }
        let tables = self.tables(change);
        for key in keys
            .iter()
            .filter(|k| server_name(&k.key, tables).is_none())
        {
            *out += &format!("    {}\n", self.key_change(key, usize::MAX));
        }
        if keys.is_empty() {
            *out += &format!("    {}\n", paint(DIM, "Only the permissions change"));
        }
    }

    fn server_details(
        &self,
        out: &mut String,
        name: &str,
        status: Status,
        values: Vec<(KeyPath, Value)>,
    ) {
        let name = clean(name);
        *out += &match status {
            Status::New => format!("    {}\n", paint(GREEN, format!("+ MCP server {name}"))),
            Status::Removed => format!("    {}\n", paint(RED, format!("- MCP server {name}"))),
            _ => format!("    {}\n", paint(YELLOW, format!("~ MCP server {name}"))),
        };
        if status != Status::Removed {
            for (key, value) in values {
                *out += &format!(
                    "        {} = {}\n",
                    clean(&key.join(".")),
                    self.value(&value)
                );
            }
        }
    }

    fn value(&self, value: &Value) -> String {
        clean(&self.secrets.redact(&value.to_string()))
    }

    fn key_change(&self, change: &KeyChange, width: usize) -> String {
        let key = clean(&change.key.join("."));
        let short = |value: &Value| {
            let text = self.value(value);
            if text.chars().count() > width {
                text.chars().take(width).chain("...".chars()).collect()
            } else {
                text
            }
        };
        match (&change.old, &change.new) {
            (Some(_), None) => paint(RED, format!("- {key}")),
            (None, new) => {
                let new = new.as_ref().map(short).unwrap_or_default();
                paint(GREEN, format!("+ {key} = {new}"))
            }
            (Some(old), Some(new)) => {
                // The old value can be a secret that someone typed into the file.
                let hide = is_sensitive(&change.key);
                let old = if hide { "(hidden)".into() } else { short(old) };
                let (old, new) = (paint(RED, old), paint(GREEN, short(new)));
                format!("{key} {old} {} {new}", paint(DIM, "to"))
            }
        }
    }
}

fn server_note(name: &str, status: Status) -> String {
    let what = match status {
        Status::New => "added",
        Status::Changed => "changed",
        Status::Replaced => "replaced",
        Status::Removed => "removed",
    };
    format!("MCP server {} {}", clean(name), paint(DIM, what))
}

/// Shows the changed lines of a text with some lines around them, without secrets.
pub fn text_diff(old: &str, new: &str, secrets: &Secrets) -> String {
    let mut out = String::new();
    let diff = similar::TextDiff::from_lines(old, new);
    for (index, hunk) in diff
        .unified_diff()
        .context_radius(2)
        .iter_hunks()
        .enumerate()
    {
        if index > 0 {
            out += &format!("    {}\n", paint(DIM, "..."));
        }
        for change in hunk.iter_changes() {
            let text = clean(&secrets.redact(change.value().trim_end_matches(['\n', '\r'])));
            out += &match change.tag() {
                similar::ChangeTag::Insert => {
                    format!("    {}\n", paint(GREEN, format!("+ {text}")))
                }
                similar::ChangeTag::Delete => format!("    {}\n", paint(RED, format!("- {text}"))),
                similar::ChangeTag::Equal => format!("      {text}\n"),
            };
        }
    }
    out
}

pub fn line_counts(old: &[u8], new: &[u8]) -> String {
    let (Ok(old), Ok(new)) = (std::str::from_utf8(old), std::str::from_utf8(new)) else {
        return paint(DIM, "not a text file");
    };
    if old == new {
        return paint(DIM, "permissions");
    }
    let diff = similar::TextDiff::from_lines(old, new);
    let number = |tag| diff.iter_all_changes().filter(|c| c.tag() == tag).count();
    let added = number(similar::ChangeTag::Insert);
    let removed = number(similar::ChangeTag::Delete);
    format!(
        "{} {} {}",
        paint(GREEN, format!("+{added}")),
        paint(RED, format!("-{removed}")),
        paint(DIM, "lines")
    )
}

/// Describes new things in as few lines as possible, such as "instructions, 1 hook".
fn describe(things: &[&Thing]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut short = Vec::new();
    let number = |of: fn(&Thing) -> bool| things.iter().filter(|t| of(t)).count() as i64;
    if things.contains(&&Thing::Instructions) {
        short.push("instructions".to_string());
    }
    for (amount, noun) in [
        (number(|t| matches!(t, Thing::Hook(..))), "hook"),
        (number(|t| matches!(t, Thing::Plugin(_))), "plugin"),
        (number(|t| matches!(t, Thing::Setting(_))), "setting"),
    ] {
        if amount > 0 {
            short.push(count(amount, noun));
        }
    }
    if !short.is_empty() {
        lines.push(short.join(", "));
    }
    let names = |pick: fn(&Thing) -> Option<&String>| -> Vec<String> {
        things
            .iter()
            .filter_map(|t| pick(t))
            .map(|n| clean(n))
            .collect()
    };
    for (names, noun) in [
        (
            names(|t| {
                if let Thing::Skill(n) = t {
                    Some(n)
                } else {
                    None
                }
            }),
            "skill",
        ),
        (
            names(|t| {
                if let Thing::Server(n) = t {
                    Some(n)
                } else {
                    None
                }
            }),
            "MCP server",
        ),
    ] {
        if names.is_empty() {
            continue;
        }
        let mut list = names[..names.len().min(6)].join(", ");
        if names.len() > 6 {
            list += &format!(" and {} more", names.len() - 6);
        }
        lines.push(format!(
            "{} {}",
            count(names.len() as i64, noun),
            paint(DIM, list)
        ));
    }
    lines
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn parse(bytes: Option<&[u8]>) -> Value {
    bytes
        .and_then(|b| serde_json::from_slice(b).ok())
        .unwrap_or(Value::Null)
}

fn servers(file: &Value) -> BTreeMap<String, Value> {
    let servers = file.get("mcpServers").and_then(Value::as_object);
    servers
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The MCP server that a settings key belongs to. A server that was removed is no longer in
/// `tables`, but its key still starts with the name of the MCP section.
fn server_name(key: &[String], tables: Option<&BTreeSet<KeyPath>>) -> Option<String> {
    if !key.first()?.starts_with("mcp") {
        return None;
    }
    let table = tables
        .into_iter()
        .flatten()
        .find(|table| key.starts_with(table));
    match table {
        Some(table) => table.last().cloned(),
        None => match key {
            [first, _, name, ..] if first == "mcp" => Some(name.clone()),
            [first, name, ..] if first != "mcp" => Some(name.clone()),
            _ => None,
        },
    }
}

/// The command line of a local MCP server, in the format of any harness.
fn command_line(server: &Value) -> Option<String> {
    let mut words = Vec::new();
    for value in [
        server.get("command")?,
        server.get("args").unwrap_or(&Value::Null),
    ] {
        match value {
            Value::String(word) => words.push(word.as_str()),
            Value::Array(items) => words.extend(items.iter().filter_map(Value::as_str)),
            _ => {}
        }
    }
    Some(words.join(" "))
}

fn hooks(file: &Value) -> Vec<(String, String)> {
    hooks_at(&[], file)
}

/// Finds hook handlers as pairs of an event and a command. The event is the first key that holds a
/// list. The command is empty for a handler that calls a tool instead.
fn hooks_at(key: &[String], value: &Value) -> Vec<(String, String)> {
    fn walk(
        value: &Value,
        event: Option<&str>,
        key: Option<&str>,
        out: &mut Vec<(String, String)>,
    ) {
        match value {
            Value::Array(items) => {
                for item in items {
                    walk(item, event.or(key), None, out);
                }
            }
            Value::Object(map) => {
                let command = map.get("command").and_then(Value::as_str);
                if command.is_some() || map.get("type").is_some_and(Value::is_string) {
                    let event = event.unwrap_or("hook").to_string();
                    out.push((event, command.unwrap_or_default().to_string()));
                    return;
                }
                for (key, value) in map {
                    walk(value, event, Some(key), out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, None, key.last().map(String::as_str), &mut out);
    out
}

/// Finds commands in a settings value, such as a hook, a status line or a notification program.
fn commands_in(key: &[String], value: &Value) -> Vec<String> {
    let name = key.last().map(String::as_str).unwrap_or_default();
    if matches!(name, "command" | "notify") && !value.is_object() {
        let server = Value::Object(
            [("command".to_string(), value.clone())]
                .into_iter()
                .collect(),
        );
        return command_line(&server)
            .into_iter()
            .filter(|c| !c.is_empty())
            .collect();
    }
    let commands = hooks_at(key, value).into_iter().map(|(_, command)| command);
    commands.filter(|command| !command.is_empty()).collect()
}

fn is_sensitive(key: &[String]) -> bool {
    key.iter().any(|part| {
        let part = part.to_ascii_lowercase();
        [
            "mcp", "env", "header", "token", "key", "secret", "password", "auth",
        ]
        .iter()
        .any(|word| part.contains(word))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_cannot_disguise_the_preview() {
        assert_eq!(
            clean("a\u{1b}[2Kb\rc\td\u{202e}e"),
            "a\u{fffd}[2Kb\u{fffd}c\td\u{fffd}e"
        );
    }

    #[test]
    fn finds_hooks_in_every_format() {
        let claude = json!({"hooks": {"Stop": [{"matcher": "x", "hooks": [
            {"type": "command", "command": "a"}, {"type": "mcp_tool", "tool": "t"}]}]}});
        let pair = |event: &str, command: &str| (event.to_string(), command.to_string());
        assert_eq!(hooks(&claude), [pair("Stop", "a"), pair("Stop", "")]);
        let antigravity = json!({"name": {"PreToolUse": [{"hooks": [{"command": "b"}]}]}});
        assert_eq!(hooks(&antigravity), [pair("PreToolUse", "b")]);
        let key = ["name".to_string(), "Stop".to_string()];
        assert_eq!(
            hooks_at(&key, &json!([{"command": "c"}])),
            [pair("Stop", "c")]
        );
    }

    #[test]
    fn finds_commands_in_settings() {
        let key = |k: &str| k.split('.').map(String::from).collect::<Vec<_>>();
        assert_eq!(
            commands_in(&key("statusLine.command"), &json!("line.sh")),
            ["line.sh"]
        );
        assert_eq!(
            commands_in(&key("notify"), &json!(["say", "done"])),
            ["say done"]
        );
        let hook = json!([{"hooks": [{"type": "command", "command": "x"}]}]);
        assert_eq!(commands_in(&key("hooks.Stop"), &hook), ["x"]);
        assert!(commands_in(&key("model"), &json!("opus")).is_empty());
    }
}
