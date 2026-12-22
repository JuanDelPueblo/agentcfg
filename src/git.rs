//! Manages the local checkout of the config repo. Only `agentcfg upload` commits and pushes.

use crate::config::{Config, Paths};
use anyhow::{Context, Result, anyhow, bail};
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

    /// Returns the name of the branch that this machine syncs.
    pub fn branch(&self) -> Result<String> {
        if let Some(branch) = &self.config.branch {
            return Ok(branch.clone());
        }
        let head = self.git(&["ls-remote", "--symref", "--", &self.config.remote, "HEAD"])?;
        let name = head.lines().find_map(|line| {
            let name = line.strip_prefix("ref: refs/heads/")?;
            name.split_whitespace().next()
        });
        name.map(String::from)
            .context("Couldn't find the default branch. Set `branch` in your settings.")
    }

    /// Lists the files that differ from the checked-out commit.
    pub fn changed_files(&self) -> Result<Vec<String>> {
        self.git(&["add", "--all", "--force"])?;
        let names = ["diff", "--cached", "--name-only", "--no-renames", "-z"];
        let names = self.git(&names)?;
        Ok(names
            .split('\0')
            .filter(|n| !n.is_empty())
            .map(String::from)
            .collect())
    }

    /// Returns a file of the checked-out commit, or None if it doesn't have that file.
    pub fn committed(&self, file: &str) -> Result<Option<Vec<u8>>> {
        if self
            .git(&["ls-files", "--with-tree=HEAD", "--", file])?
            .is_empty()
            || self
                .git(&["cat-file", "-e", &format!("HEAD:{file}")])
                .is_err()
        {
            return Ok(None);
        }
        Ok(Some(self.output(&["show", &format!("HEAD:{file}")])?))
    }

    /// Commits the files that `changed_files` found, and returns the new commit.
    pub fn commit(&self, message: &str) -> Result<String> {
        let mut args = vec!["commit", "--quiet", "--message", message];
        if self.config.require_signed {
            args.push("--gpg-sign");
        }
        self.git(&args).map_err(|e| {
            if e.to_string().contains("user.email") {
                return anyhow!(
                    "Couldn't create the commit. Set your name and email address with `git config --global user.name` and `git config --global user.email`."
                );
            }
            e.context("Couldn't create the commit")
        })?;
        self.git(&["rev-parse", "HEAD"])
    }

    /// Moves a commit on top of a newer one. Git combines the two, and stops if they conflict.
    pub fn move_onto(&self, commit: &str, newer: &str) -> Result<String> {
        self.checkout(newer)?;
        let mut args = vec!["cherry-pick", "--allow-empty", "--keep-redundant-commits"];
        if self.config.require_signed {
            args.push("--gpg-sign");
        }
        args.push(commit);
        if let Err(e) = self.git(&args) {
            let _ = self.git(&["cherry-pick", "--abort"]);
            return Err(e.context(
                "Couldn't combine your changes with newer changes in the config repo. Edit the config repo by hand",
            ));
        }
        self.git(&["rev-parse", "HEAD"])
    }

    pub fn check_signature(&self, commit: &str) -> Result<()> {
        if self.config.require_signed {
            self.git(&["verify-commit", commit]).context(
                "Your other machines would refuse this commit. Sign it with a key in `allowed_signers`",
            )?;
        }
        Ok(())
    }

    /// Sends a commit with the user's own git login, because the deploy key can only read. Returns
    /// false if someone else pushed first.
    pub fn push(&self, commit: &str, branch: &str) -> Result<bool> {
        let remote = &self.config.remote;
        let target = format!("{commit}:refs/heads/{branch}");
        let mut command = self.command()?;
        command
            .env_remove("GIT_TERMINAL_PROMPT")
            .args(["push", "--quiet", "--", remote, &target]);
        if self.config.ssh_key.is_some() {
            command.env_remove("GIT_SSH_COMMAND");
        }
        match run(command, "push") {
            Ok(_) => Ok(true),
            Err(e) => {
                let text = e.to_string();
                if ["fetch first", "non-fast-forward", "cannot lock ref"]
                    .iter()
                    .any(|t| text.contains(t))
                {
                    return Ok(false);
                }
                let remote = hide_password(remote);
                Err(e.context(format!(
                    "Couldn't push to {remote}. Check that your own git login can write to it"
                )))
            }
        }
    }

    /// Combines two edits of the same text, or returns None if they conflict.
    pub fn merge(&self, base: &[u8], one: &[u8], two: &[u8]) -> Result<Option<Vec<u8>>> {
        let dir = self.dir.join(".git/agentcfg-merge");
        std::fs::create_dir_all(&dir)?;
        let mut files = Vec::new();
        for (name, bytes) in [("one", one), ("base", base), ("two", two)] {
            let file = dir.join(name);
            std::fs::write(&file, bytes)?;
            files.push(file.to_string_lossy().into_owned());
        }
        let args = ["merge-file", "--stdout", &files[0], &files[1], &files[2]];
        Ok(self.output(&args).ok())
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.output(args)?)
            .trim()
            .to_string())
    }

    fn output(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut command = self.command()?;
        command.args(args);
        run(command, args[0])
    }

    fn command(&self) -> Result<Command> {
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
        Ok(command)
    }
}

fn run(mut command: Command, name: &str) -> Result<Vec<u8>> {
    let output = command
        .output()
        .context("Couldn't run git. Install it and try again.")?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        // Git says nothing at all about a commit without a signature.
        let message = match message.trim() {
            "" => "Git gave no reason",
            message => message,
        };
        bail!("`git {name}` failed: {}", hide_password(message));
    }
    Ok(output.stdout)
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
