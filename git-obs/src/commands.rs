use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use anyhow::{Context, Result, bail};

use crate::cli::{AddArgs, Cli, Command};
use crate::config::{self, Config, RepoEntry};
use crate::home::Home;
use crate::{actions, bar, poller, proc, rexd};

const SOURCE_DIR: &str = env!("CARGO_MANIFEST_DIR");

pub fn run(cli: Cli) -> Result<()> {
    if matches!(cli.command, Command::Update) {
        return update();
    }
    let home = Home::resolve(cli.home)?;
    home.ensure()?;
    match cli.command {
        Command::Update => unreachable!("handled before the state directory is opened"),
        Command::Add(args) => add(&home, args),
        Command::Rm(args) => rm(&home, &args.slug),
        Command::List => list(&home),
        Command::Status(args) => poller::status(&home, args.json),
        Command::Poll(args) => poller::run(&home, args.once),
        Command::Bar => bar::run(&home),
        Command::Rexd => rexd::run(&home),
        Command::Attach => rexd::attach(),
        Command::Focus => rexd::focus(),
        Command::Popup(args) => actions::popup(&home, args.popup),
        Command::Doctor => bail!("doctor not built yet"),
    }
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
            "source directory {} no longer exists; run `cargo install --path <checkout>/gh-tools/git-obs`",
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
