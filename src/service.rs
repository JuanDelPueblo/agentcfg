//! Installs and queries the systemd user timer that runs `agentcfg sync` regularly.

use crate::apply::write_atomic;
use crate::config::{Config, Paths};
use anyhow::{Context, Result, bail};
use std::process::Command;

pub const TIMER: &str = "agentcfg.timer";
pub const SERVICE: &str = "agentcfg.service";

pub fn install(paths: &Paths, config: &Config) -> Result<()> {
    let exe = std::env::current_exe()?;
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
    systemctl(&["restart", TIMER])?;
    Ok(())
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
