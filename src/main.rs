mod apply;
mod config;
mod doc;
mod doctor;
mod git;
mod harness;
mod preview;
mod secrets;
mod service;
mod source;
mod update;
mod upload;

use anstream::{eprintln, print, println};
use anyhow::{Context, Result, bail};
use apply::{Outcome, State};
use clap::{Args, Parser, Subcommand};
use config::{Config, Homes, Paths, default_harnesses};
use git::Repo;
use harness::Plan;
use preview::{BOLD, DIM, Preview, RED, YELLOW, paint};
use secrets::Secrets;
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

/// Keep the global config of your coding agents in sync from a git repo
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Set up this machine, sync it, and turn on background sync
    Init(Init),
    /// Sync now
    Sync,
    /// Show what the next sync would change
    Diff,
    /// Show the last synced commit, warnings, and local edits
    Status,
    /// Find problems with git, background sync, and each harness
    Doctor,
    /// Turn on background sync, or update it after you change `interval`
    InstallService,
    /// Send changes on this machine to the config repo
    Upload,
    /// Update agentcfg to the newest release
    Update {
        /// Only show whether a newer version is available
        #[arg(long)]
        check: bool,
    },
}

#[derive(Args)]
struct Init {
    /// The git URL of your config repo
    remote: String,
    /// The config repo folder to add on top of common/, such as `server`
    #[arg(long)]
    profile: Option<String>,
    /// The branch to sync instead of the default one
    #[arg(long)]
    branch: Option<String>,
    /// The SSH key that can read the config repo
    #[arg(long)]
    ssh_key: Option<String>,
    /// Only sync commits signed by a key in this SSH allowed-signers file
    #[arg(long, value_name = "FILE")]
    allowed_signers: Option<String>,
    /// Apply the changes without asking
    #[arg(long, short)]
    yes: bool,
    /// Replace this machine's agentcfg settings
    #[arg(long)]
    force: bool,
    /// Leave background sync off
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
                "Installed background sync in {}",
                paths.show(&paths.units().join(service::TIMER))
            );
            Ok(true)
        }
        Command::Upload => upload::run(&paths),
        Command::Update { check } => update::run(check),
    });
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{} {e:#}", paint(RED, "Error:"));
            ExitCode::FAILURE
        }
    }
}

/// Makes sure that only one agentcfg process works on the files at a time.
fn lock(paths: &Paths) -> Result<std::fs::File> {
    std::fs::create_dir_all(paths.state_dir())?;
    let file = std::fs::File::create(paths.state_dir().join("lock"))?;
    file.lock()?;
    Ok(file)
}

fn init(paths: &Paths, args: Init) -> Result<bool> {
    if paths.config().exists() && !args.force {
        bail!(
            "This machine is already set up. Edit {} and run `agentcfg sync`, or add --force to start over.",
            paths.show(&paths.config())
        );
    }
    if !args.yes && !std::io::stdin().is_terminal() {
        bail!("Couldn't ask for confirmation. Add --yes to apply the changes without asking.");
    }
    // The timer runs in another folder, so relative paths have to be resolved now.
    let absolute = |path: String| -> Result<String> {
        let full =
            std::path::absolute(paths.expand(&path).unwrap_or_else(|_| path.clone().into()))?;
        if !full.exists() {
            bail!("Couldn't find {path}");
        }
        full.into_os_string()
            .into_string()
            .ok()
            .context("The path has characters that aren't valid text")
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
    let preview = Preview::new(paths, &secrets, &plan, &config.harnesses, &outcome);
    println!("{}", paint(BOLD, "agentcfg will change this machine"));
    let profile = config.profile.as_deref().unwrap_or("none");
    let about = format!("Commit {}  ·  Profile {profile}", &commit[..8]);
    println!("{}", paint(DIM, about));
    print!("{}", preview.summary());
    if args.yes {
        println!("\n{}", preview.totals());
    } else if !confirm(&preview)? {
        println!("Canceled.");
        return Ok(false);
    }

    // People edit this file, so each list gets one line and `homes` gets its own section.
    let mut document = toml_edit::ser::to_document(&config)?;
    if let Some(Ok(homes)) = document.remove("homes").map(toml_edit::Item::into_table) {
        document.insert("homes", toml_edit::Item::Table(homes));
    }
    let text = document.to_string();
    apply::write_atomic(&paths.config(), text.as_bytes(), 0o600)?;
    if !paths.secrets().exists() {
        let text = "# Values for ${NAME} in mcp.json, one NAME=value per line.\n";
        apply::write_atomic(&paths.secrets(), text.as_bytes(), 0o600)?;
    }
    let ok = finish(paths, &repo, &commit, &plan, &mut outcome, &mut state, None)?;
    drop(_lock);
    println!(
        "\nSynced commit {}. Settings are in {}.",
        &commit[..8],
        paths.show(&paths.config())
    );

    if !args.no_service {
        let managed = service::managed_by_nix(paths);
        let start = if managed {
            service::restart()
        } else {
            service::install(paths, &config)
        };
        start.context("Synced, but couldn't turn on background sync")?;
        service::run_once().context("Synced, but background sync failed")?;
        if managed {
            println!("Background sync is on. Your Nix config manages it.");
        } else {
            println!("Background sync runs every {}.", config.interval);
        }
        if service::lingering() == Some(false) {
            println!(
                "To keep it running after you log out, {}.",
                service::how_to_linger()
            );
        }
    }
    Ok(ok)
}

/// Asks whether to go on. The answer can also be to show every detail first.
fn confirm(preview: &Preview) -> Result<bool> {
    let key = |key: &str, rest: &str| format!("[{}]{rest}", paint(BOLD, key));
    let (yes, no, details) = (key("y", "es"), key("n", "o"), key("d", "etails"));
    loop {
        if preview.is_empty() {
            print!("\n{} Finish setup? {yes}  {no} ", preview.totals());
        } else {
            print!(
                "\n{} Apply these changes? {yes}  {no}  {details} ",
                preview.totals()
            );
        }
        std::io::stdout().flush()?;
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer)? == 0 {
            println!();
            return Ok(false);
        }
        match answer.trim().to_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "" | "n" | "no" => return Ok(false),
            "d" | "details" => print!("{}", preview.details()),
            _ => println!("Type y, n, or d."),
        }
    }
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
        println!("Up to date with commit {}", &commit[..8]);
    }
    print_changes(paths, &outcome);
    print_kept(&outcome);
    print_warnings(&plan.warnings);
    finish(paths, &repo, &commit, &plan, &mut outcome, state, error)
}

/// Returns the plan for the newest commit. If that commit can't be fetched or is broken, this
/// returns the plan for the last good commit and the reason, so that local files stay in place.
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
            .with_context(|| format!("Couldn't apply commit {}", &commit[..8]))?;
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
        eprintln!("{} {error}", paint(RED, "Error:"));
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
    println!("Commit {} {}", &commit[..8], repo.subject(&commit)?);
    if outcome.changes.is_empty() {
        println!("No changes");
    } else {
        let preview = Preview::new(paths, &secrets, &plan, &config.harnesses, &outcome);
        println!("{}\n{}", preview.details(), preview.totals());
    }
    print_kept(&outcome);
    print_warnings(&plan.warnings);
    for (path, problem) in &outcome.problems {
        eprintln!("{} {}: {problem}", paint(RED, "Error:"), paths.show(path));
    }
    if let Some(error) = &error {
        eprintln!("{} {error}", paint(RED, "Error:"));
    }
    Ok(error.is_none() && outcome.problems.is_empty())
}

fn status(paths: &Paths) -> Result<bool> {
    let config = Config::load(paths)?;
    let _lock = lock(paths)?;
    let state = State::load(paths)?;
    println!("Config repo      {}", git::hide_password(&config.remote));
    println!(
        "Profile          {}",
        config.profile.as_deref().unwrap_or("None")
    );
    let Some(commit) = &state.commit else {
        println!("Commit           Nothing synced yet. Run `agentcfg sync`.");
        return Ok(false);
    };
    let repo = Repo::open(&config, paths)?;
    // Another command may have been stopped halfway.
    repo.checkout(commit)?;
    let subject = repo.subject(commit).unwrap_or_default();
    println!("Commit           {} {subject}", &commit[..8]);
    println!(
        "Last sync        {}",
        state.last_sync.map_or("Never finished".into(), ago)
    );
    let timer = service::systemctl(&["is-active", service::TIMER]);
    println!(
        "Background sync  {}",
        if timer.is_ok() {
            "On".to_string()
        } else {
            format!("Off. {}", service::how_to_turn_on(paths))
        }
    );
    print_warnings(&state.warnings);
    if let Some(error) = &state.last_error {
        println!("{} {error}", paint(RED, "Error:"));
    }

    let secrets = Secrets::load(&paths.secrets())?;
    let outcome = apply::compare(&Plan::build(paths, &config, &secrets)?, &state);
    if !outcome.changes.is_empty() {
        println!("\nChanged on this machine. The next sync will:");
        print_changes(paths, &outcome);
    }
    if !outcome.kept.is_empty() {
        println!("\nEdited on this machine. Run `agentcfg upload` to share it:");
        for name in outcome.kept.iter().flat_map(|kept| kept.names(paths)) {
            println!("  {} {}", paint(YELLOW, "~"), preview::clean(&name));
        }
    }
    if !state.overwritten.is_empty() {
        println!("\nLocal edits that were replaced:");
        for edit in &state.overwritten {
            println!("  {} ({})", edit.what, ago(edit.time).to_lowercase());
        }
    }
    Ok(state.last_error.is_none())
}

fn print_changes(paths: &Paths, outcome: &Outcome) {
    for change in &outcome.changes {
        println!("  {}", preview::line(change, paths));
    }
}

fn print_kept(outcome: &Outcome) {
    if !outcome.kept.is_empty() {
        let edits = count(outcome.kept.len() as i64, "local edit");
        println!("Kept {edits}. To share with your other machines, run `agentcfg upload`.");
    }
}

fn print_warnings(warnings: &[String]) {
    for warning in warnings {
        println!("{} {warning}", paint(YELLOW, "Warning:"));
    }
}

/// Writes "1 hook" or "2 hooks".
fn count(number: i64, noun: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {noun}{plural}")
}

fn ago(time: i64) -> String {
    let seconds = (jiff::Timestamp::now().as_second() - time).max(0);
    match seconds {
        0..60 => "Just now".to_string(),
        60..3600 => format!("{} ago", count(seconds / 60, "minute")),
        3600..86400 => format!("{} ago", count(seconds / 3600, "hour")),
        _ => format!("{} ago", count(seconds / 86400, "day")),
    }
}
