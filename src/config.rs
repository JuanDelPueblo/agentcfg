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

impl Harness {
    /// The folder for this harness in the config repo.
    pub fn folder(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
            Harness::Antigravity => "antigravity",
            Harness::Opencode => "opencode",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Harness::Claude => "Claude Code",
            Harness::Codex => "Codex",
            Harness::Antigravity => "Antigravity",
            Harness::Opencode => "OpenCode",
        }
    }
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
    /// The git URL of the config repo.
    pub remote: String,
    /// The branch to follow. When this is unset, agentcfg follows the default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The folder of the config repo that is layered on top of `common/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The time between syncs, written as a systemd time span such as `5min`.
    #[serde(default = "default_interval")]
    pub interval: String,
    /// The private key for the git remote, such as a read-only deploy key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<String>,
    /// Refuses commits that `git verify-commit` does not accept.
    #[serde(default)]
    pub require_signed: bool,
    /// The SSH allowed-signers file that `require_signed` checks against.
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
        let home = PathBuf::from(
            std::env::var_os("HOME")
                .context("Couldn't find your home directory. Set HOME and try again.")?,
        );
        if !home.is_absolute() {
            bail!("Couldn't use HOME. Set it to a full path and try again.");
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
            bail!("Couldn't use the path {path}. Start it with / or ~/.");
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
                bail!("This machine isn't set up yet. Run `agentcfg init <git-url>`.")
            }
            Err(e) => return Err(e).with_context(|| paths.show(&file)),
        };
        let config: Config = toml_edit::de::from_str(&text)
            .with_context(|| format!("Couldn't read the settings in {}", paths.show(&file)))?;
        config.validate(paths)?;
        Ok(config)
    }

    pub fn validate(&self, paths: &Paths) -> Result<()> {
        if self.remote.is_empty() || self.remote.starts_with('-') {
            bail!(
                "Couldn't use {:?} as the config repo. Set `remote` to a git URL.",
                self.remote
            );
        }
        if let Some(branch) = &self.branch
            && (branch.is_empty() || branch.starts_with('-') || branch.contains(':'))
        {
            bail!("Couldn't use {branch:?} as the branch. Set `branch` to a branch name.");
        }
        if let Some(profile) = &self.profile
            && (profile.is_empty() || profile.starts_with('.') || profile.contains('/'))
        {
            bail!(
                "Couldn't use {profile:?} as the profile. Set `profile` to a folder name in the config repo."
            );
        }
        if self.interval.is_empty() || self.interval.contains(['\n', '%']) {
            bail!(
                "Couldn't use {:?} as the interval. Set `interval` to a time such as 5min.",
                self.interval
            );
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
