//! Runs `agentcfg update` on a copy of the real binary, with a fake `curl` that serves releases
//! from a folder. The program needs no test setting for this, so nothing can redirect a real one.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard};
use tempfile::TempDir;

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const NEWER: &str = "999.0.10";

/// Prints the page of the newest release, or a file of a release. It fails like curl if there is
/// no such file, and refuses to run without the option that forbids plain HTTP.
const CURL: &str = r#"#!/bin/sh
fake=$(dirname "$0")
case " $* " in *" --proto =https "*) ;; *) exit 99 ;; esac
for url; do :; done
echo "$url" >> "$fake/log"
[ ! -e "$fake/offline" ] || exit 6
case "$url" in
  https://github.com/JuanDelPueblo/agentcfg/releases/latest) cat "$fake/latest" ;;
  https://github.com/JuanDelPueblo/agentcfg/releases/download/*)
    cat "$fake/${url#*/download/}" 2>/dev/null || exit 22 ;;
  *) exit 99 ;;
esac
"#;

/// Linux refuses to start a program while any process has it open for writing. A test that starts
/// a process can briefly hold such a file of another test, so the tests take turns.
static TURN: Mutex<()> = Mutex::new(());

struct Computer {
    dir: TempDir,
    _turn: MutexGuard<'static, ()>,
}

impl Computer {
    /// Installs the program in `bin`, and publishes a release that reports its own version.
    fn new(newest: &str) -> Computer {
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let computer = Computer {
            dir: TempDir::new().unwrap(),
            _turn: turn,
        };
        for dir in ["home", "bin", "fake"] {
            fs::create_dir(computer.path(dir)).unwrap();
        }
        computer.install("bin");
        computer.script("fake/curl", CURL);
        computer.latest(&format!(
            "https://github.com/JuanDelPueblo/agentcfg/releases/tag/v{newest}"
        ));
        computer.publish(newest, &program(newest));
        computer
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
    fn script(&self, rel: &str, text: &str) {
        fs::write(self.path(rel), text).unwrap();
        fs::set_permissions(self.path(rel), fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn install(&self, dir: &str) {
        fs::create_dir_all(self.path(dir)).unwrap();
        let exe = self.path(dir).join("agentcfg");
        fs::copy(env!("CARGO_BIN_EXE_agentcfg"), exe).unwrap();
    }
    fn latest(&self, url: &str) {
        fs::write(self.path("fake/latest"), url).unwrap();
    }
    fn asset(&self, version: &str) -> PathBuf {
        let name = format!("agentcfg-{}-linux", std::env::consts::ARCH);
        self.path("fake").join(format!("v{version}")).join(name)
    }
    fn publish(&self, version: &str, text: &str) {
        let asset = self.asset(version);
        fs::create_dir_all(asset.parent().unwrap()).unwrap();
        fs::write(&asset, text).unwrap();
        let sum = Command::new("sha256sum")
            .arg(asset.file_name().unwrap())
            .current_dir(asset.parent().unwrap())
            .output()
            .unwrap();
        assert!(sum.status.success());
        fs::write(asset.with_extension("sha256"), sum.stdout).unwrap();
    }

    fn command(&self, exe: &str, args: &[&str]) -> Command {
        let path = format!(
            "{}:{}",
            self.path("fake").display(),
            std::env::var("PATH").unwrap()
        );
        let mut command = Command::new(self.path(exe));
        command
            .arg("update")
            .args(args)
            .env("HOME", self.path("home"))
            .env("PATH", path);
        for name in [
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "OPENCODE_CONFIG_DIR",
            "XDG_CONFIG_HOME",
        ] {
            command.env_remove(name);
        }
        command
    }
    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        let output = self.command("bin/agentcfg", args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        text(&output)
    }
    /// Checks that the command fails, and that the folder of the program stays as it was.
    #[track_caller]
    fn fails(&self, mut command: Command) -> String {
        let exe = PathBuf::from(command.get_program());
        let output = command.output().unwrap();
        assert!(!output.status.success(), "{output:?}");
        self.is_old(&exe);
        text(&output)
    }
    #[track_caller]
    fn update_fails(&self) -> String {
        self.fails(self.command("bin/agentcfg", &[]))
    }
    #[track_caller]
    fn is_old(&self, exe: &Path) {
        assert!(fs::read(exe).unwrap() == fs::read(env!("CARGO_BIN_EXE_agentcfg")).unwrap());
        assert_eq!(names(exe.parent().unwrap()), ["agentcfg"]);
    }
    fn requests(&self) -> String {
        fs::read_to_string(self.path("fake/log")).unwrap()
    }
}

/// The text of a program that reports this version.
fn program(version: &str) -> String {
    format!("#!/bin/sh\n[ \"$*\" = --version ] && echo 'agentcfg {version}'\n")
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

fn names(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn installs_a_newer_version() {
    let computer = Computer::new(NEWER);
    assert_eq!(
        computer.ok(&["--check"]),
        format!(
            "agentcfg {NEWER} is available. You have {CURRENT}. Run `agentcfg update` to install it.\n"
        )
    );
    computer.is_old(&computer.path("bin/agentcfg"));

    assert_eq!(
        computer.ok(&[]),
        format!("Updated agentcfg from {CURRENT} to {NEWER}\n")
    );
    let exe = computer.path("bin/agentcfg");
    assert_eq!(fs::read_to_string(&exe).unwrap(), program(NEWER));
    assert_eq!(fs::metadata(&exe).unwrap().mode() & 0o7777, 0o755);
    assert_eq!(names(&computer.path("bin")), ["agentcfg"]);
    assert_eq!(names(&computer.path("home")), [""; 0]);
}

#[test]
fn keeps_the_same_or_a_newer_program() {
    for (newest, message) in [
        (
            CURRENT,
            format!("agentcfg {CURRENT} is the newest version\n"),
        ),
        (
            "0.0.1",
            format!("agentcfg {CURRENT} is newer than the newest release, 0.0.1\n"),
        ),
    ] {
        let computer = Computer::new(newest);
        assert_eq!(computer.ok(&[]), message);
        assert_eq!(computer.ok(&["--check"]), message);
        computer.is_old(&computer.path("bin/agentcfg"));
        assert!(!computer.requests().contains("/download/"));
    }
}

#[test]
fn a_symlinked_program_is_replaced_at_its_real_place() {
    let computer = Computer::new(NEWER);
    fs::create_dir(computer.path("links")).unwrap();
    symlink("../bin/agentcfg", computer.path("links/agentcfg")).unwrap();
    let output = computer.command("links/agentcfg", &[]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_link(computer.path("links/agentcfg")).unwrap(),
        Path::new("../bin/agentcfg")
    );
    let new = fs::read_to_string(computer.path("bin/agentcfg")).unwrap();
    assert_eq!(new, program(NEWER));
    assert_eq!(names(&computer.path("bin")), ["agentcfg"]);
    assert_eq!(names(&computer.path("links")), ["agentcfg"]);
}

#[test]
fn a_bad_download_changes_nothing() {
    let computer = Computer::new(NEWER);
    fs::write(computer.asset(NEWER), "damaged").unwrap();
    let message = computer.update_fails();
    assert!(message.contains("doesn't match its checksum"), "{message}");

    computer.publish(NEWER, &program("999.0.9"));
    let message = computer.update_fails();
    assert!(message.contains("contains another version"), "{message}");

    computer.publish(NEWER, "#!/bin/sh\nexit 1\n");
    let message = computer.update_fails();
    assert!(message.contains("doesn't run"), "{message}");

    fs::remove_file(computer.asset(NEWER)).unwrap();
    assert_eq!(
        computer.update_fails(),
        format!(
            "Error: Couldn't download agentcfg {NEWER}, because GitHub returned an error. Try again later.\n"
        )
    );
}

#[test]
fn a_failed_check_changes_nothing() {
    let computer = Computer::new(NEWER);
    for page in [
        "https://github.com/JuanDelPueblo/agentcfg/releases",
        "https://github.com/JuanDelPueblo/agentcfg/releases/tag/v999.0.10-rc1",
        "https://github.com/JuanDelPueblo/agentcfg/releases/tag/v999.0/../1",
    ] {
        computer.latest(page);
        let message = computer.update_fails();
        assert!(message.contains("an unexpected page"), "{message}");
    }

    fs::write(computer.path("fake/offline"), "").unwrap();
    let message = "Error: Couldn't check for a new version. Check your connection and try again.\n";
    assert_eq!(computer.update_fails(), message);
    let check = computer.command("bin/agentcfg", &["--check"]);
    assert_eq!(computer.fails(check), message);

    let mut without_curl = computer.command("bin/agentcfg", &[]);
    without_curl.env("PATH", computer.path("home"));
    let message = computer.fails(without_curl);
    assert!(
        message.contains("Couldn't run curl. Install it"),
        "{message}"
    );
}

#[test]
fn a_program_from_cargo_is_left_to_cargo() {
    let computer = Computer::new(NEWER);
    for dir in ["home/.cargo/bin", "target/debug"] {
        computer.install(dir);
        let message = computer.fails(computer.command(&format!("{dir}/agentcfg"), &[]));
        let fix = "cargo install --git https://github.com/JuanDelPueblo/agentcfg --force";
        assert!(message.contains(fix), "{message}");
    }
    assert!(!computer.requests().contains("/download/"));
}

#[test]
fn a_folder_that_is_not_writable_stops_the_update_before_the_download() {
    let computer = Computer::new(NEWER);
    let bin = computer.path("bin");
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(&bin, 0o555);
    let mut command = computer.command("bin/agentcfg", &[]);
    if fs::metadata(&bin).unwrap().uid() == 0 {
        // Permissions don't stop root, so this runs the program as the user `nobody`.
        mode(computer.dir.path(), 0o755);
        mode(&computer.path("fake"), 0o777);
        command.uid(65534).gid(65534);
    }
    let message = computer.fails(command);
    mode(&bin, 0o755);
    let exe = fs::canonicalize(bin.join("agentcfg")).unwrap();
    let fix = format!("Run: sudo \"{}\" update", exe.display());
    assert!(message.contains(&fix), "{message}");
    assert!(!computer.requests().contains("/download/"));
}
