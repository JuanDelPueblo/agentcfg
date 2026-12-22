//! Reads the config repo. The machine's profile folder is layered on top of `common/`.

use crate::config::{Config, Paths};
use crate::doc::{merge, parse_jsonc, parse_toml};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The first line of every synced instructions file.
pub const HEADER: &str = "<!-- agentcfg syncs this file. To share an edit with your other machines, run `agentcfg upload`. -->";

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
                    "The config repo has no `{name}/` folder for this profile."
                ));
            }
        }
        // Without this, an empty or wrong repo would remove everything already synced.
        if !source.repo.join("common").is_dir() {
            bail!("The config repo has no `common/` folder. Add one, or check the git URL.");
        }
        Ok(source)
    }

    fn check_names(&mut self, layer: &str, dir: &Path) -> Result<()> {
        for name in list(dir)? {
            let Some((_, children)) = KNOWN.iter().find(|(known, _)| *known == name) else {
                self.warnings
                    .push(format!("Ignored `{layer}/{name}`. Check the spelling."));
                continue;
            };
            if !children.is_empty() {
                for child in list(&dir.join(&name))? {
                    if !children.contains(&child.as_str()) {
                        self.warnings.push(format!(
                            "Ignored `{layer}/{name}/{child}`. Check the spelling."
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Returns the text of a file from every layer that has it.
    fn read(&self, rel: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for layer in &self.layers {
            let file = layer.join(rel);
            if std::fs::symlink_metadata(&file).is_ok() {
                out.push(self.read_text(&file)?);
            }
        }
        Ok(out)
    }

    fn read_text(&self, file: &Path) -> Result<String> {
        String::from_utf8(self.read_file(file)?.bytes)
            .with_context(|| format!("Couldn't read {} as text", self.show(file)))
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
                .with_context(|| format!("Couldn't read {rel}"))?;
                if !value.is_object() {
                    bail!("Couldn't read {rel}. It must contain a JSON object.");
                }
                Ok(value)
            })
            .collect()
    }

    /// Returns a settings file with all layers merged by key.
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
                .with_context(|| {
                    format!("Couldn't read {rel}. Put the events inside a `hooks` object.")
                })?;
            for (event, groups) in hooks {
                let groups = groups
                    .as_array()
                    .with_context(|| format!("Couldn't read {rel}. Make `{event}` a list."))?;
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

    /// Joins the global instructions and the harness's own addition, each from every layer.
    pub fn instructions(&self, harness: &str) -> Result<Option<String>> {
        let parts = self.instruction_parts(harness)?;
        let parts: Vec<&str> = parts.iter().map(|(_, text)| text.trim()).collect();
        Ok((!parts.is_empty()).then(|| format!("{HEADER}\n\n{}\n", parts.join("\n\n"))))
    }

    /// Returns the files that make up the instructions of a harness, in order, with their text.
    pub fn instruction_parts(&self, harness: &str) -> Result<Vec<(String, String)>> {
        let mut parts = Vec::new();
        for rel in ["AGENTS.md".to_string(), format!("{harness}/extra.md")] {
            for layer in self.layers_with(&rel) {
                let text = self.read_text(&self.repo.join(&layer).join(&rel))?;
                if !text.trim().is_empty() {
                    parts.push((format!("{layer}/{rel}"), text));
                }
            }
        }
        Ok(parts)
    }

    /// Returns the names of the layers that have a file or folder, lowest first.
    pub fn layers_with(&self, rel: &str) -> Vec<String> {
        let layers = self.layers.iter().filter(|layer| layer.join(rel).exists());
        layers.map(|layer| self.show(layer)).collect()
    }

    /// Returns every name that an MCP server refers to, in all folders. Other profiles matter too,
    /// because their machines use the same names.
    pub fn referenced_names(&self) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        for folder in list(&self.repo)? {
            let file = self.repo.join(folder).join("mcp.json");
            if file.is_file() {
                for part in self.read_text(&file)?.split("${").skip(1) {
                    let name = part.split(['}', ':']).next().unwrap_or_default();
                    let name = if name == "env" {
                        &part["env:".len()..]
                    } else {
                        name
                    };
                    out.insert(name.split('}').next().unwrap_or_default().to_string());
                }
            }
        }
        Ok(out)
    }

    /// Returns one parsed file of one layer.
    pub fn layer_value(&self, layer: &str, rel: &str) -> Result<Value> {
        let text = self.read_text(&self.repo.join(layer).join(rel))?;
        if rel.ends_with(".toml") {
            parse_toml(&text)
        } else {
            parse_jsonc(&text)
        }
    }

    /// Returns the skills by name. A skill in the profile replaces the whole common one.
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
                    bail!(
                        "Couldn't sync the skill `{name}`. Rename it, because agentcfg uses that name."
                    );
                }
                let tree = self.walk(&skill)?;
                if !tree.contains_key(Path::new("SKILL.md")) {
                    bail!(
                        "Couldn't sync the skill in {}. Add a SKILL.md file to it.",
                        self.show(&skill)
                    );
                }
                out.insert(name, tree);
            }
        }
        Ok(out)
    }

    /// Returns the files of a folder. A file in the profile replaces the common one.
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

    /// Returns the MCP servers from every layer. A profile can replace a server or adjust it.
    pub fn servers(&self) -> Result<Map<String, Value>> {
        let mut out: Map<String, Value> = Map::new();
        for value in self.parse("mcp.json")? {
            if value.as_object().is_some_and(Map::is_empty) {
                continue;
            }
            let servers = value.get("mcpServers").and_then(Value::as_object).context(
                "Couldn't read mcp.json. Put the servers inside an `mcpServers` object.",
            )?;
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
                bail!(
                    "Couldn't sync {}. It has too many nested folders.",
                    self.show(root)
                );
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
        read().with_context(|| format!("Couldn't read {}", self.show(path)))
    }

    /// A link in the repo must not pull in files from the rest of the machine.
    fn check_inside(&self, path: &Path) -> Result<()> {
        let real = path
            .canonicalize()
            .with_context(|| format!("Couldn't follow the link {}", self.show(path)))?;
        if !real.starts_with(&self.repo) || real.starts_with(self.repo.join(".git")) {
            bail!(
                "Couldn't sync {}. Replace the link with a file inside the config repo.",
                self.show(path)
            );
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

/// Returns the sorted names in a folder, without bookkeeping files such as `.gitkeep`.
fn list(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let name = entry?.file_name();
        let name = name.into_string().map_err(|name| {
            anyhow::anyhow!("Couldn't read the file name {name:?}. Rename the file.")
        })?;
        if name != ".gitkeep" && name != ".DS_Store" {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}
