use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::cli::{AddArgs, Cli, Command};
use crate::config::{self, Config, RepoEntry};
use crate::github::Client;
use crate::home::Home;
use crate::state::State;
use crate::{actions, bar, poller, proc, rexctl, rexd};

const SOURCE_DIR: &str = env!("CARGO_MANIFEST_DIR");

pub fn run(cli: Cli) -> Result<()> {
    if matches!(cli.command, Command::Update) {
        return update();
    }
    let home = Home::resolve(cli.home)?;
    home.ensure()?;
    Config::seed(&home)?;
    match cli.command {
        Command::Update => unreachable!("handled before the state directory is opened"),
        Command::Add(args) => add(&home, args),
        Command::Rm(args) => rm(&home, &args.slug),
        Command::List => list(&home),
        Command::Status(args) => poller::status(&home, args.json),
        Command::Stack { repo, command } => {
            actions::integration::stack(&home, &repository(repo)?, &command)
        }
        Command::Queue { repo, command } => {
            actions::integration::queue(&home, &repository(repo)?, &command)
        }
        Command::Poll(args) => poller::run(&home, args.once),
        Command::Bar => bar::run(&home),
        Command::Rexd => rexd::run(&home),
        Command::Attach(args) => rexd::attach(&args),
        Command::Focus(args) => rexd::focus(&args),
        Command::Popup(args) => actions::popup(&home, args.popup),
        Command::Doctor => doctor(&home),
    }
}

fn repository(repo: Option<String>) -> Result<String> {
    match repo {
        Some(slug) => Ok(slug),
        None => Ok(config::entry_for_dir(&env::current_dir()?)?.slug),
    }
}

fn check(label: &str, outcome: Result<String>) -> bool {
    match outcome {
        Ok(detail) => {
            println!("ok    {label}: {detail}");
            true
        }
        Err(err) => {
            println!("FAIL  {label}: {err:#}");
            false
        }
    }
}

fn config_summary(home: &Home) -> Result<String> {
    let config = Config::load(home)?;
    Ok(format!(
        "{} repositories in {}",
        config.repos.len(),
        home.config_path().display()
    ))
}

fn rex_summary() -> Result<String> {
    let who = rexctl::whoami()?;
    Ok(match who.session_id {
        Some(session) => format!("server answered, this pane is in {session}"),
        None => "server answered, not running in a pane".to_string(),
    })
}

fn state_summary(home: &Home) -> Result<String> {
    let state = State::load(&home.state_path())?
        .context("no state yet; open a bar or run `git-obs poll --once`")?;
    let usage = &state.usage;
    Ok(format!(
        "checked {}s ago, graphql {}/{} and rest {}/{} in the last hour",
        (Utc::now() - state.checked_at).num_seconds(),
        usage.graphql_points_last_hour,
        usage.hourly_budget,
        usage.rest_requests_last_hour,
        usage.hourly_budget
    ))
}

fn doctor(home: &Home) -> Result<()> {
    let github = Client::connect().map(|_| "token accepted by /rate_limit".to_string());
    let passed = [
        check("config", config_summary(home)),
        check("github", github),
        check("rex", rex_summary()),
        check("state", state_summary(home)),
    ];
    let failed = passed.iter().filter(|ok| !**ok).count();
    if failed > 0 {
        bail!("{failed} of {} checks failed", passed.len());
    }
    Ok(())
}

fn uncloned_entry(slug: String, dir: Option<PathBuf>) -> Result<RepoEntry> {
    if config::parse_slug(&format!("github.com/{slug}")).as_deref() != Some(slug.as_str()) {
        bail!("{slug} is not OWNER/NAME");
    }
    let path = match dir {
        Some(dir) => dir,
        None => dirs::home_dir()
            .context("finding the home directory")?
            .join(config::short_name(&slug)),
    };
    Ok(RepoEntry { slug, path })
}

fn cloned_entry(dir: Option<PathBuf>) -> Result<RepoEntry> {
    let dir = match dir {
        Some(dir) => dir,
        None => env::current_dir().context("reading the current directory")?,
    };
    let dir = fs::canonicalize(&dir).with_context(|| format!("resolving {}", dir.display()))?;
    config::entry_for_dir(&dir)
}

fn add(home: &Home, args: AddArgs) -> Result<()> {
    let entry = match args.slug {
        Some(slug) => uncloned_entry(slug, args.dir)?,
        None => cloned_entry(args.dir)?,
    };
    let mut config = Config::load(home)?;
    println!("tracking {} at {}", entry.slug, entry.path.display());
    config.add(entry);
    config.save(home)?;
    home.touch(&home.refresh_path())
}

fn rm(home: &Home, slug: &str) -> Result<()> {
    let mut config = Config::load(home)?;
    if !config.remove(slug) {
        bail!("{slug} is not tracked; see `git-obs list`");
    }
    config.save(home)?;
    println!("stopped tracking {slug}");
    home.touch(&home.refresh_path())
}

fn list(home: &Home) -> Result<()> {
    for repo in Config::load(home)?.repos {
        println!("{}\t{}", repo.slug, repo.path.display());
    }
    Ok(())
}

fn update() -> Result<()> {
    let dir = Path::new(SOURCE_DIR);
    if !dir.join("Cargo.toml").exists() {
        bail!(
            "source directory {} no longer exists; run `cargo install --path <checkout>/git-obs`",
            dir.display()
        );
    }
    let status = Process::new("cargo")
        .args(["install", "--path", ".", "--locked"])
        .current_dir(dir)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .context("running cargo")?;
    if !status.success() {
        bail!("cargo install exited with {status}");
    }
    let branch = proc::capture("git", &["branch", "--show-current"], Some(dir))?;
    let commit = proc::capture("git", &["rev-parse", "--short", "HEAD"], Some(dir))?;
    println!("installed {branch}@{commit} from {}", dir.display());
    Ok(())
}
