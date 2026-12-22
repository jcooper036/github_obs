use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::short_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rollup {
    Success,
    Failure,
    Pending,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mergeable {
    Mergeable,
    Conflicting,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Review {
    Approved,
    ChangesRequested,
    Required,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Mine,
    RevReq,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dot {
    Conflict,
    Draft,
    Failing,
    ChangesRequested,
    Building,
    Approved,
    Passing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrunkDot {
    Failing,
    Building,
    Passing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stack {
    pub number: u64,
    pub size: u32,
    #[serde(alias = "baseRefName")]
    pub base_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub position: u32,
    pub state: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Integration {
    pub base_ref: String,
    pub same_repo: bool,
    pub stack: Option<Stack>,
    pub stack_position: Option<u32>,
    pub merge_queue_enabled: bool,
    pub merge_queue_entry: Option<QueueEntry>,
    pub auto_merge_enabled_at: Option<String>,
}

impl Integration {
    pub fn target(&self) -> &str {
        self.stack
            .as_ref()
            .map_or(&self.base_ref, |stack| &stack.base_ref)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pr {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub url: String,
    pub head_ref: String,
    pub head_sha: String,
    pub is_draft: bool,
    pub mergeable: Mergeable,
    pub review: Review,
    pub rollup: Rollup,
    pub group: Group,
    pub queued: bool,
    #[serde(default)]
    pub integration: Integration,
}

impl Pr {
    pub fn dot(&self) -> Dot {
        if self.mergeable == Mergeable::Conflicting {
            return Dot::Conflict;
        }
        if self.is_draft {
            return Dot::Draft;
        }
        match (self.rollup, self.review) {
            (Rollup::Failure, _) => Dot::Failing,
            (_, Review::ChangesRequested) => Dot::ChangesRequested,
            (Rollup::Pending, _) => Dot::Building,
            (_, Review::Approved) => Dot::Approved,
            _ => Dot::Passing,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trunk {
    pub branch: String,
    pub sha: String,
    pub rollup: Rollup,
}

impl Trunk {
    pub fn dot(&self) -> TrunkDot {
        match self.rollup {
            Rollup::Failure => TrunkDot::Failing,
            Rollup::Pending => TrunkDot::Building,
            Rollup::Success => TrunkDot::Passing,
            Rollup::None => TrunkDot::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub slug: String,
    pub path: PathBuf,
    pub trunk: Trunk,
    pub issues_open: u32,
    pub prs_open: u32,
    pub prs: Vec<Pr>,
}

impl Repo {
    pub fn name(&self) -> &str {
        short_name(&self.slug)
    }

    pub fn prs_ready(&self) -> usize {
        self.prs.iter().filter(|pr| !pr.is_draft).count()
    }

    pub fn group(&self, group: Group) -> impl Iterator<Item = &Pr> {
        self.prs.iter().filter(move |pr| pr.group == group)
    }

    pub fn pr(&self, number: u64) -> Option<&Pr> {
        self.prs.iter().find(|pr| pr.number == number)
    }

    pub fn branch_parent(&self, child: &Pr) -> Option<&Pr> {
        let link = &child.integration;
        if !link.same_repo
            || link.stack.is_some()
            || link.base_ref.is_empty()
            || link.base_ref == self.trunk.branch
        {
            return None;
        }
        let mut parents = self.prs.iter().filter(|pr| {
            pr.number != child.number && pr.integration.same_repo && pr.head_ref == link.base_ref
        });
        let parent = parents.next()?;
        parents.next().is_none().then_some(parent)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    pub graphql_points_last_hour: u32,
    pub rest_requests_last_hour: u32,
    pub hourly_budget: u32,
    pub throttled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub viewer: String,
    pub fetched_at: DateTime<Utc>,
    pub checked_at: DateTime<Utc>,
    pub repos: Vec<Repo>,
    pub usage: Usage,
}

impl State {
    pub fn load(path: &Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let state =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        Ok(Some(state))
    }

    pub fn store(&self, path: &Path) -> Result<()> {
        let staging = path.with_extension("json.tmp");
        let text = serde_json::to_string(self).context("serializing the state")?;
        fs::write(&staging, text).with_context(|| format!("writing {}", staging.display()))?;
        fs::rename(&staging, path).with_context(|| format!("replacing {}", path.display()))
    }

    pub fn repo(&self, slug: &str) -> Option<&Repo> {
        self.repos
            .iter()
            .find(|repo| repo.slug.eq_ignore_ascii_case(slug))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(is_draft: bool, mergeable: Mergeable, review: Review, rollup: Rollup) -> Pr {
        Pr {
            number: 1,
            title: String::new(),
            author: String::new(),
            url: String::new(),
            head_ref: String::new(),
            head_sha: String::new(),
            is_draft,
            mergeable,
            review,
            rollup,
            group: Group::Mine,
            queued: false,
            integration: Integration::default(),
        }
    }

    #[test]
    fn old_local_queue_marks_do_not_become_github_entries() {
        let mut old = serde_json::to_value(pr(
            false,
            Mergeable::Mergeable,
            Review::Approved,
            Rollup::Pending,
        ))
        .unwrap();
        old.as_object_mut().unwrap().remove("integration");
        old["queued"] = true.into();
        let cached: Pr = serde_json::from_value(old).unwrap();
        assert!(cached.queued);
        assert_eq!(cached.integration, Integration::default());
    }

    #[test]
    fn problems_outrank_approval() {
        let ok = Mergeable::Mergeable;
        assert_eq!(
            pr(
                false,
                Mergeable::Conflicting,
                Review::Approved,
                Rollup::Success
            )
            .dot(),
            Dot::Conflict
        );
        assert_eq!(
            pr(false, ok, Review::Approved, Rollup::Failure).dot(),
            Dot::Failing
        );
        assert_eq!(
            pr(false, ok, Review::ChangesRequested, Rollup::Pending).dot(),
            Dot::ChangesRequested
        );
        assert_eq!(
            pr(false, ok, Review::Approved, Rollup::Pending).dot(),
            Dot::Building
        );
        assert_eq!(
            pr(false, ok, Review::Approved, Rollup::Success).dot(),
            Dot::Approved
        );
    }

    #[test]
    fn draft_hides_build_state_but_not_conflicts() {
        let ok = Mergeable::Mergeable;
        assert_eq!(
            pr(true, ok, Review::None, Rollup::Failure).dot(),
            Dot::Draft
        );
        assert_eq!(
            pr(true, ok, Review::None, Rollup::Success).dot(),
            Dot::Draft
        );
        assert_eq!(
            pr(true, Mergeable::Conflicting, Review::None, Rollup::Success).dot(),
            Dot::Conflict
        );
    }

    #[test]
    fn ready_without_checks_counts_as_passing() {
        assert_eq!(
            pr(false, Mergeable::Unknown, Review::Required, Rollup::None).dot(),
            Dot::Passing
        );
    }
}
