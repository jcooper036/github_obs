use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::home::Home;
use crate::proc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoEntry {
    pub slug: String,
    pub path: PathBuf,
}

impl RepoEntry {
    pub fn name(&self) -> &str {
        short_name(&self.slug)
    }
}

pub fn short_name(slug: &str) -> &str {
    slug.rsplit('/').next().unwrap_or(slug)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub agent: String,
    pub review_command: String,
    pub logins: Vec<String>,
    pub poll_seconds: u64,
    pub full_refresh_seconds: u64,
    pub pane_poll_seconds: u64,
    pub min_poll_gap_seconds: u64,
    pub idle_after_seconds: u64,
    pub require_rex_frontmost: bool,
    pub rex_bundle_id: String,
    pub hourly_budget: u32,
    pub repos: Vec<RepoEntry>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            agent: "omp".to_string(),
            review_command: "nvim -c 'Octo pr edit {number} {slug}' -c 'Octo review'".to_string(),
            logins: Vec::new(),
            poll_seconds: 10,
            full_refresh_seconds: 60,
            pane_poll_seconds: 10,
            min_poll_gap_seconds: 3,
            idle_after_seconds: 300,
            require_rex_frontmost: true,
            rex_bundle_id: "com.superlogical.rex".to_string(),
            hourly_budget: 250,
            repos: Vec::new(),
        }
    }
}

impl Config {
    pub fn load(home: &Home) -> Result<Self> {
        let path = home.config_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn seed(home: &Home) -> Result<()> {
        if home.config_path().exists() {
            return Ok(());
        }
        Self::default().save(home)
    }

    pub fn save(&self, home: &Home) -> Result<()> {
        home.ensure()?;
        let path = home.config_path();
        let text = self.overrides()?;
        fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
    }

    fn overrides(&self) -> Result<String> {
        let mut table = toml::Table::try_from(self).context("serializing the config")?;
        let defaults =
            toml::Table::try_from(Self::default()).context("serializing the defaults")?;
        table.retain(|key, value| defaults.get(key) != Some(value));
        toml::to_string_pretty(&table).context("serializing the config")
    }

    pub fn repo(&self, slug: &str) -> Option<&RepoEntry> {
        self.repos
            .iter()
            .find(|repo| repo.slug.eq_ignore_ascii_case(slug))
    }

    pub fn repo_for_dir(&self, dir: &Path) -> Option<&RepoEntry> {
        self.repos.iter().find(|repo| dir.starts_with(&repo.path))
    }

    pub fn add(&mut self, entry: RepoEntry) {
        self.repos
            .retain(|repo| !repo.slug.eq_ignore_ascii_case(&entry.slug));
        self.repos.push(entry);
    }

    pub fn remove(&mut self, slug: &str) -> bool {
        let before = self.repos.len();
        self.repos
            .retain(|repo| !repo.slug.eq_ignore_ascii_case(slug));
        self.repos.len() != before
    }
}

pub fn parse_slug(remote_url: &str) -> Option<String> {
    let trimmed = remote_url.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let tail = trimmed
        .rsplit_once("github.com")
        .map(|(_, tail)| tail.trim_start_matches([':', '/']))?;
    let mut parts = tail.split('/');
    let owner = parts.next().filter(|part| !part.is_empty())?;
    let name = parts.next().filter(|part| !part.is_empty())?;
    match parts.next() {
        None => Some(format!("{owner}/{name}")),
        Some(_) => None,
    }
}

pub fn entry_for_dir(dir: &Path) -> Result<RepoEntry> {
    let common = proc::capture(
        "git",
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        Some(dir),
    )?;
    let Some(root) = Path::new(&common).parent() else {
        bail!("{common} has no parent directory");
    };
    let url = proc::capture("git", &["remote", "get-url", "origin"], Some(root))?;
    let Some(slug) = parse_slug(&url) else {
        bail!("origin {url} is not a GitHub repository");
    };
    Ok(RepoEntry {
        slug,
        path: root.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_from_remote_forms() {
        let expected = Some("acme/widgets".to_string());
        assert_eq!(parse_slug("git@github.com:acme/widgets.git"), expected);
        assert_eq!(parse_slug("https://github.com/acme/widgets"), expected);
        assert_eq!(
            parse_slug("ssh://git@github.com/acme/widgets.git/"),
            expected
        );
        assert_eq!(parse_slug("https://gitlab.com/acme/widgets.git"), None);
        assert_eq!(parse_slug("https://github.com/acme"), None);
    }

    #[test]
    fn saving_keeps_only_what_differs_from_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        let mut config = Config {
            poll_seconds: 30,
            require_rex_frontmost: false,
            idle_after_seconds: 0,
            ..Config::default()
        };
        config.add(RepoEntry {
            slug: "acme/widgets".to_string(),
            path: PathBuf::from("/src/widgets"),
        });
        config.save(&home).unwrap();

        let text = fs::read_to_string(home.config_path()).unwrap();
        assert!(text.contains("poll_seconds = 30"));
        assert!(text.contains("acme/widgets"));
        assert!(!text.contains("review_command"));
        assert!(!text.contains("agent"));

        let loaded = Config::load(&home).unwrap();
        assert_eq!(loaded.poll_seconds, 30);
        assert!(!loaded.require_rex_frontmost);
        assert_eq!(loaded.idle_after_seconds, 0);
        assert_eq!(loaded.review_command, Config::default().review_command);
        assert_eq!(loaded.repos, config.repos);
    }

    #[test]
    fn a_fresh_config_file_is_empty_so_defaults_follow_the_code() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::resolve(Some(dir.path().to_path_buf())).unwrap();
        Config::seed(&home).unwrap();
        assert_eq!(fs::read_to_string(home.config_path()).unwrap(), "");
    }

    #[test]
    fn worktree_dir_resolves_to_its_repo() {
        let mut config = Config::default();
        config.add(RepoEntry {
            slug: "acme/widgets".to_string(),
            path: PathBuf::from("/src/widgets"),
        });
        let inside = Path::new("/src/widgets/.worktrees/fix/src");
        assert_eq!(
            config.repo_for_dir(inside).map(RepoEntry::name),
            Some("widgets")
        );
        assert!(config.repo_for_dir(Path::new("/src/widgets-old")).is_none());
    }
}
