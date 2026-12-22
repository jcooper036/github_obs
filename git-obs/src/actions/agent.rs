use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use uuid::Uuid;

use super::term::shell_quote;
use crate::home::Home;
use crate::state::{Mergeable, Pr, Review, Rollup};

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

pub fn alias(
    path: &Path,
    keys: &[String],
    block: &str,
    exists: impl Fn(&str) -> Result<bool>,
) -> Result<()> {
    let mut registry = load(path)?;
    for key in keys {
        let taken = match registry.get(key) {
            Some(current) if current != block => exists(current)?,
            _ => false,
        };
        if !taken {
            registry.insert(key.clone(), block.to_string());
        }
    }
    save(path, &registry)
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

const WORK_RULES: &str = "- A review requested changes or left comments: make every change that \
     was asked for. The reviewer owns this repository and asked because they want it done. A \
     requested change that goes beyond the pull request's original scope is still part of this \
     work; do not decline it or defer it to another pull request.\n\
     - Checks are failing: fix what fails.\n\
     - Resolve conflicts against the actual base. For dependent branches, work bottom-up, keep \
     history linear and recheck the layers above. Do not merge the base into a stack. Run the \
     tests for what you touched. Do not approve, enqueue, enable auto-merge or merge a PR.\n";

const CONFLICT_CHECK: &str = "GitHub computes `mergeable` lazily and it is often stale right \
     after the base branch moves, so do not rely on it. Check for conflicts yourself, where \
     <base> is the pull request's baseRefName:\n\n    \
     git fetch origin\n    \
     git merge-tree --write-tree --name-only HEAD origin/<base>\n\n\
     A non-zero exit lists the conflicted files.\n";

pub fn seen(pr: &Pr) -> String {
    let merge = match pr.mergeable {
        Mergeable::Conflicting => "merge conflicts",
        Mergeable::Mergeable => "no merge conflicts",
        Mergeable::Unknown => "merge state not computed",
    };
    let checks = match pr.rollup {
        Rollup::Failure => "checks failing",
        Rollup::Pending => "checks running",
        Rollup::Success => "checks passing",
        Rollup::None => "no checks",
    };
    let review = match pr.review {
        Review::ChangesRequested => "changes requested",
        Review::Approved => "approved",
        Review::Required => "review required",
        Review::None => "no review decision",
    };
    let facts = [
        Some(merge),
        Some(checks),
        Some(review),
        pr.is_draft.then_some("draft"),
    ];
    let mut text = facts.into_iter().flatten().collect::<Vec<_>>().join(", ");
    let info = &pr.integration;
    if !info.base_ref.is_empty() {
        text.push_str(&format!(", targets {}", info.base_ref));
    }
    if let (Some(stack), Some(position)) = (&info.stack, info.stack_position) {
        text.push_str(&format!(
            ", stack {} {position}/{} onto {}",
            stack.number, stack.size, stack.base_ref
        ));
    }
    if let Some(q) = &info.merge_queue_entry {
        text.push_str(&format!(", GitHub queue {} {}", q.position, q.state));
    } else if info.auto_merge_enabled_at.is_some() {
        text.push_str(", auto-merge enabled");
    }
    text
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub number: u64,
    pub branch: String,
    pub seen: String,
    pub worktree: PathBuf,
}

impl Member {
    pub fn new(pr: &Pr, worktree: PathBuf) -> Self {
        Self {
            number: pr.number,
            branch: pr.head_ref.clone(),
            seen: seen(pr),
            worktree,
        }
    }
}

fn member_list(members: &[Member]) -> String {
    let line = |member: &Member| {
        format!(
            "- #{}  branch {}  worktree {}  state when opened: {}\n",
            member.number,
            member.branch,
            member.worktree.display(),
            member.seen
        )
    };
    members.iter().map(line).collect()
}

pub fn fix_prompt(slug: &str, pr: &Pr) -> String {
    format!(
        "Work on pull request #{number} in {slug} until nothing is left to do on it.\n\n\
         Repository: {slug}\n\
         Pull request: #{number}\n\
         Branch: {branch}\n\
         State when this was opened from git-obs: {seen}\n\
         You are in the git worktree that has {branch} checked out.\n\n\
         Read the pull request, its reviews and its inline review comments first:\n\n    \
         gh pr view {number} -R {slug} --comments\n    \
         gh api repos/{slug}/pulls/{number}/reviews\n    \
         gh api repos/{slug}/pulls/{number}/comments\n    \
         gh pr checks {number} -R {slug}\n    \
         gh pr view {number} -R {slug} --json baseRefName,mergeable,mergeStateStatus,reviewDecision\n\n\
         {CONFLICT_CHECK}\n\
         Then do every one of these that applies and push to the pull request's branch \
         ({branch}):\n\n\
         {WORK_RULES}\n\
         You were opened on this pull request to change it. Reporting its state without \
         changing anything is only right when no review asks for anything, every check passes \
         and the merge-tree check is clean.\n",
        number = pr.number,
        branch = pr.head_ref,
        seen = seen(pr),
    )
}

pub fn stack_prompt(slug: &str, members: &[Member]) -> String {
    format!(
        "Prepare or synchronize a native PR stack in {slug}.\n{}\n\
         Read git-obs stack status -R {slug} --json and inspect each diff and the live branch graph. \
         Selection order is not proof of dependency. Keep independent PRs separate; propose queue order instead. \
         Stop if ownership, dependency order or the scope of a rewrite is unclear, or a layer is already landing. \
         Work bottom-up in separate clean worktrees. Keep each diff focused against the preceding head. \
         For an existing stack, synchronize all affected layers, preserving linear history and using explicit SHA leases for any authorized rewrite. \
         Never overwrite other work. Check the diffs and run the relevant tests. \
         Register aligned PRs with git-obs stack create -R {slug} BOTTOM NEXT ... or git-obs stack add -R {slug} MEMBER NEW_TOP ... . \
         Verify membership, report order and outstanding checks. Do not approve, enqueue, change settings, enable auto-merge, merge or delete branches.",
        member_list(members)
    )
}

pub fn batch_fix_prompt(slug: &str, members: &[Member]) -> String {
    format!(
        "Work on {count} pull requests in {slug} until nothing is left to do on any of them.\n\n\
         Repository: {slug}\n\
         Each pull request is already checked out in its own git worktree:\n\n\
         {list}\n\
         They were selected together, so expect a shared cause, such as a change on the default \
         branch that all of them now conflict with. Before changing any of them, read all of \
         them and the recent history of the default branch, and work out what they have in \
         common so that you resolve them the same way.\n\n\
         Read each pull request, its reviews, its inline review comments, its checks and \
         whether it can merge:\n\n    \
         gh pr view <number> -R {slug} --comments\n    \
         gh api repos/{slug}/pulls/<number>/reviews\n    \
         gh api repos/{slug}/pulls/<number>/comments\n    \
         gh pr checks <number> -R {slug}\n    \
         gh pr view <number> -R {slug} --json baseRefName,mergeable,mergeStateStatus,reviewDecision\n\n\
         {CONFLICT_CHECK}\n\
         Run that check in each worktree. Then, in that pull request's worktree, do every one of \
         these that applies and push to its branch:\n\n\
         {WORK_RULES}\n\
         Check git-obs stack status -R {slug} --json first. Work on dependent layers in order \
         and parallelize only independent changes. Keep separate worktrees.\n\n\
         When you finish, say what you changed in each pull request, and name every pair of \
         these pull requests that change the same files. Merging one of such a pair makes the \
         other conflict again, so the order they are merged in matters.\n",
        count = members.len(),
        list = member_list(members),
    )
}

pub fn batch_review_prompt(slug: &str, members: &[Member]) -> String {
    format!(
        "Review {count} pull requests in {slug}.\n\n\
         Repository: {slug}\n\
         Each pull request is already checked out in its own git worktree:\n\n\
         {list}\n\
         Read each one:\n\n    \
         gh pr view <number> -R {slug} --comments\n    \
         gh pr diff <number> -R {slug}\n\n\
         Review each change, then post each review as a comment on its own pull request:\n\n    \
         gh pr comment <number> -R {slug} --body-file <file>\n\n\
         They were selected together: in each review, name the other pull requests in this list \
         that change the same files. Do not push commits and do not approve or merge.\n",
        count = members.len(),
        list = member_list(members),
    )
}

pub fn review_prompt(slug: &str, pr: &Pr) -> String {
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
         Do not push commits and do not approve or merge.\n",
        number = pr.number,
        branch = pr.head_ref,
    )
}

pub fn chat_prompt(slug: &str, pr: &Pr) -> String {
    format!(
        "The user wants to talk about pull request #{number} in {slug}.\n\n\
         Repository: {slug}\n\
         Pull request: #{number}\n\
         Branch: {branch}\n\
         State when this was opened from git-obs: {seen}\n\
         You are in the git worktree that has {branch} checked out.\n\n\
         Read it so that you can answer questions about it:\n\n    \
         gh pr view {number} -R {slug} --comments\n    \
         gh pr diff {number} -R {slug}\n    \
         gh pr checks {number} -R {slug}\n\n\
         Then say in a line or two that you are ready, and wait for the user. Do not change \
         files, push, comment, approve or merge unless the user asks.\n",
        number = pr.number,
        branch = pr.head_ref,
        seen = seen(pr),
    )
}

pub fn batch_chat_prompt(slug: &str, members: &[Member]) -> String {
    format!(
        "The user wants to talk about {count} pull requests in {slug}.\n\n\
         Repository: {slug}\n\
         Each pull request is already checked out in its own git worktree:\n\n\
         {list}\n\
         Read each one so that you can answer questions about them:\n\n    \
         gh pr view <number> -R {slug} --comments\n    \
         gh pr diff <number> -R {slug}\n    \
         gh pr checks <number> -R {slug}\n\n\
         Then say in a line or two that you are ready, and wait for the user. Do not change \
         files, push, comment, approve or merge unless the user asks.\n",
        count = members.len(),
        list = member_list(members),
    )
}

pub fn ready_prompt(slug: &str, pr: &Pr) -> String {
    format!(
        "Get draft pull request #{number} in {slug} ready for review.\n\n\
         Repository: {slug}\n\
         Pull request: #{number}\n\
         Branch: {branch}\n\
         State when this was opened from git-obs: {seen}\n\
         You are in the git worktree that has {branch} checked out.\n\n\
         Read the pull request first:\n\n    \
         gh pr view {number} -R {slug} --comments\n    \
         gh pr diff {number} -R {slug}\n    \
         gh pr checks {number} -R {slug}\n    \
         gh pr view {number} -R {slug} --json baseRefName,mergeable,mergeStateStatus,reviewDecision\n\n\
         {CONFLICT_CHECK}\n\
         Finish what is unfinished: whatever its description, comments or the code mark as \
         remaining, anything in this list that applies, and a description that says what the \
         change does now.\n\n\
         {WORK_RULES}\n\
         Push to the pull request's branch ({branch}). When nothing is left, mark it ready:\n\n    \
         gh pr ready {number} -R {slug}\n",
        number = pr.number,
        branch = pr.head_ref,
        seen = seen(pr),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::state::Group;

    fn pr(number: u64, branch: &str, mergeable: Mergeable) -> Pr {
        Pr {
            number,
            title: String::new(),
            author: "alice".to_string(),
            url: String::new(),
            head_ref: branch.to_string(),
            head_sha: String::new(),
            is_draft: false,
            mergeable,
            review: Review::ChangesRequested,
            rollup: Rollup::Success,
            group: Group::Mine,
            queued: false,
            integration: Default::default(),
        }
    }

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
        let fix = fix_prompt("acme/widgets", &pr(42, "fix/login", Mergeable::Conflicting));
        assert!(fix.contains("acme/widgets"));
        assert!(fix.contains("gh pr view 42 -R acme/widgets"));
        assert!(fix.contains("gh api repos/acme/widgets/pulls/42/comments"));
        assert!(fix.contains("push to the pull request's branch (fix/login)"));
        assert!(fix.contains("make every change that was asked for"));
        assert!(
            fix.contains("beyond the pull request's original scope is still part of this work")
        );

        let review = review_prompt("acme/widgets", &pr(42, "fix/login", Mergeable::Mergeable));
        assert!(review.contains("gh pr diff 42 -R acme/widgets"));
        assert!(review.contains("gh pr comment 42 -R acme/widgets"));
        assert!(review.contains("Branch: fix/login"));
    }

    #[test]
    fn the_agent_is_told_what_the_bar_saw_and_to_check_conflicts_locally() {
        let fix = fix_prompt("acme/widgets", &pr(42, "fix/login", Mergeable::Conflicting));
        assert!(fix.contains(
            "State when this was opened from git-obs: merge conflicts, checks passing, changes requested"
        ));
        assert!(fix.contains("do not rely on it"));
        assert!(fix.contains("git merge-tree --write-tree --name-only HEAD origin/<base>"));
        assert!(fix.contains("baseRefName"));
        let unknown = seen(&pr(1, "x", Mergeable::Unknown));
        assert!(unknown.starts_with("merge state not computed"));
    }

    #[test]
    fn the_agent_command_quotes_the_prompt_path() {
        let command = command("omp", Path::new("/tmp/git tools/prompts/a.md"));
        assert_eq!(command[..2], ["/bin/zsh", "-lic"]);
        assert_eq!(command[2], "omp @'/tmp/git tools/prompts/a.md'");
    }

    #[test]
    fn a_batch_pane_answers_for_its_members_unless_one_has_its_own_live_pane() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agents.json");
        ensure(
            &path,
            "pr:acme/widgets#7",
            |_| Ok(true),
            || Ok("block:solo".to_string()),
        )
        .unwrap();
        let keys = [
            "pr:acme/widgets#5".to_string(),
            "pr:acme/widgets#7".to_string(),
        ];
        alias(&path, &keys, "block:batch", |block| {
            Ok(block == "block:solo")
        })
        .unwrap();
        let stored = load(&path).unwrap();
        assert_eq!(stored["pr:acme/widgets#5"], "block:batch");
        assert_eq!(stored["pr:acme/widgets#7"], "block:solo");
        alias(&path, &keys, "block:batch", |_| Ok(false)).unwrap();
        assert_eq!(load(&path).unwrap()["pr:acme/widgets#7"], "block:batch");
    }

    #[test]
    fn batch_prompts_list_every_member_and_ask_for_overlaps() {
        let member = |number: u64, branch: &str| {
            let worktree = PathBuf::from("/src/widgets/.worktrees").join(branch);
            Member::new(&pr(number, branch, Mergeable::Conflicting), worktree)
        };
        let members = [member(5, "fix/a"), member(7, "fix/b")];
        let fix = batch_fix_prompt("acme/widgets", &members);
        assert!(fix.contains("Work on 2 pull requests in acme/widgets"));
        assert!(fix.contains(
            "- #5  branch fix/a  worktree /src/widgets/.worktrees/fix/a  state when opened: merge conflicts, checks passing, changes requested\n"
        ));
        assert!(fix.contains("- #7  branch fix/b  worktree /src/widgets/.worktrees/fix/b  state"));
        assert!(fix.contains("git merge-tree --write-tree --name-only HEAD origin/<base>"));
        assert!(fix.contains("make every change that was asked for"));
        assert!(fix.contains("work out what they have in common"));
        assert!(fix.contains("change the same files"));
        let review = batch_review_prompt("acme/widgets", &members);
        assert!(review.contains("Review 2 pull requests in acme/widgets"));
        assert!(review.contains("- #7  branch fix/b"));
        assert!(review.contains("gh pr comment <number> -R acme/widgets"));
        assert!(review.contains("Do not push commits"));
    }

    #[test]
    fn a_chat_agent_reads_and_waits() {
        let chat = chat_prompt("acme/widgets", &pr(42, "fix/login", Mergeable::Mergeable));
        assert!(chat.contains("wants to talk about pull request #42 in acme/widgets"));
        assert!(chat.contains("gh pr diff 42 -R acme/widgets"));
        assert!(chat.contains("wait for the user"));
        assert!(chat.contains("Do not change files, push, comment, approve or merge unless"));
    }

    #[test]
    fn a_draft_agent_finishes_the_work_and_marks_it_ready() {
        let ready = ready_prompt("acme/widgets", &pr(42, "fix/login", Mergeable::Mergeable));
        assert!(ready.contains("Get draft pull request #42 in acme/widgets ready for review"));
        assert!(ready.contains("git merge-tree --write-tree --name-only HEAD origin/<base>"));
        assert!(ready.contains("gh pr ready 42 -R acme/widgets"));
    }
}
