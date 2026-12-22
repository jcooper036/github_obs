use std::process::Command;

use anyhow::{Context, Result, bail};
use chrono::Utc;

use super::integration;
use super::pr::{self, LivePr};
use super::term::{self, GREY, RED, YELLOW, paint};
use crate::config::Config;
use crate::gh;
use crate::home::Home;
use crate::queue::{self, QueueEntry};
use crate::state::{Dot, Rollup};
use crate::worktree;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Confirm,
    Force,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Ready,
    Approve,
    Merge,
    AutoMerge,
    OfferAutoMerge,
    Queue,
}

impl Step {
    fn words(self) -> &'static str {
        match self {
            Step::Ready => "mark ready",
            Step::Approve => "approve",
            Step::Merge => "squash-merge",
            Step::AutoMerge => "set auto-merge",
            Step::OfferAutoMerge => "auto-merge or wait locally",
            Step::Queue => "wait locally for green checks, then merge",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub gate: Gate,
    pub steps: Vec<Step>,
}

fn building_steps(required_check_pending: bool, auto_merge_allowed: bool) -> &'static [Step] {
    match (required_check_pending, auto_merge_allowed) {
        (true, true) => &[Step::Approve, Step::AutoMerge],
        (true, false) => &[Step::Approve, Step::OfferAutoMerge],
        (false, _) => &[Step::Approve, Step::Queue],
    }
}

pub fn plan(
    dot: Dot,
    author_is_viewer: bool,
    required_check_pending: bool,
    auto_merge_allowed: bool,
) -> Plan {
    let (gate, steps): (Gate, &[Step]) = match dot {
        Dot::Approved => (Gate::Confirm, &[Step::Merge]),
        Dot::Passing => (Gate::Confirm, &[Step::Approve, Step::Merge]),
        Dot::Building => (
            Gate::Confirm,
            building_steps(required_check_pending, auto_merge_allowed),
        ),
        Dot::Draft => (Gate::Force, &[Step::Ready, Step::Approve, Step::Merge]),
        Dot::Failing => (Gate::Force, &[Step::Approve, Step::Merge]),
        Dot::ChangesRequested => (Gate::Force, &[Step::Merge]),
        Dot::Conflict => (Gate::Blocked, &[]),
    };
    Plan {
        gate,
        steps: steps
            .iter()
            .copied()
            .filter(|step| !(author_is_viewer && *step == Step::Approve))
            .collect(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Call {
    Ready,
    Approve,
    AutoMerge,
    EnableAutoMerge,
}

pub fn gh_args(call: Call, slug: &str, number: u64, sha: &str) -> Vec<String> {
    let number = number.to_string();
    let merge = ["--squash", "--match-head-commit", sha];
    let args: Vec<&str> = match call {
        Call::Ready => vec!["pr", "ready", &number, "-R", slug],
        Call::Approve => vec!["pr", "review", &number, "-R", slug, "--approve"],
        Call::AutoMerge => [
            &["pr", "merge", &number, "-R", slug, "--auto"][..],
            &merge[..],
        ]
        .concat(),
        Call::EnableAutoMerge => vec!["repo", "edit", slug, "--enable-auto-merge"],
    };
    args.into_iter().map(String::from).collect()
}

struct Session<'a> {
    home: &'a Home,
    slug: &'a str,
    live: &'a LivePr,
}

impl Session<'_> {
    fn call(&self, call: Call) -> Result<bool> {
        let pr = &self.live.pr;
        let args = gh_args(call, self.slug, pr.number, &pr.head_sha);
        println!("{}", paint(GREY, &format!("$ gh {}", args.join(" "))));
        let status = Command::new(gh::program())
            .args(&args)
            .status()
            .context("running gh")?;
        if !status.success() {
            println!("{}", paint(RED, &format!("gh exited with {status}")));
        }
        Ok(status.success())
    }

    fn refresh(&self) -> Result<()> {
        self.home.touch(&self.home.refresh_path())
    }

    fn merge(&self) -> Result<bool> {
        let pr = &self.live.pr;
        integration::merge(
            self.slug,
            pr.number,
            &pr.head_sha,
            &self.live.base_ref,
            false,
        )?;
        println!("merged #{}", pr.number);
        self.refresh()?;
        let config = Config::load(self.home)?;
        let Some(repo) = config.repo(self.slug) else {
            return Ok(true);
        };
        match worktree::remove(&repo.path, &self.live.pr.head_ref) {
            Ok(Some(path)) => println!("removed worktree {}", path.display()),
            Ok(None) => {}
            Err(err) => println!("{}", paint(YELLOW, &format!("worktree kept: {err:#}"))),
        }
        Ok(true)
    }

    fn auto_merge(&self) -> Result<bool> {
        let pr = &self.live.pr;
        anyhow::ensure!(
            !integration::guard(self.slug, pr.number, &pr.head_sha, &self.live.base_ref)?,
            "cannot enable auto-merge for a stack here"
        );
        let done = self.call(Call::AutoMerge)?;
        self.refresh()?;
        Ok(done)
    }

    fn queue(&self) -> Result<bool> {
        let pr = &self.live.pr;
        queue::add(
            self.home,
            QueueEntry {
                slug: self.slug.to_string(),
                number: pr.number,
                head_sha: pr.head_sha.clone(),
                base_ref: self.live.base_ref.clone(),
                queued_at: Utc::now(),
            },
        )?;
        self.refresh()?;
        println!(
            "waiting locally for #{} at {}: the poller will merge it when its checks are green",
            pr.number, pr.head_sha
        );
        Ok(true)
    }

    fn offer_auto_merge(&self) -> Result<bool> {
        println!(
            "a required check is pending and {} does not allow auto-merge",
            self.slug
        );
        let question = format!("enable auto-merge on {}?", self.slug);
        if term::confirm(&question)? && self.call(Call::EnableAutoMerge)? {
            self.auto_merge()
        } else {
            self.queue()
        }
    }

    fn perform(&self, step: Step) -> Result<bool> {
        match step {
            Step::Ready => self.call(Call::Ready),
            Step::Approve => self.call(Call::Approve),
            Step::Merge => self.merge(),
            Step::AutoMerge => self.auto_merge(),
            Step::OfferAutoMerge => self.offer_auto_merge(),
            Step::Queue => self.queue(),
        }
    }

    fn follow(&self, steps: &[Step]) -> Result<()> {
        let pr = &self.live.pr;
        if !matches!(steps.first(), Some(Step::Merge | Step::AutoMerge)) {
            integration::guard(self.slug, pr.number, &pr.head_sha, &self.live.base_ref)?;
        }
        for (done, step) in steps.iter().enumerate() {
            if !self.perform(*step)? {
                let skipped: Vec<&str> = steps[done + 1..].iter().map(|s| s.words()).collect();
                if !skipped.is_empty() {
                    println!("not run: {}", skipped.join(", "));
                }
                bail!("{} failed", step.words());
            }
        }
        Ok(())
    }
}

fn unfiltered_approves(dot: Dot) -> bool {
    plan(dot, false, false, false)
        .steps
        .contains(&Step::Approve)
}

fn summary(plan: &Plan, live: &LivePr) -> String {
    let words: Vec<&str> = plan.steps.iter().map(|step| step.words()).collect();
    format!("{} #{}", words.join(", then "), live.pr.number)
}

fn permitted(plan: &Plan, live: &LivePr) -> Result<bool> {
    let dot = live.pr.dot();
    let warning = format!(
        "warning: this pull request is in state: {}",
        pr::dot_words(dot)
    );
    match plan.gate {
        Gate::Confirm => term::confirm(&format!("{}?", summary(plan, live))),
        Gate::Blocked => {
            println!("{}", paint(RED, &warning));
            bail!("it cannot be merged from here until the conflict is resolved")
        }
        Gate::Force => {
            println!("{}", paint(RED, &warning));
            println!("continuing will: {}", summary(plan, live));
            let typed = term::read_line("type force to continue: ")?;
            Ok(typed == "force")
        }
    }
}

pub fn run(home: &Home, slug: &str, number: u64) -> Result<bool> {
    let live = pr::fetch(slug, number)?;
    pr::show(slug, &live);
    let stacked = integration::guard(slug, number, &live.pr.head_sha, &live.base_ref)?;
    let plan = plan(
        live.pr.dot(),
        live.author_is_viewer(),
        !stacked && live.checks.required_pending,
        live.checks.auto_merge_allowed,
    );
    if live.author_is_viewer() && unfiltered_approves(live.pr.dot()) {
        println!("you are the author: approval is skipped");
    }
    if !permitted(&plan, &live)? {
        println!("nothing was changed");
        return Ok(false);
    }
    Session {
        home,
        slug,
        live: &live,
    }
    .follow(&plan.steps)?;
    Ok(true)
}

pub fn approved_steps(live: &LivePr) -> Vec<Step> {
    let steps: &[Step] = match live.pr.rollup {
        Rollup::Pending => {
            building_steps(live.checks.required_pending, live.checks.auto_merge_allowed)
        }
        _ => &[Step::Merge],
    };
    steps
        .iter()
        .copied()
        .filter(|step| *step != Step::Approve)
        .collect()
}

pub fn merge_approved(home: &Home, slug: &str, live: &LivePr) -> Result<()> {
    let stacked = integration::guard(slug, live.pr.number, &live.pr.head_sha, &live.base_ref)?;
    let steps = if stacked && live.pr.rollup == Rollup::Pending {
        vec![Step::Queue]
    } else {
        approved_steps(live)
    };
    let words: Vec<&str> = steps.iter().map(|step| step.words()).collect();
    let sha = live.pr.head_sha.get(..7).unwrap_or(&live.pr.head_sha);
    let question = format!("{} #{} at {sha}?", words.join(", then "), live.pr.number);
    if !term::confirm(&question)? {
        println!("not merged");
        return Ok(());
    }
    Session { home, slug, live }.follow(&steps)
}

#[cfg(test)]
mod tests {
    use super::Step::{Approve, AutoMerge, Merge, OfferAutoMerge, Queue, Ready};
    use super::*;

    fn flags() -> impl Iterator<Item = (bool, bool)> {
        [(false, false), (false, true), (true, false), (true, true)].into_iter()
    }

    fn check(dot: Dot, gate: Gate, other: &[Step], own: &[Step]) {
        for (required, allowed) in flags() {
            assert_eq!(
                plan(dot, false, required, allowed),
                Plan {
                    gate,
                    steps: other.to_vec()
                }
            );
            assert_eq!(
                plan(dot, true, required, allowed),
                Plan {
                    gate,
                    steps: own.to_vec()
                }
            );
        }
    }

    #[test]
    fn settled_states_ignore_the_auto_merge_inputs() {
        check(Dot::Approved, Gate::Confirm, &[Merge], &[Merge]);
        check(Dot::Passing, Gate::Confirm, &[Approve, Merge], &[Merge]);
        check(
            Dot::Draft,
            Gate::Force,
            &[Ready, Approve, Merge],
            &[Ready, Merge],
        );
        check(Dot::Failing, Gate::Force, &[Approve, Merge], &[Merge]);
        check(Dot::ChangesRequested, Gate::Force, &[Merge], &[Merge]);
        check(Dot::Conflict, Gate::Blocked, &[], &[]);
    }

    #[test]
    fn building_picks_auto_merge_offer_or_queue() {
        let building = |own, required, allowed| plan(Dot::Building, own, required, allowed);
        assert_eq!(building(false, true, true).steps, [Approve, AutoMerge]);
        assert_eq!(
            building(false, true, false).steps,
            [Approve, OfferAutoMerge]
        );
        assert_eq!(building(false, false, true).steps, [Approve, Queue]);
        assert_eq!(building(false, false, false).steps, [Approve, Queue]);
        assert_eq!(building(true, true, true).steps, [AutoMerge]);
        assert_eq!(building(true, true, false).steps, [OfferAutoMerge]);
        assert_eq!(building(true, false, true).steps, [Queue]);
        assert_eq!(building(true, false, false).steps, [Queue]);
        assert!(flags().all(|(required, allowed)| {
            building(false, required, allowed).gate == Gate::Confirm
        }));
    }

    #[test]
    fn auto_merge_pins_the_shown_commit_and_does_not_delete_the_branch() {
        let auto = gh_args(Call::AutoMerge, "acme/widgets", 42, "abc123").join(" ");
        assert_eq!(
            auto,
            "pr merge 42 -R acme/widgets --auto --squash --match-head-commit abc123"
        );
        assert_eq!(
            gh_args(Call::Approve, "acme/widgets", 42, "abc123").join(" "),
            "pr review 42 -R acme/widgets --approve"
        );
        assert_eq!(
            gh_args(Call::EnableAutoMerge, "acme/widgets", 42, "abc123").join(" "),
            "repo edit acme/widgets --enable-auto-merge"
        );
        assert_eq!(
            gh_args(Call::Ready, "acme/widgets", 42, "abc123").join(" "),
            "pr ready 42 -R acme/widgets"
        );
    }

    fn approved(state: &str, auto_merge: bool, required: bool) -> LivePr {
        let view = r#"{"title":"T","author":{"login":"bot"},"headRefOid":"abc","headRefName":"fix/a","baseRefName":"main","isDraft":false,"mergeable":"MERGEABLE","reviewDecision":"APPROVED","files":[],"statusCheckRollup":[]}"#;
        let checks = pr::fixtures::checks(state, auto_merge, required);
        pr::parse(7, view, &checks, "alice").unwrap()
    }

    #[test]
    fn after_my_approval_nothing_approves_again() {
        assert_eq!(approved_steps(&approved("SUCCESS", false, false)), [Merge]);
        assert_eq!(approved_steps(&approved("PENDING", false, false)), [Queue]);
        assert_eq!(
            approved_steps(&approved("PENDING", true, true)),
            [AutoMerge]
        );
        assert_eq!(
            approved_steps(&approved("PENDING", false, true)),
            [OfferAutoMerge]
        );
    }
}
