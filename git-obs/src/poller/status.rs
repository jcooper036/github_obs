use chrono::{DateTime, Utc};

use crate::state::{Group, Pr, Repo, State, TrunkDot};

const HEADER: [&str; 6] = ["REPO", "TRUNK", "ISSUES", "PRS", "MYPRS", "REVREQ"];

fn trunk_word(dot: TrunkDot) -> &'static str {
    match dot {
        TrunkDot::Failing => "failing",
        TrunkDot::Building => "building",
        TrunkDot::Passing => "passing",
        TrunkDot::Unknown => "unknown",
    }
}

fn row(repo: &Repo) -> [String; 6] {
    let mine: Vec<&Pr> = repo.group(Group::Mine).collect();
    let mine_ready = mine.iter().filter(|pr| !pr.is_draft).count();
    [
        repo.name().to_string(),
        trunk_word(repo.trunk.dot()).to_string(),
        repo.issues_open.to_string(),
        format!("{}/{}", repo.prs_open, repo.prs_ready()),
        format!("{}/{}", mine.len(), mine_ready),
        repo.group(Group::RevReq).count().to_string(),
    ]
}

fn table(rows: &[[String; 6]]) -> String {
    let mut widths = HEADER.map(str::len);
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |cells: [&str; 6]| -> String {
        let padded: Vec<String> = cells
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        format!("{}\n", padded.join("  ").trim_end())
    };
    let mut text = line(HEADER);
    for row in rows {
        text.push_str(&line(row.each_ref().map(String::as_str)));
    }
    text
}

pub fn render(state: &State, now: DateTime<Utc>) -> String {
    let rows: Vec<[String; 6]> = state.repos.iter().map(row).collect();
    let usage = &state.usage;
    format!(
        "{}data age {}s (checked {}s ago)  graphql {}/{}  rest {}/{}  throttled {}\n",
        table(&rows),
        (now - state.fetched_at).num_seconds().max(0),
        (now - state.checked_at).num_seconds().max(0),
        usage.graphql_points_last_hour,
        usage.hourly_budget,
        usage.rest_requests_last_hour,
        usage.hourly_budget,
        if usage.throttled { "yes" } else { "no" },
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::{Duration, TimeZone};

    use super::*;
    use crate::state::{Mergeable, Review, Rollup, Trunk, Usage};

    fn pr(number: u64, group: Group, is_draft: bool) -> Pr {
        Pr {
            number,
            title: String::new(),
            author: String::new(),
            url: String::new(),
            head_ref: String::new(),
            head_sha: String::new(),
            is_draft,
            mergeable: Mergeable::Mergeable,
            review: Review::None,
            rollup: Rollup::Success,
            group,
            queued: false,
            integration: Default::default(),
        }
    }

    fn repo(slug: &str, rollup: Rollup, prs: Vec<Pr>) -> Repo {
        Repo {
            slug: slug.to_string(),
            path: PathBuf::from("/src"),
            trunk: Trunk {
                branch: "trunk".to_string(),
                sha: "aaa".to_string(),
                rollup,
            },
            issues_open: 12,
            prs_open: u32::try_from(prs.len()).unwrap(),
            prs,
        }
    }

    #[test]
    fn table_counts_groups_and_reports_age_and_budget() {
        let fetched_at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let state = State {
            viewer: "octo".to_string(),
            fetched_at,
            checked_at: fetched_at + Duration::seconds(40),
            repos: vec![
                repo(
                    "acme/widgets",
                    Rollup::Failure,
                    vec![
                        pr(1, Group::Mine, false),
                        pr(2, Group::Mine, true),
                        pr(3, Group::RevReq, false),
                        pr(4, Group::Other, true),
                    ],
                ),
                repo("acme/gears-and-cogs", Rollup::None, Vec::new()),
            ],
            usage: Usage {
                graphql_points_last_hour: 3,
                rest_requests_last_hour: 8,
                hourly_budget: 250,
                throttled: true,
            },
        };
        let expected = "\
REPO            TRUNK    ISSUES  PRS  MYPRS  REVREQ
widgets         failing  12      4/2  2/1    1
gears-and-cogs  unknown  12      0/0  0/0    0
data age 45s (checked 5s ago)  graphql 3/250  rest 8/250  throttled yes
";
        assert_eq!(render(&state, fetched_at + Duration::seconds(45)), expected);
    }
}
