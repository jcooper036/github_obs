use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use uuid::Uuid;

use super::term::shell_quote;
use crate::home::Home;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Reused(String),
    Opened(String),
}

type Registry = BTreeMap<String, String>;

fn load(path: &Path) -> Result<Registry> {
    if !path.exists() {
        return Ok(Registry::new());
    }
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

fn save(path: &Path, registry: &Registry) -> Result<()> {
    let staging = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(registry).context("serializing the agent registry")?;
    fs::write(&staging, text).with_context(|| format!("writing {}", staging.display()))?;
    fs::rename(&staging, path).with_context(|| format!("replacing {}", path.display()))
}

pub fn ensure(
    path: &Path,
    key: &str,
    exists: impl Fn(&str) -> Result<bool>,
    open: impl FnOnce() -> Result<String>,
) -> Result<Outcome> {
    let mut registry = load(path)?;
    if let Some(block) = registry.get(key)
        && exists(block)?
    {
        return Ok(Outcome::Reused(block.clone()));
    }
    let block = open()?;
    registry.insert(key.to_string(), block.clone());
    save(path, &registry)?;
    Ok(Outcome::Opened(block))
}

pub fn write_prompt(home: &Home, prompt: &str) -> Result<PathBuf> {
    let path = home
        .prompts_dir()
        .join(format!("{}.md", Uuid::now_v7().simple()));
    fs::write(&path, prompt).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

pub fn command(agent: &str, prompt: &Path) -> Vec<String> {
    let line = format!("{agent} @{}", shell_quote(&prompt.to_string_lossy()));
    vec!["/bin/zsh".to_string(), "-lic".to_string(), line]
}

pub fn trunk_prompt(slug: &str, branch: &str, sha: &str) -> String {
    format!(
        "The newest commit on the default branch of {slug} has failing checks.\n\n\
         Repository: {slug}\n\
         Branch: {branch}\n\
         Failing commit: {sha}\n\n\
         List the workflow runs for that commit:\n\n    \
         gh run list -R {slug} --branch {branch} --commit {sha}\n\n\
         Read the failing steps of a run:\n\n    \
         gh run view <id> -R {slug} --log-failed\n\n\
         Find what fails and fix it. Do the work in a new git worktree on a new branch cut from \
         {branch}, not in this checkout, then push the branch and open a pull request against \
         {branch}.\n"
    )
}

pub fn fix_prompt(slug: &str, number: u64, branch: &str) -> String {
    format!(
        "Work on pull request #{number} in {slug} until nothing is left to do on it.\n\n\
         Repository: {slug}\n\
         Pull request: #{number}\n\
         Branch: {branch}\n\
         You are in the git worktree that has {branch} checked out.\n\n\
         Read the pull request, its reviews and its inline review comments first:\n\n    \
         gh pr view {number} -R {slug} --comments\n    \
         gh api repos/{slug}/pulls/{number}/reviews\n    \
         gh api repos/{slug}/pulls/{number}/comments\n    \
         gh pr checks {number} -R {slug}\n    \
         gh pr view {number} -R {slug} --json mergeable,mergeStateStatus,reviewDecision\n\n\
         Then do every one of these that applies and push to the pull request's branch \
         ({branch}):\n\n\
         - A review requested changes or left comments: make every change that was asked for. \
         The reviewer owns this repository and asked because they want it done. A requested \
         change that goes beyond the pull request's original scope is still part of this work; \
         do not decline it or defer it to another pull request.\n\
         - Checks are failing: fix what fails.\n\
         - It has merge conflicts: resolve them.\n\n\
         You were opened on this pull request to change it. Reporting its state without \
         changing anything is only right when no review asks for anything, every check passes \
         and it has no conflicts.\n"
    )
}

pub fn review_prompt(slug: &str, number: u64, branch: &str) -> String {
    format!(
        "Review pull request #{number} in {slug}.\n\n\
         Repository: {slug}\n\
         Pull request: #{number}\n\
         Branch: {branch}\n\
         You are in the git worktree that has {branch} checked out.\n\n\
         Read it:\n\n    \
         gh pr view {number} -R {slug} --comments\n    \
         gh pr diff {number} -R {slug}\n\n\
         Review the change, then post the review as a comment on the pull request:\n\n    \
         gh pr comment {number} -R {slug} --body-file <file>\n\n\
         Do not push commits and do not approve or merge.\n"
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn a_live_block_is_reused_and_a_dead_one_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agents.json");
        let opened = Cell::new(0);
        let open = |block: &'static str| {
            opened.set(opened.get() + 1);
            Ok(block.to_string())
        };

        let first = ensure(&path, "pr:acme/widgets#7", |_| Ok(true), || open("block:1")).unwrap();
        assert_eq!(first, Outcome::Opened("block:1".to_string()));

        let again = ensure(&path, "pr:acme/widgets#7", |_| Ok(true), || open("block:2")).unwrap();
        assert_eq!(again, Outcome::Reused("block:1".to_string()));
        assert_eq!(opened.get(), 1);

        let dead = ensure(
            &path,
            "pr:acme/widgets#7",
            |block| Ok(block != "block:1"),
            || open("block:3"),
        )
        .unwrap();
        assert_eq!(dead, Outcome::Opened("block:3".to_string()));

        let other = ensure(
            &path,
            "review:acme/widgets#7",
            |_| Ok(true),
            || open("block:4"),
        )
        .unwrap();
        assert_eq!(other, Outcome::Opened("block:4".to_string()));

        let stored = load(&path).unwrap();
        assert_eq!(stored["pr:acme/widgets#7"], "block:3");
        assert_eq!(stored["review:acme/widgets#7"], "block:4");
    }

    #[test]
    fn a_failed_open_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agents.json");
        let failed = ensure(
            &path,
            "trunk:acme/widgets",
            |_| Ok(true),
            || anyhow::bail!("no pane"),
        );
        assert!(failed.is_err());
        assert!(load(&path).unwrap().is_empty());
    }

    #[test]
    fn trunk_prompt_carries_the_facts() {
        let prompt = trunk_prompt("acme/widgets", "main", "abc123def");
        assert!(prompt.contains("Repository: acme/widgets"));
        assert!(prompt.contains("Failing commit: abc123def"));
        assert!(prompt.contains("gh run list -R acme/widgets --branch main --commit abc123def"));
        assert!(prompt.contains("gh run view <id> -R acme/widgets --log-failed"));
        assert!(prompt.contains("new git worktree"));
        assert!(prompt.contains("open a pull request"));
    }

    #[test]
    fn pull_request_prompts_carry_the_facts() {
        let fix = fix_prompt("acme/widgets", 42, "fix/login");
        assert!(fix.contains("acme/widgets"));
        assert!(fix.contains("gh pr view 42 -R acme/widgets"));
        assert!(fix.contains("gh api repos/acme/widgets/pulls/42/comments"));
        assert!(fix.contains("push to the pull request's branch (fix/login)"));
        assert!(fix.contains("make every change that was asked for"));
        assert!(
            fix.contains("beyond the pull request's original scope is still part of this work")
        );

        let review = review_prompt("acme/widgets", 42, "fix/login");
        assert!(review.contains("gh pr diff 42 -R acme/widgets"));
        assert!(review.contains("gh pr comment 42 -R acme/widgets"));
        assert!(review.contains("Branch: fix/login"));
    }

    #[test]
    fn the_agent_command_quotes_the_prompt_path() {
        let command = command("omp", Path::new("/tmp/git tools/prompts/a.md"));
        assert_eq!(command[..2], ["/bin/zsh", "-lic"]);
        assert_eq!(command[2], "omp @'/tmp/git tools/prompts/a.md'");
    }
}
