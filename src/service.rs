//! Installs and queries the systemd user timer that runs `agentcfg sync` regularly.

use crate::apply::write_atomic;
use crate::config::{Config, Paths};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const TIMER: &str = "agentcfg.timer";
pub const SERVICE: &str = "agentcfg.service";

/// Whether the files of the timer come from a Nix config. Those are links into the Nix store, and
/// agentcfg must not replace them.
pub fn managed_by_nix(paths: &Paths) -> bool {
    let timer = paths.units().join(TIMER).canonicalize();
    timer.is_ok_and(|timer| in_nix_store(&timer))
}

pub fn in_nix_store(path: &Path) -> bool {
    path.starts_with("/nix/store")
}

/// Says how to turn background sync on again.
pub fn how_to_turn_on(paths: &Paths) -> &'static str {
    if managed_by_nix(paths) {
        "Run `systemctl --user restart agentcfg.timer`."
    } else {
        "Run `agentcfg install-service`."
    }
}

/// Returns a path of the program that stays valid after an update.
fn program() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let search = std::env::var_os("PATH").unwrap_or_default();
    lasting_path(&exe, std::env::split_paths(&search)).context(
        "Couldn't find an installed copy of agentcfg. Add it to your Nix config or profile first.",
    )
}

/// A path in the Nix store belongs to one version, and disappears when old versions are deleted.
/// The profile that is on `PATH` always links to the current one.
fn lasting_path(exe: &Path, search: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    if !in_nix_store(exe) {
        return Some(exe.to_path_buf());
    }
    let name = exe.file_name()?;
    let mut found = search.map(|dir| dir.join(name));
    found.find(|path| {
        path.is_absolute()
            && !in_nix_store(path)
            && path.canonicalize().is_ok_and(|real| real == exe)
    })
}

pub fn install(paths: &Paths, config: &Config) -> Result<()> {
    if managed_by_nix(paths) {
        bail!("Your Nix config manages background sync. Change it there and rebuild.");
    }
    let exe = program()?;
    let exe = exe.to_str().context(
        "Couldn't use the path of the agentcfg program. Move it to a folder with a plain name.",
    )?;
    let exe = exe
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    let service = format!(
        "[Unit]
Description=Sync coding agent config from a git repo
Documentation=https://github.com/JuanDelPueblo/agentcfg

[Service]
Type=oneshot
ExecStart=\"{exe}\" sync
TimeoutStartSec=3min
Nice=10
NoNewPrivileges=true
"
    );
    let interval = &config.interval;
    let timer = format!(
        "[Unit]
Description=Run agentcfg sync regularly

[Timer]
OnActiveSec=10s
OnUnitInactiveSec={interval}
RandomizedDelaySec=20s
AccuracySec=10s

[Install]
WantedBy=timers.target
"
    );
    write_atomic(&paths.units().join(SERVICE), service.as_bytes(), 0o644)?;
    write_atomic(&paths.units().join(TIMER), timer.as_bytes(), 0o644)?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", TIMER])?;
    restart()
}

/// Starts the timer again. A timer that had nothing to run yet waits forever otherwise.
pub fn restart() -> Result<()> {
    systemctl(&["restart", TIMER]).map(drop)
}

/// Runs one sync under systemd. This reveals a missing SSH agent or PATH entry right away.
pub fn run_once() -> Result<()> {
    systemctl(&["start", SERVICE])
        .map(drop)
        .context("Run `journalctl --user -u agentcfg` to see why")
}

pub fn systemctl(args: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .context("Couldn't run systemctl")?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`systemctl --user {}` failed: {}",
            args.join(" "),
            message.trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Says how to keep background sync running after logout.
pub fn how_to_linger() -> String {
    // NixOS can undo what `loginctl` did, because the user account is part of its config.
    if Path::new("/etc/NIXOS").exists() {
        let user = std::env::var("USER").unwrap_or_else(|_| "NAME".into());
        format!("set `users.users.{user}.linger = true;` in your NixOS config")
    } else {
        "run `sudo loginctl enable-linger \"$(id -un)\"`".into()
    }
}

/// Returns whether user services keep running after logout, or None if logind cannot tell.
pub fn lingering() -> Option<bool> {
    let id = Command::new("id").arg("-un").output().ok()?;
    let user = String::from_utf8(id.stdout).ok()?;
    let output = Command::new("loginctl")
        .args(["show-user", user.trim(), "--property=Linger", "--value"])
        .output()
        .ok()?;
    match String::from_utf8_lossy(&output.stdout).trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timer_never_points_into_the_nix_store() {
        let dir = tempfile::tempdir().unwrap();
        let search = || [PathBuf::from("/nix/store/x/bin"), dir.path().to_path_buf()].into_iter();
        let normal = Path::new("/home/me/.local/bin/agentcfg");
        assert_eq!(lasting_path(normal, search()).as_deref(), Some(normal));
        // A copy that only `nix run` knows has no lasting path.
        let store = Path::new("/nix/store/x-agentcfg/bin/agentcfg");
        assert_eq!(lasting_path(store, search()), None);
        // Another program of the same name is not this one.
        std::fs::write(dir.path().join("agentcfg"), "").unwrap();
        assert_eq!(lasting_path(store, search()), None);
    }
}
