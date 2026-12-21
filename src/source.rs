//! Reads the config repo: `common/`, with the machine's profile folder on top.

use crate::config::{Config, Paths};
use crate::doc::{merge, parse_jsonc, parse_toml};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Everything a layer may contain. Anything else is probably a typo.
const KNOWN: &[(&str, &[&str])] = &[
    ("AGENTS.md", &[]),
    ("README.md", &[]),
    ("mcp.json", &[]),
    ("skills", &[]),
    ("hooks", &[]),
    ("claude", &["settings.json", "hooks.json", "extra.md"]),
    ("codex", &["config.toml", "hooks.json", "extra.md"]),
    ("antigravity", &["settings.json", "hooks.json", "extra.md"]),
    ("opencode", &["opencode.json", "plugins", "extra.md"]),
];

#[derive(Clone, PartialEq, Debug)]
pub struct File {
    pub bytes: Vec<u8>,
    pub mode: u32,
}

/// Files by path relative to the folder they came from.
pub type Tree = BTreeMap<PathBuf, File>;

pub struct Source {
    repo: PathBuf,
    layers: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

impl Source {
    pub fn open(paths: &Paths, config: &Config) -> Result<Self> {
        let repo = paths.repo().canonicalize()?;
        let mut source = Source {
            layers: Vec::new(),
            warnings: Vec::new(),
            repo,
        };
        for name in std::iter::once("common").chain(config.profile.as_deref()) {
            let dir = source.repo.join(name);
            if dir.is_dir() {
                source.check_names(name, &dir)?;
                source.layers.push(dir);
            } else if name != "common" {
                source.warnings.push(format!(
                    "the config repo has no `{name}/` folder for this profile"
                ));
            }
        }
        // Without this, an empty or wrong repo would remove everything already synced.
        if !source.repo.join("common").is_dir() {
            bail!("the config repo has no `common/` folder");
        }
        Ok(source)
    }

    fn check_names(&mut self, layer: &str, dir: &Path) -> Result<()> {
        for name in list(dir)? {
            let Some((_, children)) = KNOWN.iter().find(|(known, _)| *known == name) else {
                self.warnings
                    .push(format!("ignored unknown `{layer}/{name}`"));
                continue;
            };
            if !children.is_empty() {
                for child in list(&dir.join(&name))? {
                    if !children.contains(&child.as_str()) {
                        self.warnings
                            .push(format!("ignored unknown `{layer}/{name}/{child}`"));
                    }
                }
            }
        }
        Ok(())
    }

    /// The text of a file in every layer that has it.
    fn read(&self, rel: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for layer in &self.layers {
            let file = layer.join(rel);
            if std::fs::symlink_metadata(&file).is_ok() {
                let bytes = self.read_file(&file)?.bytes;
                let text = String::from_utf8(bytes)
                    .with_context(|| format!("{} is not UTF-8", self.show(&file)))?;
                out.push(text);
            }
        }
        Ok(out)
    }

    fn parse(&self, rel: &str) -> Result<Vec<Value>> {
        let toml = rel.ends_with(".toml");
        self.read(rel)?
            .iter()
            .map(|text| {
                let value = if toml {
                    parse_toml(text)
                } else {
                    parse_jsonc(text)
                }
                .with_context(|| format!("invalid {rel}"))?;
                if !value.is_object() {
                    bail!("invalid {rel}: expected an object");
                }
                Ok(value)
            })
            .collect()
    }

    /// A settings file with all layers merged by key.
    pub fn settings(&self, rel: &str) -> Result<Value> {
        let mut out = Value::Object(Map::new());
        for value in self.parse(rel)? {
            merge(&mut out, value);
        }
        if let Some(map) = out.as_object_mut() {
            map.shift_remove("$schema");
        }
        Ok(out)
    }

    /// `{"hooks": {"<event>": [..]}}` as Claude Code and Codex use it. Every layer's hooks run.
    pub fn event_hooks(&self, rel: &str) -> Result<Option<Value>> {
        let mut events: Map<String, Value> = Map::new();
        for value in self.parse(rel)? {
            let hooks = value
                .get("hooks")
                .and_then(Value::as_object)
                .with_context(|| format!("invalid {rel}: expected a `hooks` object"))?;
            for (event, groups) in hooks {
                let groups = groups
                    .as_array()
                    .with_context(|| format!("invalid {rel}: `{event}` must be a list"))?;
                if let Value::Array(all) = events
                    .entry(event.clone())
                    .or_insert_with(|| Value::Array(Vec::new()))
                {
                    all.extend(groups.iter().cloned());
                }
            }
        }
        Ok((!events.is_empty()).then(|| serde_json::json!({ "hooks": events })))
    }

    /// Global instructions, then the harness's own addition, each from every layer.
    pub fn instructions(&self, harness: &str) -> Result<Option<String>> {
        let mut parts = self.read("AGENTS.md")?;
        parts.extend(self.read(&format!("{harness}/extra.md"))?);
        let parts: Vec<&str> = parts
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .collect();
        Ok((!parts.is_empty()).then(|| {
            format!(
                "<!-- Managed by agentcfg. Local edits are overwritten: change the config repo instead. -->\n\n{}\n",
                parts.join("\n\n")
            )
        }))
    }

    /// Skills by name. A profile's skill replaces the whole common one.
    pub fn skills(&self) -> Result<BTreeMap<String, Tree>> {
        let mut out = BTreeMap::new();
        for layer in &self.layers {
            let dir = layer.join("skills");
            if !dir.is_dir() {
                continue;
            }
            for name in list(&dir)? {
                let skill = dir.join(&name);
                if !skill.is_dir() {
                    continue; // a README beside the skills
                }
                if name == crate::harness::PLUGIN {
                    bail!("a skill cannot be named `{name}`");
                }
                let tree = self.walk(&skill)?;
                if !tree.contains_key(Path::new("SKILL.md")) {
                    bail!("{} has no SKILL.md", self.show(&skill));
                }
                out.insert(name, tree);
            }
        }
        Ok(out)
    }

    /// A folder with the layers' files on top of each other.
    pub fn tree(&self, rel: &str) -> Result<Tree> {
        let mut out = Tree::new();
        for layer in &self.layers {
            let dir = layer.join(rel);
            if dir.is_dir() {
                out.extend(self.walk(&dir)?);
            }
        }
        Ok(out)
    }

    /// Standard `mcpServers` from every layer. A profile can replace a server or adjust it.
    pub fn servers(&self) -> Result<Map<String, Value>> {
        let mut out: Map<String, Value> = Map::new();
        for value in self.parse("mcp.json")? {
            let servers = value
                .get("mcpServers")
                .and_then(Value::as_object)
                .context("invalid mcp.json: expected an `mcpServers` object")?;
            for (name, server) in servers {
                let replaces = server.get("command").is_some() || server.get("url").is_some();
                match out.get_mut(name) {
                    Some(base) if !replaces => merge(base, server.clone()),
                    _ => {
                        out.insert(name.clone(), server.clone());
                    }
                }
            }
        }
        Ok(out)
    }

    fn walk(&self, root: &Path) -> Result<Tree> {
        let mut out = Tree::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(dir) = folders.pop() {
            if dir.components().count() > root.components().count() + 20 {
                bail!("{} is nested too deeply", self.show(root));
            }
            for name in list(&dir)? {
                let path = dir.join(name);
                if path.is_dir() {
                    self.check_inside(&path)?;
                    folders.push(path);
                } else {
                    let file = self.read_file(&path)?;
                    out.insert(path.strip_prefix(root)?.to_path_buf(), file);
                }
            }
        }
        Ok(out)
    }

    fn read_file(&self, path: &Path) -> Result<File> {
        self.check_inside(path)?;
        let read = || -> std::io::Result<File> {
            let executable = std::fs::metadata(path)?.permissions().mode() & 0o100 != 0;
            Ok(File {
                bytes: std::fs::read(path)?,
                mode: if executable { 0o755 } else { 0o644 },
            })
        };
        read().with_context(|| format!("could not read {}", self.show(path)))
    }

    /// A link in the repo must not pull in files from the rest of the machine.
    fn check_inside(&self, path: &Path) -> Result<()> {
        let real = path
            .canonicalize()
            .with_context(|| format!("broken link {}", self.show(path)))?;
        if !real.starts_with(&self.repo) || real.starts_with(self.repo.join(".git")) {
            bail!("{} links outside the config repo", self.show(path));
        }
        Ok(())
    }

    fn show(&self, path: &Path) -> String {
        path.strip_prefix(&self.repo)
            .unwrap_or(path)
            .display()
            .to_string()
    }
}

/// Sorted names in a folder, without hidden bookkeeping such as `.gitkeep`.
fn list(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let name = entry?.file_name();
        let name = name
            .into_string()
            .map_err(|name| anyhow::anyhow!("file name is not UTF-8: {name:?}"))?;
        if name != ".gitkeep" && name != ".DS_Store" {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}
