//! Implements `agentcfg upload`, which sends changes on this machine to the config repo.
//!
//! It works backwards from a sync. `find` collects the changes on this machine as edits of files in
//! the repo, and `server` translates MCP servers and keeps secrets out. This file asks what to send,
//! makes the edits in the checkout of the last synced commit, and lets git combine them with anything
//! that was pushed since.

mod find;
pub mod secret;
mod server;

use crate::apply::{self, State};
use crate::config::{Config, Harness, Paths};
use crate::doc::{self, Doc, Format, KeyPath};
use crate::git::{Repo, hide_password};
use crate::harness::Plan;
use crate::preview::{BOLD, DIM, GREEN, RED, YELLOW, clean, line_counts, paint, text_diff};
use crate::secrets::Secrets;
use crate::source::{File, Source};
use crate::{count, print_changes, print_warnings};
use anstream::{eprintln, print, println};
use anyhow::{Context, Result, bail};
use find::Finder;
use secret::secret_in_file;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

/// One change that a person can choose.
#[derive(Default)]
struct Item {
    /// What it is, such as "Skill". Empty for an edited file, which is listed by its path.
    kind: &'static str,
    name: String,
    note: String,
    agents: Vec<Harness>,
    edits: Vec<Edit>,
    /// Values that stay on this machine and are replaced by `${NAME}` in the repo.
    secrets: Vec<(String, String)>,
    /// What the person should know before confirming.
    warnings: Vec<String>,
    accept: Vec<Accept>,
    hint: Option<String>,
    /// Why this can't be uploaded.
    problem: Option<String>,
}

/// A file or folder that matches the repo after the upload, with the content that was read. The
/// person may edit it again while the upload waits for an answer.
type Accept = (PathBuf, Vec<(PathBuf, Vec<u8>)>);

#[derive(PartialEq)]
struct Edit {
    /// The folder in the repo. None for a new item, because the person chooses it.
    layer: Option<String>,
    rel: String,
    action: Action,
}

#[derive(PartialEq)]
enum Action {
    Write {
        file: File,
        /// The text that the edit started from, so that two edits can be combined.
        base: Option<Vec<u8>>,
    },
    Set(KeyPath, Value),
    Remove(KeyPath),
}

pub fn run(paths: &Paths) -> Result<bool> {
    let config = Config::load(paths)?;
    let _lock = crate::lock(paths)?;
    let mut state = State::load(paths)?;
    let Some(good) = state.commit.clone() else {
        bail!("Nothing synced yet. Run `agentcfg sync`.");
    };
    let mut secrets = Secrets::load(&paths.secrets())?;
    let repo = Repo::open(&config, paths)?;
    repo.checkout(&good)?;
    let (items, problems) = Finder::new(paths, &config, &secrets)?.find(&state)?;
    for problem in &problems {
        eprintln!("{} {}", paint(RED, "Error:"), clean(problem));
    }
    let (items, blocked): (Vec<Item>, Vec<Item>) =
        items.into_iter().partition(|item| item.problem.is_none());
    if items.is_empty() && blocked.is_empty() {
        if problems.is_empty() {
            println!("Nothing to upload. This machine matches the config repo.");
        }
        return Ok(problems.is_empty());
    }

    println!("{}", paint(BOLD, "Changes on this machine"));
    let profile = config.profile.as_deref().unwrap_or("none");
    println!(
        "{}",
        paint(DIM, format!("Commit {}  ·  Profile {profile}", &good[..8]))
    );
    print!("{}", list(&items, &blocked));
    if items.is_empty() {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        bail!("Couldn't ask what to upload. Run `agentcfg upload` in a terminal.");
    }
    let Some(picked) = choose(&items, &secrets)? else {
        println!("Canceled.");
        return Ok(false);
    };
    let is_new = |item: &&Item| item.edits.iter().any(|edit| edit.layer.is_none());
    let layer = match &config.profile {
        Some(profile) if picked.iter().any(is_new) => match choose_layer(profile)? {
            Some(layer) => layer,
            None => {
                println!("Canceled.");
                return Ok(false);
            }
        },
        _ => "common".to_string(),
    };

    let mut new_secrets: Vec<(String, String)> = Vec::new();
    for (name, value) in picked.iter().flat_map(|item| &item.secrets) {
        match new_secrets.iter().find(|(known, _)| known == name) {
            Some((_, known)) if known != value => {
                bail!(
                    "Couldn't upload two values for {name}. Upload one of the MCP servers at a time."
                );
            }
            Some(_) => {}
            None => {
                secrets.insert(name.clone(), value.clone());
                new_secrets.push((name.clone(), value.clone()));
            }
        }
    }
    let sent = send(
        paths,
        &config,
        &secrets,
        &repo,
        &good,
        &picked,
        &layer,
        &new_secrets,
    );
    let commit = match sent {
        Ok(Some(commit)) => commit,
        other => {
            // The checkout has to match the last synced commit again.
            repo.checkout(&good)?;
            other?;
            println!("Canceled.");
            return Ok(false);
        }
    };
    println!(
        "\nUploaded {} in commit {}",
        count(picked.len() as i64, "change"),
        &commit[..8]
    );

    // This machine already has the uploaded items, so this mostly updates its other agents.
    for (folder, files) in picked.iter().flat_map(|item| &item.accept) {
        state.accept(folder, files);
    }
    let plan = Plan::build(paths, &config, &secrets)?;
    let mut outcome = apply::compare(&plan, &state);
    print_changes(paths, &outcome);
    print_warnings(&plan.warnings);
    let ok = crate::finish(paths, &repo, &commit, &plan, &mut outcome, &mut state, None)?;
    if !new_secrets.is_empty() {
        let file = paths.show(&paths.secrets());
        println!(
            "On your other machines, set these in {file}: {}",
            names(&new_secrets)
        );
    }
    for hint in picked.iter().filter_map(|item| item.hint.as_ref()) {
        println!("{hint}");
    }
    Ok(ok)
}

/// Makes the edits in the checkout, asks for confirmation, and pushes. Returns None if the answer
/// is no.
#[allow(clippy::too_many_arguments)]
fn send(
    paths: &Paths,
    config: &Config,
    secrets: &Secrets,
    repo: &Repo,
    good: &str,
    items: &[&Item],
    layer: &str,
    new_secrets: &[(String, String)],
) -> Result<Option<String>> {
    write_edits(paths, repo, items, layer)?;
    let usable = |what: &str| {
        Plan::build(paths, config, secrets).with_context(|| format!("Couldn't use {what}"))
    };
    usable("the changed config repo")?;

    let mut shown = Vec::new();
    for file in repo.changed_files()? {
        let old = repo.committed(&file)?;
        let new = std::fs::read(paths.repo().join(&file)).unwrap_or_default();
        if let Some(place) = secret_in_file(&file, old.as_deref(), &new, secrets) {
            bail!(
                "Couldn't upload, because {place} looks like it has a password or token. Remove it and try again."
            );
        }
        shown.push((file, old, new));
    }
    if shown.is_empty() {
        bail!("The config repo already has these changes. Run `agentcfg sync`.");
    }
    println!("\n{}", paint(BOLD, "This changes in the config repo"));
    let width = shown
        .iter()
        .map(|(file, ..)| file.chars().count())
        .max()
        .unwrap_or(0);
    for (file, old, new) in &shown {
        let sign = if old.is_none() {
            paint(GREEN, "+")
        } else {
            paint(YELLOW, "~")
        };
        let lines = line_counts(old.as_deref().unwrap_or_default(), new);
        println!("  {sign} {:<width$}  {lines}", clean(file));
    }
    if !new_secrets.is_empty() {
        let file = paths.show(&paths.secrets());
        println!(
            "\nThese values stay on this machine, in {file}: {}",
            names(new_secrets)
        );
    }
    let warnings: BTreeSet<&String> = items.iter().flat_map(|item| &item.warnings).collect();
    for warning in warnings {
        println!("\n{} {}", paint(YELLOW, "Warning:"), clean(warning));
    }
    let branch = repo.branch()?;
    let question = format!(
        "Send this to {}, branch {branch}?",
        hide_password(&config.remote)
    );
    loop {
        let answer = ask(&format!(
            "\n{question} {}  {}  {} ",
            key("y", "es"),
            key("n", "o"),
            key("d", "etails")
        ))?;
        match answer.as_deref() {
            Some("y" | "yes") => break,
            Some("d" | "details") => {
                for (file, old, new) in &shown {
                    println!("\n{}", paint(BOLD, clean(file)));
                    print!("{}", file_diff(old.as_deref(), new, secrets));
                }
            }
            Some("" | "n" | "no") | None => return Ok(None),
            Some(_) => println!("Type y, n, or d."),
        }
    }

    let commit = repo.commit(&message(items))?;
    let secrets_file = paths.secrets();
    let secrets_file = secrets_file.canonicalize().unwrap_or(secrets_file);
    let before = std::fs::read(&secrets_file).unwrap_or_default();
    // Others may push at the same time, so this tries again with their newest commit.
    for attempt in 0..3 {
        let newest = repo.fetch()?;
        let combined = if newest == good {
            repo.checkout(&commit)?;
            commit.clone()
        } else {
            // A new server in that commit may use one of the new names for another secret.
            repo.checkout(&newest)?;
            let names = Source::open(paths, config)?.referenced_names()?;
            let clash = new_secrets.iter().find(|(name, _)| names.contains(name));
            if let Some((name, _)) = clash {
                if attempt > 0 && !new_secrets.is_empty() {
                    apply::write_atomic(&secrets_file, &before, 0o600)?;
                }
                bail!(
                    "Couldn't upload, because the config repo now uses {name} for something else. Run `agentcfg sync` and try again."
                );
            }
            let combined = repo.move_onto(&commit, &newest)?;
            usable("the config repo together with its newer changes")?;
            combined
        };
        repo.check_signature(&combined)?;
        // The secrets are saved before the push. If something stops the upload in between, a name
        // without a server is harmless, but a server without its secret would stop working here.
        if attempt == 0 && !new_secrets.is_empty() {
            Secrets::append(&secrets_file, new_secrets).context("Couldn't save the secrets")?;
        }
        if repo.push(&combined, &branch)? {
            return Ok(Some(combined));
        }
    }
    bail!("Couldn't push, because the config repo keeps changing. Try again.");
}

fn names(secrets: &[(String, String)]) -> String {
    let names: Vec<&str> = secrets.iter().map(|(name, _)| name.as_str()).collect();
    names.join(", ")
}

fn message(items: &[&Item]) -> String {
    let title = |item: &Item| match item.kind {
        "" => item.name.clone(),
        kind => format!("{kind} {}", item.name),
    };
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let host = if host.trim().is_empty() {
        "a machine"
    } else {
        host.trim()
    };
    let list: Vec<String> = items
        .iter()
        .map(|item| format!("- {}", clean(&title(item))))
        .collect();
    let changes = count(items.len() as i64, "change");
    format!("Upload {changes} from {host}\n\n{}\n", list.join("\n"))
}

fn file_diff(old: Option<&[u8]>, new: &[u8], secrets: &Secrets) -> String {
    match (
        std::str::from_utf8(old.unwrap_or_default()),
        std::str::from_utf8(new),
    ) {
        (Ok(old), Ok(new)) => text_diff(old, new, secrets),
        _ => format!("    {}\n", paint(DIM, "Not a text file")),
    }
}

fn key(key: &str, rest: &str) -> String {
    format!("[{}]{rest}", paint(BOLD, key))
}

/// Asks a question and returns the answer in lower case, or None at the end of the input.
fn ask(question: &str) -> Result<Option<String>> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer)? == 0 {
        println!();
        return Ok(None);
    }
    Ok(Some(answer.trim().to_lowercase()))
}

fn list(items: &[Item], blocked: &[Item]) -> String {
    let mut out = String::new();
    let name = |item: &Item| item.name.chars().count();
    let row = |number: usize, item: &Item, wide: usize| {
        let mut line = format!("  {number:>2}  ");
        if !item.kind.is_empty() {
            line += &format!("{:<10}  ", item.kind);
        }
        line += &format!("{:<wide$}  {}", clean(&item.name), item.note);
        if !item.kind.is_empty() {
            line += &format!("  {}", paint(DIM, agent_names(&item.agents)));
        }
        line.trim_end().to_string() + "\n"
    };
    for (title, new) in [("Edited", false), ("Only on this machine", true)] {
        let rows = items.iter().enumerate();
        let rows: Vec<_> = rows
            .filter(|(_, item)| item.kind.is_empty() != new)
            .collect();
        let Some(wide) = rows.iter().map(|(_, item)| name(item)).max() else {
            continue;
        };
        out += &format!("\n{}\n", paint(if new { GREEN } else { YELLOW }, title));
        for (index, item) in rows {
            out += &row(index + 1, item, wide.min(44));
        }
    }
    if !blocked.is_empty() {
        out += &format!("\n{}\n", paint(RED, "Can't be uploaded"));
        for item in blocked {
            let title = format!("{} {}", item.kind, clean(&item.name));
            let problem = clean(item.problem.as_deref().unwrap_or_default());
            out += &format!("      {}  {}\n", title.trim(), paint(DIM, problem));
        }
    }
    out
}

fn agent_names(agents: &[Harness]) -> String {
    let names: Vec<&str> = agents.iter().map(|agent| agent.name()).collect();
    names.join(", ")
}

fn choose<'a>(items: &'a [Item], secrets: &Secrets) -> Result<Option<Vec<&'a Item>>> {
    let range = if items.len() == 1 {
        "1".to_string()
    } else {
        format!("1-{}", items.len())
    };
    let (all, none, details) = (key("a", "ll"), key("n", "one"), key("d", "etails"));
    loop {
        let answer = ask(&format!(
            "\nUpload which? [{}]  {all}  {none}  {details} ",
            paint(BOLD, &range)
        ))?;
        match answer.as_deref() {
            None | Some("" | "n" | "none") => return Ok(None),
            Some("a" | "all") => return Ok(Some(items.iter().collect())),
            Some("d" | "details") => {
                for (index, item) in items.iter().enumerate() {
                    let title = format!("{}  {} {}", index + 1, item.kind, clean(&item.name));
                    println!("\n{}", paint(BOLD, title.replace("   ", "  ")));
                    print!("{}", item_details(item, secrets));
                }
            }
            Some(answer) => match parse_numbers(answer, items.len()) {
                Some(numbers) => {
                    return Ok(Some(
                        numbers.iter().map(|number| &items[number - 1]).collect(),
                    ));
                }
                None => println!("Type numbers such as 1 3, or a, n, or d."),
            },
        }
    }
}

/// Reads an answer such as "1 3", "1,3" or "2-4".
fn parse_numbers(answer: &str, max: usize) -> Option<BTreeSet<usize>> {
    let mut out = BTreeSet::new();
    for part in answer.split([' ', ',']).filter(|part| !part.is_empty()) {
        let (from, to) = part.split_once('-').unwrap_or((part, part));
        let (from, to): (usize, usize) = (from.parse().ok()?, to.parse().ok()?);
        if from == 0 || from > to || to > max {
            return None;
        }
        out.extend(from..=to);
    }
    (!out.is_empty()).then_some(out)
}

fn choose_layer(profile: &str) -> Result<Option<String>> {
    let first: String = profile.to_lowercase().chars().take(1).collect();
    // A profile such as "cloud" would share its letter with "common".
    let (letter, option) = if first == "c" {
        ("p".to_string(), format!("{} {profile}", key("p", "rofile")))
    } else {
        let rest: String = profile.chars().skip(1).collect();
        (first.clone(), key(&first, &rest))
    };
    loop {
        let question = format!("\nUpload new items to {} or {option}? ", key("c", "ommon"));
        match ask(&question)?.as_deref() {
            None | Some("") => return Ok(None),
            Some("c" | "common") => return Ok(Some("common".into())),
            Some(answer) if answer == letter || answer == profile.to_lowercase() => {
                return Ok(Some(profile.to_string()));
            }
            Some(_) => println!("Type c or {letter}."),
        }
    }
}

fn item_details(item: &Item, secrets: &Secrets) -> String {
    let mut out = String::new();
    let mut all = secrets.clone();
    for (name, value) in &item.secrets {
        all.insert(name.clone(), value.clone());
    }
    for edit in &item.edits {
        let file = match &edit.layer {
            Some(layer) => format!("{layer}/{}", edit.rel),
            None => edit.rel.clone(),
        };
        out += &format!("  {}\n", paint(DIM, clean(&file)));
        out += &match &edit.action {
            Action::Write { file, base } => file_diff(base.as_deref(), &file.bytes, &all),
            Action::Set(key, value) => {
                let value = all.redact(&value.to_string());
                let text = format!("+ {} = {}", key.join("."), value);
                format!("    {}\n", paint(GREEN, clean(&text)))
            }
            Action::Remove(key) => {
                format!(
                    "    {}\n",
                    paint(RED, clean(&format!("- {}", key.join("."))))
                )
            }
        };
    }
    out
}

/// Makes the edits of the chosen items in the checkout of the config repo.
fn write_edits(paths: &Paths, repo: &Repo, items: &[&Item], layer: &str) -> Result<()> {
    let mut written: BTreeMap<String, (Vec<u8>, &str)> = BTreeMap::new();
    let mut set: BTreeMap<(String, KeyPath), (Option<&Value>, &str)> = BTreeMap::new();
    for item in items {
        for edit in &item.edits {
            let rel = format!("{}/{}", edit.layer.as_deref().unwrap_or(layer), edit.rel);
            let target = paths.repo().join(&rel);
            // A link inside the repo stays a link. `Source` checks that it doesn't lead out of it.
            let target = target.canonicalize().unwrap_or(target);
            let conflict = |other: &str| {
                format!(
                    "Couldn't combine {} with {}. Upload one of them at a time.",
                    item.name, other
                )
            };
            match &edit.action {
                Action::Write { file, base } => {
                    let mut bytes = file.bytes.clone();
                    if let Some((earlier, other)) = written.get(&rel)
                        && *earlier != bytes
                    {
                        let base = base.as_deref().unwrap_or_default();
                        bytes = repo
                            .merge(base, earlier, &bytes)?
                            .with_context(|| conflict(other))?;
                    }
                    apply::write_atomic(&target, &bytes, file.mode)?;
                    written.insert(rel, (bytes, &item.name));
                }
                Action::Set(key, _) | Action::Remove(key) => {
                    let value = match &edit.action {
                        Action::Set(_, value) => Some(value),
                        _ => None,
                    };
                    let earlier = set.insert((rel.clone(), key.clone()), (value, &item.name));
                    if let Some((earlier, other)) = earlier
                        && earlier != value
                    {
                        bail!(conflict(other));
                    }
                    set_key(&target, key, value).with_context(|| format!("Couldn't edit {rel}"))?;
                }
            }
        }
    }
    Ok(())
}

fn set_key(file: &Path, key: &KeyPath, value: Option<&Value>) -> Result<()> {
    let format = match file.extension().and_then(|e| e.to_str()) {
        Some("toml") => Format::Toml,
        _ => Format::Json,
    };
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut doc = Doc::parse(format, &text)?;
    match value {
        Some(value) => doc.set(key, value)?,
        None => doc.remove(key),
    }
    let mut new = doc.to_string();
    if format == Format::Json && text.trim().is_empty() {
        new = serde_json::to_string_pretty(&doc::parse_jsonc(&new)?)? + "\n";
    }
    apply::write_atomic(file, new.as_bytes(), 0o644)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_ranges() {
        let numbers = |text| parse_numbers(text, 5).map(|n| n.into_iter().collect::<Vec<_>>());
        assert_eq!(numbers("1 3"), Some(vec![1, 3]));
        assert_eq!(numbers("4,2-3, 2"), Some(vec![2, 3, 4]));
        for bad in ["0", "6", "3-1", "x", "1-", "-", ",", "1-9"] {
            assert_eq!(numbers(bad), None, "{bad}");
        }
    }
}
