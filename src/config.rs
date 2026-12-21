//! This machine's own settings and the paths agentcfg uses.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    Claude,
    Codex,
    Antigravity,
    Opencode,
}

pub const ALL_HARNESSES: [Harness; 4] = [
    Harness::Claude,
    Harness::Codex,
    Harness::Antigravity,
    Harness::Opencode,
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Git URL of the config repo.
    pub remote: String,
    /// Branch to follow. The remote's default branch when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Folder of the config repo layered on top of `common/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Time between polls, as a systemd time span.
    #[serde(default = "default_interval")]
    pub interval: String,
    /// Private key for the git remote, such as a read-only deploy key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<String>,
    /// Refuse commits that `git verify-commit` does not accept.
    #[serde(default)]
    pub require_signed: bool,
    /// SSH allowed-signers file for `require_signed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_signers: Option<String>,
    #[serde(default = "default_harnesses")]
    pub harnesses: Vec<Harness>,
    #[serde(default)]
    pub homes: Homes,
}

/// Config directories. Several Claude or Codex homes are allowed, one per account.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Homes {
    pub claude: Vec<String>,
    pub codex: Vec<String>,
    pub opencode: String,
}

impl Default for Homes {
    fn default() -> Self {
        Homes {
            claude: vec!["~/.claude".into()],
            codex: vec!["~/.codex".into()],
            opencode: "~/.config/opencode".into(),
        }
    }
}

impl Homes {
    /// systemd does not see variables exported by a shell profile, so `init` records them.
    pub fn from_env() -> Self {
        let mut homes = Homes::default();
        let var = |name: &str| std::env::var(name).ok().filter(|v| v.starts_with('/'));
        if let Some(dir) = var("CLAUDE_CONFIG_DIR") {
            homes.claude = vec![dir];
        }
        if let Some(dir) = var("CODEX_HOME") {
            homes.codex = vec![dir];
        }
        if let Some(dir) = var("OPENCODE_CONFIG_DIR") {
            homes.opencode = dir;
        } else if let Some(dir) = var("XDG_CONFIG_HOME") {
            homes.opencode = format!("{dir}/opencode");
        }
        homes
    }
}

fn default_interval() -> String {
    "5min".into()
}

pub fn default_harnesses() -> Vec<Harness> {
    ALL_HARNESSES.to_vec()
}

/// Fixed locations below the home directory, the same for a shell and for systemd.
#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Self> {
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
        if !home.is_absolute() {
            bail!("HOME is not an absolute path");
        }
        Ok(Paths { home })
    }
    pub fn config_dir(&self) -> PathBuf {
        self.home.join(".config/agentcfg")
    }
    pub fn config(&self) -> PathBuf {
        self.config_dir().join("config.toml")
    }
    pub fn secrets(&self) -> PathBuf {
        self.config_dir().join("secrets.env")
    }
    pub fn state_dir(&self) -> PathBuf {
        self.home.join(".local/state/agentcfg")
    }
    pub fn state(&self) -> PathBuf {
        self.state_dir().join("state.json")
    }
    pub fn backups(&self) -> PathBuf {
        self.state_dir().join("backups")
    }
    pub fn repo(&self) -> PathBuf {
        self.home.join(".local/share/agentcfg/repo")
    }
    pub fn hooks(&self) -> PathBuf {
        self.home.join(".local/share/agentcfg/hooks")
    }
    pub fn units(&self) -> PathBuf {
        self.home.join(".config/systemd/user")
    }

    pub fn expand(&self, path: &str) -> Result<PathBuf> {
        let expanded = match path.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => PathBuf::from(path),
        };
        if !expanded.is_absolute() {
            bail!("path must start with / or ~/: {path}");
        }
        Ok(expanded)
    }

    /// A path for people, with the home directory shortened to `~`.
    pub fn show(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }
}

impl Config {
    pub fn load(paths: &Paths) -> Result<Self> {
        let file = paths.config();
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                bail!("not set up yet: run `agentcfg init <git-url>`")
            }
            Err(e) => return Err(e).with_context(|| paths.show(&file)),
        };
        let config: Config =
            toml_edit::de::from_str(&text).with_context(|| format!("in {}", paths.show(&file)))?;
        config.validate(paths)?;
        Ok(config)
    }

    pub fn validate(&self, paths: &Paths) -> Result<()> {
        if self.remote.is_empty() || self.remote.starts_with('-') {
            bail!("`remote` is not a git URL: {:?}", self.remote);
        }
        if let Some(branch) = &self.branch
            && (branch.is_empty() || branch.starts_with('-') || branch.contains(':'))
        {
            bail!("`branch` is not a branch name: {branch:?}");
        }
        if let Some(profile) = &self.profile
            && (profile.is_empty() || profile.starts_with('.') || profile.contains('/'))
        {
            bail!("`profile` must be a folder name: {profile:?}");
        }
        if self.interval.is_empty() || self.interval.contains(['\n', '%']) {
            bail!("`interval` is not a time span: {:?}", self.interval);
        }
        for home in self.homes.claude.iter().chain(&self.homes.codex) {
            paths.expand(home)?;
        }
        paths.expand(&self.homes.opencode)?;
        Ok(())
    }

    pub fn has(&self, harness: Harness) -> bool {
        self.harnesses.contains(&harness)
    }
}
