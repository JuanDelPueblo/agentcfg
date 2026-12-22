//! Compares a plan with the disk and writes the difference.

use crate::config::Paths;
use crate::doc::{Doc, Format, KeyPath};
use crate::harness::{Keys, Plan};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, Metadata};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Records what agentcfg wrote last time. It holds hashes and never values.
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub commit: Option<String>,
    /// The Unix time of the last run that finished without an error.
    pub last_sync: Option<i64>,
    pub last_error: Option<String>,
    pub warnings: Vec<String>,
    /// The local edits that were replaced. The newest one is last.
    pub overwritten: Vec<Overwritten>,
    files: BTreeMap<PathBuf, String>,
    folders: BTreeSet<PathBuf>,
    shared: BTreeMap<PathBuf, SharedState>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Overwritten {
    pub time: i64,
    pub what: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SharedState {
    format: Format,
    values: Vec<(KeyPath, String)>,
    tables: BTreeSet<KeyPath>,
}

impl State {
    pub fn load(paths: &Paths) -> Result<State> {
        let file = paths.state();
        match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("Couldn't read {}", paths.show(&file))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(e).with_context(|| paths.show(&file)),
        }
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        write_atomic(&paths.state(), &serde_json::to_vec_pretty(self)?, 0o600)
    }

    pub fn manages(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    /// Records the uploaded content of a file or folder as synced. A
    /// small difference in layout then counts as an update and not as a local edit.
    pub fn accept(&mut self, path: &Path, files: &[(PathBuf, Vec<u8>)]) {
        if path.is_dir() {
            self.folders.insert(path.to_path_buf());
        }
        for (file, bytes) in files {
            self.files.insert(file.clone(), sha(bytes));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Why {
    New,
    /// The repo changed.
    Update,
    /// Something else changed what agentcfg wrote.
    LocalEdit,
    /// It existed before agentcfg managed it.
    Replace,
    Remove,
}

#[derive(Debug)]
pub struct KeyChange {
    pub key: KeyPath,
    pub why: Why,
    pub old: Option<Value>,
    pub new: Option<Value>,
}

#[derive(Debug)]
pub enum Change {
    /// Moves a folder or link that is in the way to the backups.
    MoveAside {
        path: PathBuf,
    },
    Remove {
        path: PathBuf,
        edited: bool,
    },
    Write {
        path: PathBuf,
        why: Why,
        old: Option<Vec<u8>>,
        new: Vec<u8>,
        mode: u32,
        private: bool,
    },
    Edit {
        /// Where the file is listed, which can be a link to `target`.
        path: PathBuf,
        target: PathBuf,
        keys: Vec<KeyChange>,
        old: Option<Vec<u8>>,
        new: Vec<u8>,
        mode: u32,
        backup: bool,
    },
}

impl Change {
    pub fn path(&self) -> &Path {
        match self {
            Change::MoveAside { path }
            | Change::Remove { path, .. }
            | Change::Write { path, .. }
            | Change::Edit { path, .. } => path,
        }
    }

    /// Lists the local edits that this change replaces.
    pub fn overwrites(&self, paths: &Paths) -> Vec<String> {
        match self {
            Change::Write {
                path,
                why: Why::LocalEdit,
                ..
            }
            | Change::Remove { path, edited: true } => vec![paths.show(path)],
            Change::Edit { path, keys, .. } => keys
                .iter()
                .filter(|k| k.why == Why::LocalEdit)
                .map(|k| format!("{}: {}", paths.show(path), k.key.join(".")))
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// Something that was edited on this machine and that the repo has not changed since. A sync leaves
/// it alone, so that it can be uploaded.
#[derive(Debug)]
pub struct Kept {
    pub path: PathBuf,
    pub edit: KeptEdit,
}

#[derive(Debug)]
pub enum KeptEdit {
    File {
        synced: Vec<u8>,
        current: Vec<u8>,
        /// Whether the file can hold secrets.
        private: bool,
    },
    /// The keys of a shared file. `old` is the synced value and `new` is the value on this machine.
    Keys(Vec<KeyChange>),
}

impl Kept {
    pub fn names(&self, paths: &Paths) -> Vec<String> {
        let path = paths.show(&self.path);
        match &self.edit {
            KeptEdit::File { .. } => vec![path],
            KeptEdit::Keys(keys) => {
                let name = |k: &KeyChange| format!("{path}: {}", k.key.join("."));
                keys.iter().map(name).collect()
            }
        }
    }
}

pub struct Outcome {
    pub changes: Vec<Change>,
    pub kept: Vec<Kept>,
    /// The files that could not be handled. The other files still sync.
    pub problems: Vec<(PathBuf, String)>,
}

/// Works out what would change. This reads the disk and writes nothing.
pub fn compare(plan: &Plan, state: &State) -> Outcome {
    let mut out = Outcome {
        changes: Vec::new(),
        kept: Vec::new(),
        problems: Vec::new(),
    };
    // Whether the repo still wants what agentcfg wrote last time.
    let same_in_repo = |path: &PathBuf, bytes: &[u8]| {
        state
            .files
            .get(path)
            .is_some_and(|hash| *hash == sha(bytes))
    };
    let mut moved = Vec::new();
    for root in &plan.folders {
        let in_the_way = match fs::symlink_metadata(root) {
            Err(_) => false,
            // Someone may have linked a synced skill to a folder where they work on it.
            Ok(meta) if !meta.is_dir() => {
                let mut files = plan.files.iter().filter(|(path, _)| path.starts_with(root));
                !(root.is_dir()
                    && state.folders.contains(root)
                    && files.all(|(path, file)| same_in_repo(path, &file.bytes)))
            }
            Ok(_) => !state.folders.contains(root) && !same_folder(root, plan),
        };
        if in_the_way {
            moved.push(root.clone());
            out.changes.push(Change::MoveAside { path: root.clone() });
        }
    }

    // Two managed paths can be the same file when, say, one skills folder links to another.
    let wanted: BTreeSet<PathBuf> = plan
        .files
        .keys()
        .filter_map(|p| p.canonicalize().ok())
        .collect();
    for (path, hash) in &state.files {
        if plan.files.contains_key(path) || moved.iter().any(|root| path.starts_with(root)) {
            continue;
        }
        if path.canonicalize().is_ok_and(|real| wanted.contains(&real)) {
            continue;
        }
        match read(path) {
            Ok(None) => {}
            Ok(Some((bytes, meta))) => out.changes.push(Change::Remove {
                path: path.clone(),
                edited: meta.is_symlink() || &sha(&bytes) != hash,
            }),
            Err(e) => out.problems.push((path.clone(), e.to_string())),
        }
    }

    for (path, file) in &plan.files {
        let current = if moved.iter().any(|root| path.starts_with(root)) {
            None
        } else {
            match read(path) {
                Ok(current) => current,
                Err(e) => {
                    out.problems.push((path.clone(), e.to_string()));
                    continue;
                }
            }
        };
        let why = match (&current, state.files.get(path)) {
            (None, _) => Why::New,
            (Some((bytes, meta)), _) if *bytes == file.bytes && !meta.is_symlink() => {
                if meta.permissions().mode() & 0o777 == file.mode {
                    continue;
                }
                Why::Update
            }
            (Some((bytes, meta)), Some(hash)) => {
                if &sha(bytes) == hash && !meta.is_symlink() {
                    Why::Update
                } else if same_in_repo(path, &file.bytes) {
                    if *bytes != file.bytes {
                        out.kept.push(Kept {
                            path: path.clone(),
                            edit: KeptEdit::File {
                                synced: file.bytes.clone(),
                                current: bytes.clone(),
                                private: file.mode == 0o600,
                            },
                        });
                    }
                    continue;
                } else {
                    Why::LocalEdit
                }
            }
            (Some(_), None) => Why::Replace,
        };
        out.changes.push(Change::Write {
            path: path.clone(),
            why,
            old: current.map(|(bytes, _)| bytes),
            new: file.bytes.clone(),
            mode: file.mode,
            private: file.mode == 0o600,
        });
    }

    let shared: BTreeSet<&PathBuf> = plan.shared.keys().chain(state.shared.keys()).collect();
    for path in shared {
        match compare_shared(path, plan.shared.get(path), state.shared.get(path)) {
            Ok((change, kept)) => {
                out.changes.extend(change);
                if !kept.is_empty() {
                    let (path, edit) = (path.clone(), KeptEdit::Keys(kept));
                    out.kept.push(Kept { path, edit });
                }
            }
            Err(e) => out.problems.push((path.clone(), format!("{e:#}"))),
        }
    }
    out
}

fn compare_shared(
    path: &Path,
    want: Option<&Keys>,
    had: Option<&SharedState>,
) -> Result<(Option<Change>, Vec<KeyChange>)> {
    let Some(format) = want.map(|w| w.format).or(had.map(|h| h.format)) else {
        return Ok((None, Vec::new()));
    };
    // Writes go through a link, so a file kept in a dotfiles repo stays linked.
    let target = match fs::symlink_metadata(path) {
        Ok(_) => path.canonicalize().context("Couldn't follow the link")?,
        Err(e) if e.kind() == ErrorKind::NotFound => path.to_path_buf(),
        Err(e) => return Err(e.into()),
    };
    let current = read(&target)?;
    if current.is_none() && want.is_none() {
        return Ok((None, Vec::new()));
    }
    let text = match &current {
        Some((bytes, _)) => std::str::from_utf8(bytes).context("Couldn't read it as text")?,
        None => "",
    };
    let mut doc =
        Doc::parse(format, text).context("Couldn't read it. Fix the syntax and sync again")?;

    let (no_values, no_tables) = (BTreeMap::new(), BTreeSet::new());
    let values = want.map_or(&no_values, |w| &w.values);
    let tables = want.map_or(&no_tables, |w| &w.tables);
    let had_values: BTreeMap<&KeyPath, &String> = had
        .map(|h| h.values.iter().map(|(k, v)| (k, v)).collect())
        .unwrap_or_default();
    let had_tables = had.map_or(&no_tables, |h| &h.tables);
    let mut keys = Vec::new();
    let mut kept = Vec::new();
    // Whether the user's own values are about to be replaced, so that the file needs a backup.
    let mut replaced = false;
    let edited = |doc: &Doc, table: &KeyPath| {
        let mut owned = had_values.iter().filter(|(key, _)| key.starts_with(table));
        owned.any(|(key, hash)| doc.get(key).is_none_or(|value| sha_value(&value) != **hash))
    };

    for table in had_tables.difference(tables) {
        if let Some(old) = doc.get(table) {
            replaced |= edited(&doc, table);
            doc.remove(table);
            keys.push(KeyChange {
                key: table.clone(),
                why: Why::Remove,
                old: Some(old),
                new: None,
            });
        }
    }
    // A table is kept or replaced as a whole. A mix of two versions of an MCP server could have both
    // a command and a URL, which Codex refuses.
    for table in tables.intersection(had_tables) {
        let Some(current) = doc.get(table) else {
            continue; // Deleted tables come back.
        };
        if !edited(&doc, table) {
            continue;
        }
        // The edit is already what the repo wants, for example after an upload.
        let mut wanted = values.iter().filter(|(key, _)| key.starts_with(table));
        let mut gone = had_values.keys().filter(|key| {
            key.starts_with(table) && !values.contains_key(**key) && doc.get(key).is_some()
        });
        if wanted.all(|(key, value)| doc.get(key).as_ref() == Some(value)) && gone.next().is_none()
        {
            continue;
        }
        let wanted = values.iter().filter(|(key, _)| key.starts_with(table));
        let wanted: Vec<_> = wanted.map(|(key, value)| (key, sha_value(value))).collect();
        let before = had_values.iter().filter(|(key, _)| key.starts_with(table));
        if before.map(|(key, hash)| (*key, (*hash).clone())).eq(wanted) {
            let synced = values.iter().filter(|(key, _)| key.starts_with(table));
            let mut old = Value::Object(serde_json::Map::new());
            for (key, value) in synced {
                crate::doc::merge(&mut old, nest(&key[table.len()..], value.clone()));
            }
            kept.push(KeyChange {
                key: table.clone(),
                why: Why::LocalEdit,
                old: Some(old),
                new: Some(current),
            });
        } else {
            replaced = true;
            doc.remove(table);
            keys.push(KeyChange {
                key: table.clone(),
                why: Why::LocalEdit,
                old: Some(current),
                new: None,
            });
        }
    }
    for (key, hash) in &had_values {
        if values.contains_key(*key) {
            continue;
        }
        // A value that changed since then belongs to the user now, except inside an owned table.
        let in_table = tables.iter().any(|table| key.starts_with(table));
        if let Some(old) = doc.get(key).filter(|v| in_table || sha_value(v) == **hash) {
            doc.remove(key);
            keys.push(KeyChange {
                key: key.to_vec(),
                why: Why::Remove,
                old: Some(old),
                new: None,
            });
        }
    }
    for table in tables.difference(had_tables) {
        let Some(old) = doc.get(table) else { continue };
        // The harness may have added keys of its own, such as the tools that were approved.
        let mut wanted = values.iter().filter(|(key, _)| key.starts_with(table));
        let same = wanted.all(|(key, value)| doc.get(key).as_ref() == Some(value));
        if !same {
            replaced = true;
            doc.remove(table);
            keys.push(KeyChange {
                key: table.clone(),
                why: Why::Replace,
                old: Some(old),
                new: None,
            });
        }
    }
    let mut kept_keys: BTreeSet<&KeyPath> = BTreeSet::new();
    for (key, value) in values {
        let old = doc.get(key);
        if old.as_ref() == Some(value) {
            continue;
        }
        if kept.iter().any(|k| key.starts_with(&k.key)) {
            kept_keys.insert(key);
            continue;
        }
        // The user may have replaced a whole group of settings with a single value.
        let group = (1..key.len())
            .map(|end| key[..end].to_vec())
            .find_map(|parent| {
                let value = doc.get(&parent)?;
                (!value.is_object() && had_values.contains_key(key)).then_some((parent, value))
            });
        if let Some((parent, current)) = group {
            let inside = |k: &KeyPath| k.starts_with(&parent);
            let now = values
                .iter()
                .filter(|(k, _)| inside(k))
                .map(|(k, v)| (k, sha_value(v)));
            let before = had_values.iter().filter(|(k, _)| inside(k));
            if before.map(|(k, hash)| (*k, (*hash).clone())).eq(now) {
                let mut synced = Value::Object(serde_json::Map::new());
                for (k, v) in values.iter().filter(|(k, _)| inside(k)) {
                    crate::doc::merge(&mut synced, nest(&k[parent.len()..], v.clone()));
                    kept_keys.insert(k);
                }
                kept.push(KeyChange {
                    key: parent,
                    why: Why::LocalEdit,
                    old: Some(synced),
                    new: Some(current),
                });
                continue;
            }
            replaced = true;
        }
        if let (Some(current), Some(hash)) = (&old, had_values.get(key))
            && sha_value(value) == **hash
        {
            kept_keys.insert(key);
            kept.push(KeyChange {
                key: key.clone(),
                why: Why::LocalEdit,
                old: Some(value.clone()),
                new: Some(current.clone()),
            });
            continue;
        }
        let in_replaced_table = keys.iter().any(|k: &KeyChange| {
            k.why == Why::LocalEdit && k.new.is_none() && key.starts_with(&k.key)
        });
        let why = match (&old, had_values.get(key)) {
            (None, None) => Why::New,
            (None, Some(_)) if in_replaced_table => Why::Update,
            (None, Some(_)) => Why::LocalEdit,
            (Some(old), Some(hash)) if sha_value(old) == **hash => Why::Update,
            (Some(_), Some(_)) => Why::LocalEdit,
            (Some(_), None) => Why::Replace,
        };
        replaced |= matches!(why, Why::Replace | Why::LocalEdit) && old.is_some();
        doc.set(key, value)?;
        keys.push(KeyChange {
            key: key.clone(),
            why,
            old,
            new: Some(value.clone()),
        });
    }

    let on_disk = current
        .as_ref()
        .map(|(_, meta)| meta.permissions().mode() & 0o777);
    let mut mode = on_disk.unwrap_or(0o644);
    if want.is_some_and(|w| w.private) {
        mode &= 0o600;
    }
    if keys.is_empty() && (on_disk == Some(mode) || on_disk.is_none()) {
        return Ok((None, kept));
    }
    let new = if keys.is_empty() {
        text.to_string()
    } else {
        doc.to_string()
    };
    // The harness must be able to read the result, so check it before it goes to disk.
    let check = Doc::parse(format, &new).context("Couldn't edit it without breaking the syntax")?;
    if values
        .iter()
        .any(|(key, value)| !kept_keys.contains(key) && check.get(key).as_ref() != Some(value))
    {
        bail!("Couldn't add the new values to it. Move the file away and sync again.");
    }
    let change = Change::Edit {
        path: path.to_path_buf(),
        target,
        keys,
        backup: current.is_some() && (had.is_none() || replaced),
        old: current.map(|(bytes, _)| bytes),
        new: new.into_bytes(),
        mode,
    };
    Ok((Some(change), kept))
}

fn nest(path: &[String], value: Value) -> Value {
    path.iter().rev().fold(value, |value, key| {
        Value::Object([(key.clone(), value)].into_iter().collect())
    })
}

fn same_folder(root: &Path, plan: &Plan) -> bool {
    let mut found = BTreeSet::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(dir) = folders.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            return false;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                Ok(kind) if kind.is_file() => {
                    found.insert(entry.path());
                }
                _ => return false,
            }
        }
    }
    let wanted = plan.files.iter().filter(|(path, _)| path.starts_with(root));
    let mut count = 0;
    for (path, file) in wanted {
        count += 1;
        if !found.contains(path) || fs::read(path).ok().as_ref() != Some(&file.bytes) {
            return false;
        }
    }
    count == found.len()
}

/// Carries out the changes and records in `state` what is now on disk.
pub fn apply(paths: &Paths, plan: &Plan, outcome: &mut Outcome, state: &mut State) {
    let backup = Backup {
        dir: paths
            .backups()
            .join(jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string()),
        home: &paths.home,
    };
    let mut failed: Vec<PathBuf> = outcome
        .problems
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    for change in &outcome.changes {
        // Nothing may be written into a folder that could not be moved away.
        if failed
            .iter()
            .any(|path| change.path() != path && change.path().starts_with(path))
        {
            failed.push(change.path().to_path_buf());
            continue;
        }
        match carry_out(change, &backup, state) {
            Ok(()) => {
                let time = jiff::Timestamp::now().as_second();
                let what = change.overwrites(paths);
                state
                    .overwritten
                    .extend(what.into_iter().map(|what| Overwritten { time, what }));
            }
            Err(e) => {
                failed.push(change.path().to_path_buf());
                outcome
                    .problems
                    .push((change.path().to_path_buf(), format!("{e:#}")));
            }
        }
    }
    // An editor may have made a file with secrets readable for others. The edit stays, but not that.
    for kept in &outcome.kept {
        if let KeptEdit::File { private: true, .. } = kept.edit
            && let Ok(meta) = fs::metadata(&kept.path)
            && meta.permissions().mode() & 0o077 != 0
            && let Err(e) = fs::set_permissions(&kept.path, fs::Permissions::from_mode(0o600))
        {
            outcome.problems.push((kept.path.clone(), e.to_string()));
        }
    }
    let excess = state.overwritten.len().saturating_sub(20);
    state.overwritten.drain(..excess);

    // A failed path keeps its old record, so the next run tries again.
    let ok = |path: &PathBuf| !failed.contains(path);
    state.files.retain(|path, _| !ok(path));
    let done = plan.files.iter().filter(|(path, _)| ok(path));
    state
        .files
        .extend(done.map(|(path, file)| (path.clone(), sha(&file.bytes))));
    state.folders = plan
        .folders
        .iter()
        .filter(|path| ok(path))
        .cloned()
        .collect();
    state.shared.retain(|path, _| !ok(path));
    for (path, keys) in plan.shared.iter().filter(|(path, _)| ok(path)) {
        let record = SharedState {
            format: keys.format,
            values: keys
                .values
                .iter()
                .map(|(k, v)| (k.clone(), sha_value(v)))
                .collect(),
            tables: keys.tables.clone(),
        };
        state.shared.insert(path.clone(), record);
    }
}

fn carry_out(change: &Change, backup: &Backup, state: &State) -> Result<()> {
    match change {
        Change::MoveAside { path } => backup.take(path, true),
        Change::Remove { path, edited } => {
            if *edited {
                backup.take(path, false)?;
            }
            match fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            // Removes the folders that this leaves empty, up to the managed folder itself.
            if let Some(root) = state.folders.iter().find(|root| path.starts_with(root)) {
                for dir in path
                    .ancestors()
                    .skip(1)
                    .take_while(|dir| dir.starts_with(root))
                {
                    if fs::remove_dir(dir).is_err() {
                        break;
                    }
                }
            }
            Ok(())
        }
        Change::Write {
            path,
            why,
            old,
            new,
            mode,
            ..
        } => {
            unchanged(path, old.as_deref(), new)?;
            if matches!(why, Why::LocalEdit | Why::Replace) {
                backup.take(path, false)?;
            }
            write_atomic(path, new, *mode)
        }
        Change::Edit {
            path,
            target,
            old,
            new,
            mode,
            backup: wanted,
            ..
        } => {
            if *wanted {
                backup.copy_as(target, path)?;
            }
            // This is checked last, because the harness may be running and saving its own changes.
            unchanged(target, old.as_deref(), new)?;
            write_atomic(target, new, *mode)
        }
    }
}

fn unchanged(path: &Path, old: Option<&[u8]>, new: &[u8]) -> Result<()> {
    let current = read(path)?.map(|(bytes, _)| bytes);
    // The file is already new when two managed paths lead to the same file.
    if current.as_deref() != old && current.as_deref() != Some(new) {
        bail!("It changed during the sync. Sync again.");
    }
    Ok(())
}

struct Backup<'a> {
    dir: PathBuf,
    home: &'a Path,
}

impl Backup<'_> {
    fn place(&self, path: &Path) -> Result<PathBuf> {
        let rel = path
            .strip_prefix(self.home)
            .or_else(|_| path.strip_prefix("/"))
            .unwrap_or(path);
        let to = self.dir.join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        Ok(to)
    }

    fn take(&self, path: &Path, remove: bool) -> Result<()> {
        if fs::symlink_metadata(path).is_err() {
            return Ok(()); // already moved through a linked folder
        }
        let to = self.place(path)?;
        if remove && fs::rename(path, &to).is_ok() {
            return Ok(());
        }
        copy_all(path, &to).context("Couldn't back it up")?;
        if remove {
            if fs::symlink_metadata(path)?.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    fn copy_as(&self, from: &Path, name: &Path) -> Result<()> {
        fs::copy(from, self.place(name)?).context("Couldn't back it up")?;
        Ok(())
    }
}

/// Copies a file or folder without following links.
fn copy_all(from: &Path, to: &Path) -> Result<()> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
    } else if kind.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_all(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else {
        fs::copy(from, to)?;
    }
    Ok(())
}

/// Returns the content of a file and the metadata of the path itself, or None if nothing exists.
fn read(path: &Path) -> Result<Option<(Vec<u8>, Metadata)>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    match fs::metadata(path) {
        Ok(real) if real.is_file() => Ok(Some((fs::read(path)?, meta))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Some((Vec::new(), meta))), // broken link
        Err(e) => Err(e.into()),
        Ok(_) => bail!(
            "Couldn't write it, because a folder has the same name. Move the folder away and sync again."
        ),
    }
}

/// Writes through a temporary file, so that a reader never sees half a file.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = path.parent().context("It has no parent folder")?;
    fs::create_dir_all(dir).with_context(|| format!("Couldn't create {}", dir.display()))?;
    let name = path
        .file_name()
        .context("It has no file name")?
        .to_string_lossy();
    let temp = dir.join(format!(".{name}.agentcfg-{}", std::process::id()));
    let _ = fs::remove_file(&temp);
    let write = || -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&temp, path)
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;
    Ok(())
}

pub fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sha_value(value: &Value) -> String {
    sha(value.to_string().as_bytes())
}
