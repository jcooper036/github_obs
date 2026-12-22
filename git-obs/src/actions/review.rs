use std::env;
use std::path::Path;
use std::process::Command;
use std::thread;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;

use super::merge;
use super::pr::{self, LivePr};
use super::term::{GREEN, GREY, YELLOW, paint};
use crate::config::Config;
use crate::gh;
use crate::home::Home;
use crate::proc;
use crate::state::{Mergeable, Review, Rollup};

const CLOCK_SLACK_SECONDS: i64 = 60;

#[derive(Debug, Clone, Deserialize)]
struct Reviewer {
    login: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Submitted {
    user: Reviewer,
    state: String,
    #[serde(default)]
    submitted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Nothing,
    Pending,
    Commented,
    ChangesRequested,
    Approved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    Close,
    ReportPending,
    OfferMerge,
}

pub fn next(verdict: Verdict, author_is_viewer: bool) -> Next {
    match (verdict, author_is_viewer) {
        (Verdict::Approved, _) => Next::OfferMerge,
        (Verdict::Pending, _) => Next::ReportPending,
        (Verdict::Nothing | Verdict::Commented, true) => Next::OfferMerge,
        _ => Next::Close,
    }
}

pub fn verdict(reviews: &[Submitted], viewer: &str, since: DateTime<Utc>) -> Verdict {
    let mine = |review: &&Submitted| review.user.login.eq_ignore_ascii_case(viewer);
    let recent = |review: &&Submitted| review.submitted_at.is_some_and(|at| at >= since);
    let latest = reviews
        .iter()
        .filter(mine)
        .filter(recent)
        .max_by_key(|review| review.submitted_at);
    match latest.map(|review| review.state.as_str()) {
        Some("APPROVED") => Verdict::Approved,
        Some("CHANGES_REQUESTED") => Verdict::ChangesRequested,
        Some(_) => Verdict::Commented,
        None if reviews
            .iter()
            .filter(mine)
            .any(|review| review.state == "PENDING") =>
        {
            Verdict::Pending
        }
        None => Verdict::Nothing,
    }
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

pub fn bounce(opened_sha: &str, live: &LivePr, conflicts: &[String]) -> Vec<String> {
    let pr = &live.pr;
    let moved = (pr.head_sha != opened_sha).then(|| {
        format!(
            "the branch moved from {} to {} after you opened the review",
            short(opened_sha),
            short(&pr.head_sha)
        )
    });
    let conflict = match (conflicts.is_empty(), pr.mergeable) {
        (false, _) => Some(format!(
            "it conflicts with {} in {}",
            live.base_ref,
            conflicts.join(", ")
        )),
        (true, Mergeable::Conflicting) => Some("GitHub reports merge conflicts".to_string()),
        (true, _) => None,
    };
    let reasons = [
        moved,
        pr.is_draft.then(|| "it is a draft".to_string()),
        (pr.rollup == Rollup::Failure).then(|| "its checks are failing".to_string()),
        conflict,
        (pr.review == Review::ChangesRequested).then(|| "a review requests changes".to_string()),
    ];
    reasons.into_iter().flatten().collect()
}

pub fn conflicted_files(merge_tree_output: &str) -> Vec<String> {
    merge_tree_output
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect()
}

fn local_conflicts(dir: &Path, live: &LivePr) -> Result<Vec<String>> {
    let head = &live.pr.head_ref;
    let base = &live.base_ref;
    proc::capture("git", &["fetch", "origin", base, head], Some(dir))?;
    let output = Command::new("git")
        .args(["merge-tree", "--write-tree", "--name-only", "--no-messages"])
        .arg(format!("origin/{head}"))
        .arg(format!("origin/{base}"))
        .current_dir(dir)
        .output()
        .context("running git merge-tree")?;
    let text = String::from_utf8_lossy(&output.stdout);
    match output.status.code() {
        Some(0) => Ok(Vec::new()),
        Some(1) => Ok(conflicted_files(&text)),
        _ => bail!(
            "git merge-tree exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

fn fetch_reviews(slug: &str, number: u64) -> Result<Vec<Submitted>> {
    let path = format!("repos/{slug}/pulls/{number}/reviews?per_page=100");
    let json = gh::run(&["api", &path])?;
    serde_json::from_str(&json).context("parsing the pull request's reviews")
}

fn catch_up(dir: &Path) {
    let pulled = proc::capture("git", &["rev-parse", "--abbrev-ref", "HEAD"], Some(dir)).and_then(
        |branch| proc::capture("git", &["pull", "--ff-only", "origin", &branch], Some(dir)),
    );
    if let Err(err) = pulled {
        let note = format!("the worktree was not updated to the newest commit: {err:#}");
        println!("{}", paint(YELLOW, &note));
    }
}

fn edit(command: &str, slug: &str, number: u64) -> Result<()> {
    let command = command
        .replace("{number}", &number.to_string())
        .replace("{slug}", slug);
    let status = Command::new("/bin/sh")
        .args(["-c", &command])
        .status()
        .with_context(|| format!("running {command}"))?;
    if !status.success() {
        let note = format!("{command} exited with {status}");
        println!("{}", paint(YELLOW, &note));
    }
    Ok(())
}

fn offer_merge(home: &Home, slug: &str, opened: &LivePr, dir: &Path) -> Result<()> {
    let number = opened.pr.number;
    let live = pr::fetch(slug, number)?;
    let heading = if opened.author_is_viewer() {
        format!(
            "#{number} {} is yours, and GitHub does not take an approval from the author",
            live.pr.title
        )
    } else {
        format!("approved #{number} {}", live.pr.title)
    };
    println!("{}", paint(GREEN, &heading));
    let conflicts = local_conflicts(dir, &live)?;
    let mut reasons = bounce(&opened.pr.head_sha, &live, &conflicts);
    if opened.base_ref != live.base_ref {
        reasons.push(format!(
            "retargeted from {} to {}",
            opened.base_ref, live.base_ref
        ));
    }
    if reasons.is_empty() {
        return merge::merge_approved(home, slug, &live);
    }
    let listed: Vec<String> = reasons
        .iter()
        .map(|reason| format!("  - {reason}"))
        .collect();
    bail!("not merging #{number}:\n{}", listed.join("\n"))
}

fn after(home: &Home, slug: &str, opened: &LivePr, since: DateTime<Utc>, dir: &Path) -> Result<()> {
    let number = opened.pr.number;
    let reviews = fetch_reviews(slug, number)?;
    match next(
        verdict(&reviews, &opened.viewer, since),
        opened.author_is_viewer(),
    ) {
        Next::Close => Ok(()),
        Next::ReportPending => {
            println!(
                "your review of #{number} is still pending: its comments are saved on GitHub and nobody else can see them until you submit"
            );
            Ok(())
        }
        Next::OfferMerge => offer_merge(home, slug, opened, dir),
    }
}

fn sit(config: &Config, home: &Home, slug: &str, number: u64, dir: &Path) -> Result<()> {
    thread::scope(|scope| {
        let fetched = scope.spawn(|| pr::fetch(slug, number));
        catch_up(dir);
        let since = Utc::now() - TimeDelta::seconds(CLOCK_SLACK_SECONDS);
        edit(&config.review_command, slug, number)?;
        let opened = fetched.join().expect("the pull request fetch panicked")?;
        after(home, slug, &opened, since, dir)
    })
}

pub fn run(home: &Home, slug: &str, number: u64) -> Result<()> {
    let config = Config::load(home)?;
    let dir = env::current_dir().context("reading the current directory")?;
    println!("{}", paint(GREY, &format!("opening {slug}#{number}…")));
    let outcome = sit(&config, home, slug, number, &dir);
    home.touch(&home.refresh_path())?;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(login: &str, state: &str, at: Option<&str>) -> Submitted {
        Submitted {
            user: Reviewer {
                login: login.to_string(),
            },
            state: state.to_string(),
            submitted_at: at.map(|text| text.parse().unwrap()),
        }
    }

    fn opened() -> DateTime<Utc> {
        "2026-03-01T10:00:00Z".parse().unwrap()
    }

    #[test]
    fn only_my_reviews_submitted_in_this_sitting_count() {
        let before = review("alice", "APPROVED", Some("2026-03-01T09:00:00Z"));
        let theirs = review("bob", "APPROVED", Some("2026-03-01T10:05:00Z"));
        assert_eq!(
            verdict(&[before.clone(), theirs.clone()], "alice", opened()),
            Verdict::Nothing
        );
        let mine = review("Alice", "APPROVED", Some("2026-03-01T10:06:00Z"));
        assert_eq!(
            verdict(&[before, theirs, mine], "alice", opened()),
            Verdict::Approved
        );
    }

    #[test]
    fn my_own_pull_request_gets_the_merge_offer_without_an_approval() {
        assert_eq!(next(Verdict::Approved, false), Next::OfferMerge);
        assert_eq!(next(Verdict::Nothing, false), Next::Close);
        assert_eq!(next(Verdict::Commented, false), Next::Close);
        assert_eq!(next(Verdict::ChangesRequested, false), Next::Close);
        assert_eq!(next(Verdict::Nothing, true), Next::OfferMerge);
        assert_eq!(next(Verdict::Commented, true), Next::OfferMerge);
        assert_eq!(next(Verdict::ChangesRequested, true), Next::Close);
        assert_eq!(next(Verdict::Pending, true), Next::ReportPending);
    }

    #[test]
    fn the_newest_submitted_review_decides() {
        let approved = review("alice", "APPROVED", Some("2026-03-01T10:05:00Z"));
        let changes = review("alice", "CHANGES_REQUESTED", Some("2026-03-01T10:09:00Z"));
        let comment = review("alice", "COMMENTED", Some("2026-03-01T10:02:00Z"));
        let all = [approved.clone(), changes, comment.clone()];
        assert_eq!(verdict(&all, "alice", opened()), Verdict::ChangesRequested);
        assert_eq!(
            verdict(&[comment.clone(), approved], "alice", opened()),
            Verdict::Approved
        );
        assert_eq!(verdict(&[comment], "alice", opened()), Verdict::Commented);
    }

    #[test]
    fn an_unsubmitted_review_is_reported_as_pending() {
        let pending = review("alice", "PENDING", None);
        assert_eq!(
            verdict(std::slice::from_ref(&pending), "alice", opened()),
            Verdict::Pending
        );
        assert_eq!(verdict(&[pending], "bob", opened()), Verdict::Nothing);
    }

    fn live(state: &str, mergeable: &str, draft: bool, decision: &str) -> LivePr {
        let view = format!(
            r#"{{"title":"T","author":{{"login":"bot"}},"headRefOid":"aaaaaaa1111","headRefName":"fix/a","baseRefName":"main","isDraft":{draft},"mergeable":"{mergeable}","reviewDecision":"{decision}","files":[],"statusCheckRollup":[]}}"#
        );
        pr::parse(
            7,
            &view,
            &pr::fixtures::checks(state, false, false),
            "alice",
        )
        .unwrap()
    }

    #[test]
    fn a_clean_approved_pull_request_does_not_bounce() {
        let live = live("SUCCESS", "MERGEABLE", false, "APPROVED");
        assert!(bounce("aaaaaaa1111", &live, &[]).is_empty());
        let building = self::live("PENDING", "UNKNOWN", false, "APPROVED");
        assert!(bounce("aaaaaaa1111", &building, &[]).is_empty());
    }

    #[test]
    fn each_blocker_is_named() {
        let moved = bounce(
            "bbbbbbb2222",
            &live("SUCCESS", "MERGEABLE", false, "APPROVED"),
            &[],
        );
        assert_eq!(
            moved,
            ["the branch moved from bbbbbbb to aaaaaaa after you opened the review"]
        );
        let failing = bounce(
            "aaaaaaa1111",
            &live("FAILURE", "MERGEABLE", false, "APPROVED"),
            &[],
        );
        assert_eq!(failing, ["its checks are failing"]);
        let files = ["src/a.py".to_string(), "src/b.py".to_string()];
        let local = bounce(
            "aaaaaaa1111",
            &live("SUCCESS", "MERGEABLE", false, "APPROVED"),
            &files,
        );
        assert_eq!(local, ["it conflicts with main in src/a.py, src/b.py"]);
        let remote = bounce(
            "aaaaaaa1111",
            &live("SUCCESS", "CONFLICTING", false, "APPROVED"),
            &[],
        );
        assert_eq!(remote, ["GitHub reports merge conflicts"]);
        let several = bounce(
            "aaaaaaa1111",
            &live("SUCCESS", "MERGEABLE", true, "CHANGES_REQUESTED"),
            &[],
        );
        assert_eq!(several, ["it is a draft", "a review requests changes"]);
    }

    #[test]
    fn merge_tree_output_lists_conflicted_files_after_the_tree() {
        let output = "0123abcd\nsrc/a.py\nsrc/b.py\n\n";
        assert_eq!(conflicted_files(output), ["src/a.py", "src/b.py"]);
        assert!(conflicted_files("0123abcd\n").is_empty());
    }
}
