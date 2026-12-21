mod apply;
mod config;
mod doc;
mod doctor;
mod git;
mod harness;
mod secrets;
mod service;
mod source;

use anyhow::{Context, Result, bail};
use apply::{Outcome, State};
use clap::{Args, Parser, Subcommand};
use config::{Config, Homes, Paths, default_harnesses};
use git::Repo;
use harness::Plan;
use secrets::Secrets;
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

/// Sync global config for coding agents from a git repo.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set up this machine: preview, first sync, then a systemd user timer
    Init(Init),
    /// Fetch the config repo and apply it now
    Sync,
    /// Show what the next sync would change
    Diff,
    /// Show the synced commit, warnings and local edits
    Status,
    /// Check git access, the timer and the harnesses
    Doctor,
    /// Install the systemd timer again, after changing `interval` or moving the binary
    InstallService,
}

#[derive(Args)]
struct Init {
    /// Git URL of your config repo
    remote: String,
    /// Folder of the config repo to layer on top of common/, such as `server`
    #[arg(long)]
    profile: Option<String>,
    /// Branch to follow instead of the default one
    #[arg(long)]
    branch: Option<String>,
    /// Private key for the git remote, such as a read-only deploy key
    #[arg(long)]
    ssh_key: Option<String>,
    /// Refuse commits that are not signed by a key in this SSH allowed-signers file
    #[arg(long, value_name = "FILE")]
    allowed_signers: Option<String>,
    /// Do not ask before writing
    #[arg(long, short)]
    yes: bool,
    /// Replace the settings of an earlier init
    #[arg(long)]
    force: bool,
    /// Do not install the systemd timer
    #[arg(long)]
    no_service: bool,
}

fn main() -> ExitCode {
    let result = Paths::from_env().and_then(|paths| match Cli::parse().command {
        Command::Init(args) => init(&paths, args),
        Command::Sync => sync(&paths),
        Command::Diff => diff(&paths),
        Command::Status => status(&paths),
        Command::Doctor => doctor::run(&paths),
        Command::InstallService => {
            service::install(&paths, &Config::load(&paths)?)?;
            println!(
                "installed {}",
                paths.show(&paths.units().join(service::TIMER))
            );
            Ok(true)
        }
    });
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Only one agentcfg works on the files at a time.
fn lock(paths: &Paths) -> Result<std::fs::File> {
    std::fs::create_dir_all(paths.state_dir())?;
    let file = std::fs::File::create(paths.state_dir().join("lock"))?;
    file.lock()?;
    Ok(file)
}

fn init(paths: &Paths, args: Init) -> Result<bool> {
    if paths.config().exists() && !args.force {
        bail!(
            "already set up: edit {} and run `agentcfg sync`, or pass --force",
            paths.show(&paths.config())
        );
    }
    if !args.yes && !std::io::stdin().is_terminal() {
        bail!("cannot ask for confirmation here: pass --yes");
    }
    // The timer runs in another folder, so relative paths have to be resolved now.
    let absolute = |path: String| -> Result<String> {
        let full =
            std::path::absolute(paths.expand(&path).unwrap_or_else(|_| path.clone().into()))?;
        if !full.exists() {
            bail!("{path} does not exist");
        }
        full.into_os_string()
            .into_string()
            .ok()
            .context("path is not UTF-8")
    };
    let remote = if std::path::Path::new(&args.remote).is_dir() {
        absolute(args.remote)?
    } else {
        args.remote
    };
    let config = Config {
        remote,
        branch: args.branch,
        profile: args.profile,
        interval: "5min".into(),
        ssh_key: args.ssh_key.map(&absolute).transpose()?,
        require_signed: args.allowed_signers.is_some(),
        allowed_signers: args.allowed_signers.map(&absolute).transpose()?,
        harnesses: default_harnesses(),
        homes: Homes::from_env(),
    };
    config.validate(paths)?;

    let _lock = lock(paths)?;
    let mut state = State::load(paths)?;
    let secrets = Secrets::load(&paths.secrets())?;
    let repo = Repo::open(&config, paths)?;
    let commit = repo.fetch()?;
    repo.checkout(&commit)?;
    let plan = Plan::build(paths, &config, &secrets)?;
    let mut outcome = apply::compare(&plan, &state);
    print_changes(paths, &secrets, &outcome, true);
    print_warnings(&plan.warnings);
    if !args.yes {
        print!("\nApply this? [y/N] ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!("Nothing written.");
            return Ok(false);
        }
    }

    let text = toml_edit::ser::to_string_pretty(&config)?;
    apply::write_atomic(&paths.config(), text.as_bytes(), 0o600)?;
    if !paths.secrets().exists() {
        let text = "# Values for ${NAME} in mcp.json, one NAME=value per line.\n";
        apply::write_atomic(&paths.secrets(), text.as_bytes(), 0o600)?;
    }
    let ok = finish(paths, &repo, &commit, &plan, &mut outcome, &mut state, None)?;
    drop(_lock);
    println!(
        "\nSynced {}. Settings: {}",
        &commit[..8],
        paths.show(&paths.config())
    );

    if !args.no_service {
        service::install(paths, &config).context("synced, but the timer was not installed")?;
        service::run_once().context("synced, but a sync under systemd fails")?;
        println!("Polling every {}.", config.interval);
        if service::lingering() == Some(false) {
            println!(
                "On a server, keep it running after logout: sudo loginctl enable-linger \"$(id -un)\""
            );
        }
    }
    Ok(ok)
}

fn sync(paths: &Paths) -> Result<bool> {
    let config = Config::load(paths)?;
    let _lock = lock(paths)?;
    let mut state = State::load(paths)?;
    let result = sync_locked(paths, &config, &mut state);
    if let Err(e) = &result {
        state.last_error = Some(format!("{e:#}"));
        state.save(paths)?;
    }
    result
}

fn sync_locked(paths: &Paths, config: &Config, state: &mut State) -> Result<bool> {
    let secrets = Secrets::load(&paths.secrets())?;
    let repo = Repo::open(config, paths)?;
    let (commit, plan, error) = newest_usable(paths, config, &secrets, &repo, state)?;
    let mut outcome = apply::compare(&plan, state);
    if outcome.changes.is_empty() && error.is_none() {
        println!("up to date at {}", &commit[..8]);
    }
    print_changes(paths, &secrets, &outcome, false);
    print_warnings(&plan.warnings);
    finish(paths, &repo, &commit, &plan, &mut outcome, state, error)
}

/// The plan for the newest commit. If that one is unreachable or broken, the plan for the last
/// good commit and the reason, so that local files stay in place.
fn newest_usable(
    paths: &Paths,
    config: &Config,
    secrets: &Secrets,
    repo: &Repo,
    state: &State,
) -> Result<(String, Plan, Option<String>)> {
    let newest = repo.fetch().and_then(|commit| {
        repo.checkout(&commit)?;
        let plan = Plan::build(paths, config, secrets)
            .with_context(|| format!("commit {} is not usable", &commit[..8]))?;
        Ok((commit, plan))
    });
    match (newest, &state.commit) {
        (Ok((commit, plan)), _) => Ok((commit, plan, None)),
        (Err(e), None) => Err(e),
        (Err(e), Some(good)) => {
            let old = repo
                .checkout(good)
                .and_then(|()| Plan::build(paths, config, secrets));
            match old {
                Ok(plan) => Ok((good.clone(), plan, Some(format!("{e:#}")))),
                Err(_) => Err(e),
            }
        }
    }
}

fn finish(
    paths: &Paths,
    repo: &Repo,
    commit: &str,
    plan: &Plan,
    outcome: &mut Outcome,
    state: &mut State,
    error: Option<String>,
) -> Result<bool> {
    apply::apply(paths, plan, outcome, state);
    let mut errors: Vec<String> = error.into_iter().collect();
    for (path, problem) in &outcome.problems {
        errors.push(format!("{}: {problem}", paths.show(path)));
    }
    for error in &errors {
        eprintln!("error: {error}");
    }
    state.commit = Some(commit.to_string());
    state.warnings = plan.warnings.clone();
    state.last_error = (!errors.is_empty()).then(|| errors.join("; "));
    if errors.is_empty() {
        state.last_sync = Some(jiff::Timestamp::now().as_second());
    }
    state.save(paths)?;
    repo.mark_good(commit)?;
    Ok(errors.is_empty())
}

fn diff(paths: &Paths) -> Result<bool> {
    let config = Config::load(paths)?;
    let _lock = lock(paths)?;
    let state = State::load(paths)?;
    let secrets = Secrets::load(&paths.secrets())?;
    let repo = Repo::open(&config, paths)?;
    let (commit, plan, error) = newest_usable(paths, &config, &secrets, &repo, &state)?;
    let outcome = apply::compare(&plan, &state);
    if let Some(good) = &state.commit {
        repo.checkout(good)?; // `status` reads the last applied commit
    }
    println!("{} {}", &commit[..8], repo.subject(&commit)?);
    if outcome.changes.is_empty() {
        println!("nothing to change");
    }
    print_changes(paths, &secrets, &outcome, true);
    print_warnings(&plan.warnings);
    for (path, problem) in &outcome.problems {
        eprintln!("error: {}: {problem}", paths.show(path));
    }
    if let Some(error) = &error {
        eprintln!("error: {error}");
    }
    Ok(error.is_none() && outcome.problems.is_empty())
}

fn status(paths: &Paths) -> Result<bool> {
    let config = Config::load(paths)?;
    let _lock = lock(paths)?;
    let state = State::load(paths)?;
    println!("remote   {}", git::hide_password(&config.remote));
    println!("profile  {}", config.profile.as_deref().unwrap_or("(none)"));
    let Some(commit) = &state.commit else {
        println!("commit   nothing synced yet");
        return Ok(false);
    };
    let repo = Repo::open(&config, paths)?;
    let subject = repo.subject(commit).unwrap_or_default();
    println!("commit   {} {subject}", &commit[..8]);
    println!(
        "synced   {}",
        state.last_sync.map_or("never without errors".into(), ago)
    );
    let timer = service::systemctl(&["is-active", service::TIMER]);
    println!(
        "timer    {}",
        if timer.is_ok() {
            "running"
        } else {
            "not running"
        }
    );
    print_warnings(&state.warnings);
    if let Some(error) = &state.last_error {
        println!("error: {error}");
    }

    let secrets = Secrets::load(&paths.secrets())?;
    let outcome = apply::compare(&Plan::build(paths, &config, &secrets)?, &state);
    if !outcome.changes.is_empty() {
        println!("\nChanged locally, the next sync will:");
        print_changes(paths, &secrets, &outcome, false);
    }
    if !state.overwritten.is_empty() {
        println!("\nLocal edits replaced so far:");
        for edit in &state.overwritten {
            println!("  {} ({})", edit.what, ago(edit.time));
        }
    }
    Ok(state.last_error.is_none())
}

fn print_changes(paths: &Paths, secrets: &Secrets, outcome: &Outcome, details: bool) {
    for change in &outcome.changes {
        println!("  {}", change.summary(paths));
        if details {
            print!("{}", change.details(secrets));
        }
    }
}

fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        println!("warning: {warning}");
    }
}

fn ago(time: i64) -> String {
    let seconds = (jiff::Timestamp::now().as_second() - time).max(0);
    match seconds {
        0..60 => format!("{seconds}s ago"),
        60..3600 => format!("{}min ago", seconds / 60),
        3600..86400 => format!("{}h ago", seconds / 3600),
        _ => format!("{} days ago", seconds / 86400),
    }
}
