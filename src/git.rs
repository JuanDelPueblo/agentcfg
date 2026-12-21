//! Manages the local checkout of the config repo. This module fetches and never pushes.

use crate::config::{Config, Paths};
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::process::Command;

const GOOD: &str = "refs/agentcfg/good";

pub struct Repo<'a> {
    dir: PathBuf,
    config: &'a Config,
    paths: &'a Paths,
}

impl<'a> Repo<'a> {
    pub fn open(config: &'a Config, paths: &'a Paths) -> Result<Self> {
        let repo = Repo {
            dir: paths.repo(),
            config,
            paths,
        };
        if !repo.dir.join(".git").exists() {
            std::fs::create_dir_all(&repo.dir)?;
            repo.git(&["init", "--quiet"])?;
        }
        Ok(repo)
    }

    /// Downloads the newest commit without touching the checkout, and returns its id.
    pub fn fetch(&self) -> Result<String> {
        let branch = match &self.config.branch {
            Some(branch) => format!("refs/heads/{branch}"),
            None => "HEAD".into(),
        };
        let remote = &self.config.remote;
        self.git(&[
            "fetch",
            "--quiet",
            "--no-tags",
            "--depth=1",
            "--",
            remote,
            &branch,
        ])
        .with_context(|| format!("Couldn't fetch {}", hide_password(remote)))?;
        let commit = self.git(&["rev-parse", "FETCH_HEAD^{commit}"])?;
        if self.config.require_signed {
            self.git(&["verify-commit", &commit]).with_context(|| {
                format!("Commit {} isn't signed by a trusted key", &commit[..8])
            })?;
        }
        Ok(commit)
    }

    pub fn checkout(&self, commit: &str) -> Result<()> {
        self.git(&["checkout", "--quiet", "--force", "--detach", commit])?;
        self.git(&["clean", "-ffdxq"])?;
        Ok(())
    }

    /// Keeps the last applied commit from being garbage-collected.
    pub fn mark_good(&self, commit: &str) -> Result<()> {
        self.git(&["update-ref", GOOD, commit]).map(drop)
    }

    pub fn subject(&self, commit: &str) -> Result<String> {
        self.git(&["log", "-1", "--format=%s", commit])
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let mut command = Command::new("git");
        command
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .arg("-C")
            .arg(&self.dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        if let Some(key) = &self.config.ssh_key {
            let key = self.paths.expand(key)?;
            let key = key.to_string_lossy().replace('\'', r"'\''");
            command.env(
                "GIT_SSH_COMMAND",
                format!("ssh -i '{key}' -o IdentitiesOnly=yes -o ConnectTimeout=20"),
            );
        }
        if let Some(signers) = &self.config.allowed_signers {
            let signers = self.paths.expand(signers)?;
            command
                .arg("-c")
                .arg(format!("gpg.ssh.allowedSignersFile={}", signers.display()));
        }
        let output = command
            .args(args)
            .output()
            .context("Couldn't run git. Install it and try again.")?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            // Git says nothing at all about a commit without a signature.
            let message = match message.trim() {
                "" => "Git gave no reason",
                message => message,
            };
            bail!("`git {}` failed: {}", args[0], hide_password(message));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

/// Drops `user:password@` from any https URL in the text, so it never reaches a log.
pub fn hide_password(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("://") {
        let (before, after) = rest.split_at(start + 3);
        out.push_str(before);
        let end = after
            .find(['/', ' ', '\'', '"', '\n'])
            .unwrap_or(after.len());
        rest = match after[..end].rfind('@') {
            Some(at) if before.ends_with("http://") || before.ends_with("https://") => {
                &after[at + 1..]
            }
            _ => after,
        };
    }
    out + rest
}

#[cfg(test)]
mod tests {
    #[test]
    fn passwords_stay_out_of_messages() {
        let hide = super::hide_password;
        assert_eq!(
            hide("fatal: 'https://u:tok@h.com/r.git' x"),
            "fatal: 'https://h.com/r.git' x"
        );
        assert_eq!(hide("ssh://git@h.com/r"), "ssh://git@h.com/r");
        assert_eq!(hide("git@h.com:a/b"), "git@h.com:a/b");
    }
}
