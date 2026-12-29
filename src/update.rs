//! Implements `agentcfg update`, which replaces the running program with the newest release.

use crate::apply::sha;
use anstream::println;
use anyhow::{Context, Result, anyhow, bail};
use std::fmt;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const REPO: &str = "https://github.com/JuanDelPueblo/agentcfg";

/// The fields are compared in order, so 0.1.9 is older than 0.1.10.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version(u32, u32, u32);

impl Version {
    /// Accepts only plain versions such as 0.1.10, because the result goes into URLs.
    fn parse(text: &str) -> Option<Version> {
        let mut parts = text.split('.').map(|part| {
            let digits = part.bytes().all(|b| b.is_ascii_digit());
            let plain = digits && (part == "0" || !part.starts_with('0'));
            plain.then(|| part.parse().ok()).flatten()
        });
        let version = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

pub fn run(check: bool) -> Result<bool> {
    let current = Version::parse(env!("CARGO_PKG_VERSION"))
        .context("Couldn't read the version of this program. Install agentcfg again.")?;
    let newest = newest()?;
    if newest == current {
        println!("agentcfg {current} is the newest version");
    } else if newest < current {
        println!("agentcfg {current} is newer than the newest release, {newest}");
    } else {
        let exe = std::env::current_exe()
            .and_then(fs::canonicalize)
            .context("Couldn't find the file of this program. Install agentcfg again.")?;
        if let Some(advice) = managed_elsewhere(&exe) {
            let message = format!("agentcfg {newest} is available. You have {current}. {advice}");
            if check {
                println!("{message}");
                return Ok(true);
            }
            bail!("{message}");
        }
        if check {
            println!(
                "agentcfg {newest} is available. You have {current}. Run `agentcfg update` to install it."
            );
            return Ok(true);
        }
        // This creates and deletes a file, so that a folder problem shows up before the download.
        Temp::create(&exe, b"")?;
        let bytes = download(newest)?;
        replace(&exe, &bytes, newest)?;
        println!("Updated agentcfg from {current} to {newest}");
    }
    Ok(true)
}

/// Finds the newest version from the page that GitHub redirects to. The GitHub API would also
/// know it, but it allows only a few requests per hour.
fn newest() -> Result<Version> {
    let action = "check for a new version";
    let args = [
        "--head",
        "--output",
        "/dev/null",
        "--write-out",
        "%{url_effective}",
        "--max-time",
        "60",
    ];
    let page = curl(&args, &format!("{REPO}/releases/latest"), action)?;
    String::from_utf8(page)
        .ok()
        .and_then(|url| Version::parse(url.trim().rsplit_once("/releases/tag/v")?.1))
        .with_context(|| {
            format!(
                "Couldn't {action}, because GitHub returned an unexpected page. Try again later."
            )
        })
}

/// Returns the program of one release. The checksum comes from the same release, so a release
/// that is published during the update can't mix them up.
fn download(version: Version) -> Result<Vec<u8>> {
    let arch = std::env::consts::ARCH;
    if !["x86_64", "aarch64"].contains(&arch) {
        bail!("agentcfg has no download for this computer ({arch}). Build it from source.");
    }
    let url = format!("{REPO}/releases/download/v{version}/agentcfg-{arch}-linux");
    let action = format!("download agentcfg {version}");
    let checksum = curl(&["--max-time", "60"], &format!("{url}.sha256"), &action)?;
    let bytes = curl(&["--max-time", "600"], &url, &action)?;
    let checksum = String::from_utf8_lossy(&checksum);
    if checksum.split_whitespace().next() != Some(sha(&bytes).as_str()) {
        bail!("The download of agentcfg {version} doesn't match its checksum. Try again later.");
    }
    Ok(bytes)
}

/// Runs curl and returns its output. `--proto` also applies to redirects.
fn curl(args: &[&str], url: &str, action: &str) -> Result<Vec<u8>> {
    let output = Command::new("curl")
        .args(["--proto", "=https", "--fail", "--silent", "--location"])
        .args(["--connect-timeout", "20"])
        .args(args)
        .args(["--", url])
        .stdin(Stdio::null())
        .output()
        .context("Couldn't run curl. Install it and try again.")?;
    match output.status.code() {
        Some(0) => Ok(output.stdout),
        // This is the exit code for an HTTP error such as 404.
        Some(22) => bail!("Couldn't {action}, because GitHub returned an error. Try again later."),
        _ => bail!("Couldn't {action}. Check your connection and try again."),
    }
}

/// Says how to update a program that this command must not replace.
fn managed_elsewhere(exe: &Path) -> Option<String> {
    if crate::service::in_nix_store(exe) {
        return Some(
            "Nix manages this copy. Update the agentcfg input of your flake, and then rebuild."
                .into(),
        );
    }
    installed_by_cargo(exe).then(|| {
        format!("This copy comes from cargo. To update it, run: cargo install --git {REPO} --force")
    })
}

/// Returns whether the program is in `~/.cargo/bin` or in the `target` folder of a build.
fn installed_by_cargo(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else {
        return false;
    };
    let build = dir.ends_with("debug") || dir.ends_with("release");
    dir.ends_with(".cargo/bin") || build && dir.iter().any(|name| name == "target")
}

/// Puts the new program in place of the old one, after a check that it runs.
fn replace(exe: &Path, bytes: &[u8], version: Version) -> Result<()> {
    let temp = Temp::create(exe, bytes)?;
    let output = Command::new(&temp.0)
        .arg("--version")
        .stdin(Stdio::null())
        .output();
    let report = format!("Report it at {REPO}/issues.");
    match output {
        Ok(output) if output.status.success() => {
            let reported = String::from_utf8_lossy(&output.stdout);
            if reported.trim() != format!("agentcfg {version}") {
                bail!("The download of agentcfg {version} contains another version. {report}");
            }
        }
        _ => bail!("The download of agentcfg {version} doesn't run on this computer. {report}"),
    }
    // A running sync keeps using the old file, because a rename doesn't change it.
    fs::rename(&temp.0, exe).map_err(|e| cannot_write(exe, &e))
}

/// A file next to the program, which is deleted unless it was renamed.
struct Temp(PathBuf);

impl Temp {
    fn create(exe: &Path, bytes: &[u8]) -> Result<Temp> {
        let path = exe.with_file_name(format!(".agentcfg.update-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&path)
            .map_err(|e| cannot_write(exe, &e))?;
        let temp = Temp(path);
        file.write_all(bytes)
            .and_then(|()| file.set_permissions(Permissions::from_mode(0o755)))
            .and_then(|()| file.sync_all())
            .map_err(|e| cannot_write(exe, &e))?;
        Ok(temp)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn cannot_write(exe: &Path, error: &std::io::Error) -> anyhow::Error {
    let dir = exe.parent().unwrap_or(exe).display();
    if error.kind() == ErrorKind::PermissionDenied {
        let exe = exe.display();
        return anyhow!(
            "Couldn't write to {dir}, because you don't have permission. Run: sudo \"{exe}\" update"
        );
    }
    anyhow!("Couldn't write to {dir}: {error}. Fix this and try again.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_as_numbers() {
        let version = |text| Version::parse(text).unwrap();
        assert!(version("0.1.9") < version("0.1.10"));
        assert!(version("0.9.9") < version("0.10.0"));
        assert!(version("0.10.0") < version("1.0.0"));
        assert_eq!(version("0.1.10").to_string(), "0.1.10");
        assert!(Version::parse(env!("CARGO_PKG_VERSION")).is_some());
    }

    #[test]
    fn only_plain_versions_are_accepted() {
        for text in [
            "",
            "1",
            "0.1",
            "0.1.",
            "0..1",
            "0.1.2.3",
            "v0.1.2",
            "0.1.2-rc1",
            "0.1.+2",
            "0.1.-2",
            "0.1.02",
            " 0.1.2",
            "0.1.2\n",
            "0.1.2/../..",
            "0.1.2?x",
            "0.1.٢",
            "0.1.4294967296",
        ] {
            assert_eq!(Version::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn programs_from_cargo_are_recognized() {
        let cargo = |path| installed_by_cargo(Path::new(path));
        assert!(cargo("/home/u/.cargo/bin/agentcfg"));
        assert!(cargo("/src/agentcfg/target/debug/agentcfg"));
        assert!(cargo(
            "/src/target/x86_64-unknown-linux-musl/release/agentcfg"
        ));
        assert!(!cargo("/home/u/.local/bin/agentcfg"));
        assert!(!cargo("/srv/target/bin/agentcfg"));
        assert!(!cargo("/srv/release/agentcfg"));
    }

    #[test]
    fn nix_and_cargo_update_their_own_copies() {
        let advice = |path| managed_elsewhere(Path::new(path));
        assert!(
            advice("/nix/store/abc-agentcfg-0.3.0/bin/agentcfg")
                .unwrap()
                .contains("flake")
        );
        assert!(
            advice("/home/u/.cargo/bin/agentcfg")
                .unwrap()
                .contains("cargo install")
        );
        assert_eq!(advice("/home/u/.local/bin/agentcfg"), None);
    }

    #[test]
    fn write_errors_say_what_to_do() {
        let message = |kind: ErrorKind| {
            cannot_write(Path::new("/usr/bin/agentcfg"), &kind.into()).to_string()
        };
        assert_eq!(
            message(ErrorKind::PermissionDenied),
            "Couldn't write to /usr/bin, because you don't have permission. Run: sudo \"/usr/bin/agentcfg\" update"
        );
        assert_eq!(
            message(ErrorKind::StorageFull),
            "Couldn't write to /usr/bin: no storage space. Fix this and try again."
        );
    }
}
