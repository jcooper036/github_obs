use anyhow::Result;
use serde::Serialize;

use super::log::{Line, Logger};
use crate::config::Config;
use crate::home::Home;
use crate::queue::{self, QueueEntry};
use crate::state::{Mergeable, Pr, Repo, Rollup, State};
use crate::{actions::integration, worktree};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen<'a> {
    Untracked,
    Unresolved,
    NotOpen { listed: usize, open: u32 },
    Open(&'a Pr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict<'a> {
    Merge(&'a Pr),
    Wait,
    Drop,
}

pub fn observe<'a>(entry: &QueueEntry, config: &Config, state: &'a State) -> Seen<'a> {
    if config.repo(&entry.slug).is_none() {
        return Seen::Untracked;
    }
    let Some(repo) = state.repo(&entry.slug) else {
        return Seen::Unresolved;
    };
    match repo.pr(entry.number) {
        Some(pr) => Seen::Open(pr),
        None => Seen::NotOpen {
            listed: repo.prs.len(),
            open: repo.prs_open,
        },
    }
}

pub fn decide<'a>(entry: &QueueEntry, seen: Seen<'a>) -> Verdict<'a> {
    let pr = match seen {
        Seen::Open(pr) => pr,
        Seen::Unresolved => return Verdict::Wait,
        Seen::NotOpen { listed, open } if listed < open as usize => return Verdict::Wait,
        Seen::Untracked | Seen::NotOpen { .. } => return Verdict::Drop,
    };
    let blocked = pr.head_sha != entry.head_sha
        || entry.base_ref.is_empty()
        || entry.base_ref != pr.integration.base_ref
        || pr.integration.merge_queue_enabled
        || pr.integration.auto_merge_enabled_at.is_some()
        || pr.integration.merge_queue_entry.is_some()
        || matches!(
            pr.review,
            crate::state::Review::Required | crate::state::Review::ChangesRequested
        )
        || pr.is_draft
        || pr.rollup == Rollup::Failure
        || pr.mergeable == Mergeable::Conflicting;
    if blocked {
        return Verdict::Drop;
    }
    if pr.rollup == Rollup::Pending || pr.mergeable == Mergeable::Unknown {
        return Verdict::Wait;
    }
    match pr.rollup {
        Rollup::Success => Verdict::Merge(pr),
        _ => Verdict::Drop,
    }
}

fn word<T: Serialize>(value: T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn describe(event: &str, entry: &QueueEntry) -> Line {
    Line::new(event)
        .kv("slug", &entry.slug)
        .kv("number", entry.number)
        .kv("queued_sha", &entry.head_sha)
}

fn observed(line: Line, seen: Seen<'_>) -> Line {
    match seen {
        Seen::Untracked => line.kv("repo", "not_in_config"),
        Seen::Unresolved => line.kv("repo", "not_in_state"),
        Seen::NotOpen { listed, open } => line
            .kv("pr", "not_in_open_list")
            .kv("prs_listed", listed)
            .kv("prs_open", open),
        Seen::Open(pr) => line
            .kv("head_sha", &pr.head_sha)
            .kv("rollup", word(pr.rollup))
            .kv("mergeable", word(pr.mergeable))
            .kv("is_draft", pr.is_draft),
    }
}

fn merge(entry: &QueueEntry, repo: Option<&Repo>, pr: &Pr, log: &Logger) -> Result<()> {
    let merged = integration::merge(
        &entry.slug,
        entry.number,
        &entry.head_sha,
        &entry.base_ref,
        true,
    );
    if let Err(err) = merged {
        return log.write(describe("queue_merge_failed", entry).kv("error", format!("{err:#}")));
    }
    log.write(describe("queue_merged", entry).kv("head_ref", &pr.head_ref))?;
    let Some(repo) = repo else {
        return Ok(());
    };
    let line = describe("queue_worktree", entry).kv("head_ref", &pr.head_ref);
    match worktree::remove(&repo.path, &pr.head_ref) {
        Ok(Some(path)) => log.write(line.kv("removed", path.display())),
        Ok(None) => log.write(line.kv("removed", "none")),
        Err(err) => log.write(line.kv("error", format!("{err:#}"))),
    }
}

pub fn process(home: &Home, config: &Config, state: &State, log: &Logger) -> Result<()> {
    let mut finished: Vec<QueueEntry> = Vec::new();
    for entry in queue::load(home)? {
        let seen = observe(&entry, config, state);
        match decide(&entry, seen) {
            Verdict::Wait => continue,
            Verdict::Merge(pr) => merge(&entry, state.repo(&entry.slug), pr, log)?,
            Verdict::Drop => log.write(observed(describe("queue_drop", &entry), seen))?,
        }
        finished.push(entry);
    }
    if finished.is_empty() {
        return Ok(());
    }
    let mut remaining = queue::load(home)?;
    remaining.retain(|entry| !finished.contains(entry));
    queue::save(home, &remaining)
}

pub fn mark_queued(repos: &mut [Repo], entries: &[QueueEntry]) {
    for repo in repos {
        for pr in &mut repo.prs {
            pr.queued = entries.iter().any(|entry| {
                entry.number == pr.number && entry.slug.eq_ignore_ascii_case(&repo.slug)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::{DateTime, Utc};

    use super::*;
    use crate::config::RepoEntry;
    use crate::state::{Group, Review, Trunk, Usage};

    fn entry() -> QueueEntry {
        QueueEntry {
            slug: "acme/widgets".to_string(),
            number: 7,
            head_sha: "abc".to_string(),
            base_ref: "main".to_string(),
            queued_at: DateTime::<Utc>::UNIX_EPOCH,
        }
    }

    fn pr(number: u64) -> Pr {
        Pr {
            number,
            title: String::new(),
            author: String::new(),
            url: String::new(),
            head_ref: "fix".to_string(),
            head_sha: "abc".to_string(),
            is_draft: false,
            mergeable: Mergeable::Mergeable,
            review: Review::None,
            rollup: Rollup::Success,
            group: Group::Mine,
            queued: false,
            integration: crate::state::Integration {
                base_ref: "main".into(),
                ..Default::default()
            },
        }
    }

    fn state(prs: Vec<Pr>) -> State {
        State {
            viewer: "octo".to_string(),
            fetched_at: DateTime::<Utc>::UNIX_EPOCH,
            checked_at: DateTime::<Utc>::UNIX_EPOCH,
            repos: vec![Repo {
                slug: "acme/widgets".to_string(),
                path: PathBuf::from("/src/widgets"),
                trunk: Trunk {
                    branch: "trunk".to_string(),
                    sha: String::new(),
                    rollup: Rollup::None,
                },
                issues_open: 0,
                prs_open: 1,
                prs,
            }],
            usage: Usage::default(),
        }
    }

    fn tracking(slug: &str) -> Config {
        let mut config = Config::default();
        config.add(RepoEntry {
            slug: slug.to_string(),
            path: PathBuf::from("/src/widgets"),
        });
        config
    }

    #[test]
    fn green_mergeable_ready_pr_at_the_queued_commit_merges() {
        let ready = pr(7);
        assert_eq!(decide(&entry(), Seen::Open(&ready)), Verdict::Merge(&ready));
    }

    #[test]
    fn building_or_unknown_mergeability_keeps_waiting() {
        let building = Pr {
            rollup: Rollup::Pending,
            ..pr(7)
        };
        let unknown = Pr {
            mergeable: Mergeable::Unknown,
            ..pr(7)
        };
        let both = Pr {
            rollup: Rollup::Pending,
            mergeable: Mergeable::Unknown,
            ..pr(7)
        };
        for waiting in [&building, &unknown, &both] {
            assert_eq!(decide(&entry(), Seen::Open(waiting)), Verdict::Wait);
        }
    }

    #[test]
    fn moved_head_failure_conflict_draft_and_no_checks_drop() {
        let moved = Pr {
            head_sha: "def".to_string(),
            ..pr(7)
        };
        let failed = Pr {
            rollup: Rollup::Failure,
            ..pr(7)
        };
        let conflict = Pr {
            mergeable: Mergeable::Conflicting,
            ..pr(7)
        };
        let draft = Pr {
            is_draft: true,
            ..pr(7)
        };
        let unchecked = Pr {
            rollup: Rollup::None,
            ..pr(7)
        };
        for dropped in [&moved, &failed, &conflict, &draft, &unchecked] {
            assert_eq!(decide(&entry(), Seen::Open(dropped)), Verdict::Drop);
        }
    }

    #[test]
    fn settled_problems_drop_even_while_something_else_is_pending() {
        let moved_building = Pr {
            head_sha: "def".to_string(),
            rollup: Rollup::Pending,
            ..pr(7)
        };
        let conflict_building = Pr {
            mergeable: Mergeable::Conflicting,
            rollup: Rollup::Pending,
            ..pr(7)
        };
        let failed_unknown = Pr {
            rollup: Rollup::Failure,
            mergeable: Mergeable::Unknown,
            ..pr(7)
        };
        for dropped in [&moved_building, &conflict_building, &failed_unknown] {
            assert_eq!(decide(&entry(), Seen::Open(dropped)), Verdict::Drop);
        }
    }

    #[test]
    fn retargeted_or_unapproved_work_cannot_land_from_a_local_wait() {
        let mut ready = pr(7);
        ready.integration.base_ref = "feature".into();
        assert_eq!(decide(&entry(), Seen::Open(&ready)), Verdict::Drop);
        let mut ready = pr(7);
        ready.review = Review::ChangesRequested;
        assert_eq!(decide(&entry(), Seen::Open(&ready)), Verdict::Drop);
        assert_eq!(
            decide(
                &entry(),
                Seen::NotOpen {
                    listed: 100,
                    open: 101
                }
            ),
            Verdict::Wait
        );
    }

    #[test]
    fn missing_pr_drops_but_an_unresolved_repository_waits() {
        let gone = Seen::NotOpen { listed: 0, open: 0 };
        assert_eq!(decide(&entry(), gone), Verdict::Drop);
        assert_eq!(decide(&entry(), Seen::Untracked), Verdict::Drop);
        assert_eq!(decide(&entry(), Seen::Unresolved), Verdict::Wait);
    }

    #[test]
    fn observation_distinguishes_untracked_unresolved_closed_and_open() {
        let with_pr = state(vec![pr(7)]);
        let without_pr = state(vec![pr(8)]);
        let config = tracking("Acme/Widgets");
        assert_eq!(
            observe(&entry(), &Config::default(), &with_pr),
            Seen::Untracked
        );
        assert_eq!(
            observe(&entry(), &config, &with_pr),
            Seen::Open(&with_pr.repos[0].prs[0])
        );
        assert_eq!(
            observe(&entry(), &config, &without_pr),
            Seen::NotOpen { listed: 1, open: 1 }
        );
        let empty = State {
            repos: Vec::new(),
            ..with_pr.clone()
        };
        assert_eq!(observe(&entry(), &config, &empty), Seen::Unresolved);
    }

    #[test]
    fn drop_line_records_what_was_seen() {
        let moved = Pr {
            head_sha: "def".to_string(),
            rollup: Rollup::Pending,
            ..pr(7)
        };
        let line = observed(describe("queue_drop", &entry()), Seen::Open(&moved));
        assert_eq!(
            line.text(),
            "event=queue_drop slug=acme/widgets number=7 queued_sha=abc head_sha=def rollup=pending mergeable=mergeable is_draft=false"
        );
    }

    #[test]
    fn queued_flag_follows_the_queue() {
        let mut state = state(vec![pr(7), pr(8)]);
        mark_queued(&mut state.repos, &[entry()]);
        let flags: Vec<bool> = state.repos[0].prs.iter().map(|pr| pr.queued).collect();
        assert_eq!(flags, [true, false]);
        mark_queued(&mut state.repos, &[]);
        assert!(state.repos[0].prs.iter().all(|pr| !pr.queued));
    }
}
