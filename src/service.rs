//! The systemd user timer that polls.

use crate::apply::write_atomic;
use crate::config::{Config, Paths};
use anyhow::{Context, Result, bail};
use std::process::Command;

pub const TIMER: &str = "agentcfg.timer";
pub const SERVICE: &str = "agentcfg.service";

pub fn install(paths: &Paths, config: &Config) -> Result<()> {
    let exe = std::env::current_exe()?;
    let exe = exe.to_str().context("the path of agentcfg is not UTF-8")?;
    let exe = exe
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    let service = format!(
        "[Unit]
Description=Sync coding agent config from git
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
Description=Poll the agentcfg config repo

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

/// Runs a sync under systemd, where a missing SSH agent or PATH entry shows up.
pub fn run_once() -> Result<()> {
    systemctl(&["start", SERVICE])
        .map(drop)
        .context("see `journalctl --user -u agentcfg`")
}

pub fn systemctl(args: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .context("could not run systemctl")?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        bail!("systemctl --user {}: {}", args.join(" "), message.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether user services keep running after logout. None if logind cannot say.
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
