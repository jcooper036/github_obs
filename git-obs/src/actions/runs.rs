use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Local, TimeDelta, Utc};
use serde::Deserialize;

use super::term::{self, BOLD, GREEN, GREY, Key, RED, YELLOW, paint};
use crate::gh;
use crate::home::Home;
use crate::state::State;

const REFRESH: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunRow {
    database_id: u64,
    workflow_name: String,
    status: String,
    #[serde(default)]
    conclusion: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub conclusion: String,
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
}

fn real(time: DateTime<Utc>) -> Option<DateTime<Utc>> {
    (time.year() > 1970).then_some(time)
}

impl Job {
    pub fn started(&self) -> Option<DateTime<Utc>> {
        real(self.started_at)
    }

    pub fn completed(&self) -> Option<DateTime<Utc>> {
        real(self.completed_at).filter(|_| self.status == "completed")
    }

    pub fn active(&self) -> bool {
        self.status != "completed"
    }

    pub fn duration(&self, now: DateTime<Utc>) -> Option<TimeDelta> {
        let started = self.started()?;
        Some(self.completed().unwrap_or(now) - started)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workflow {
    pub name: String,
    pub status: String,
    pub conclusion: String,
    pub jobs: Vec<Job>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timeline {
    pub slug: String,
    pub branch: String,
    pub sha: String,
    pub workflows: Vec<Workflow>,
}

impl Timeline {
    fn jobs(&self) -> impl Iterator<Item = &Job> {
        self.workflows.iter().flat_map(|workflow| &workflow.jobs)
    }

    pub fn active(&self) -> bool {
        self.workflows
            .iter()
            .any(|workflow| workflow.status != "completed")
            || self.jobs().any(Job::active)
    }

    pub fn elapsed(&self, now: DateTime<Utc>) -> Option<TimeDelta> {
        let first = self.jobs().filter_map(Job::started).min()?;
        let last = if self.active() {
            now
        } else {
            self.jobs().filter_map(Job::completed).max()?
        };
        Some(last - first)
    }
}

pub fn parse_jobs(json: &str) -> Result<Vec<Job>> {
    #[derive(Deserialize)]
    struct Reply {
        jobs: Vec<Job>,
    }
    let reply: Reply = serde_json::from_str(json).context("parsing gh run view output")?;
    Ok(reply.jobs)
}

fn newest_per_workflow(rows: Vec<RunRow>) -> Vec<RunRow> {
    let mut seen = BTreeSet::new();
    rows.into_iter()
        .filter(|row| seen.insert(row.workflow_name.clone()))
        .collect()
}

fn trunk(home: &Home, slug: &str) -> Result<(String, String)> {
    let known = State::load(&home.state_path())?
        .and_then(|state| state.repo(slug).map(|repo| repo.trunk.clone()))
        .filter(|trunk| !trunk.branch.is_empty() && !trunk.sha.is_empty());
    if let Some(trunk) = known {
        return Ok((trunk.branch, trunk.sha));
    }
    let branch = gh::run(&["api", &format!("repos/{slug}"), "--jq", ".default_branch"])?;
    let sha = gh::run(&[
        "api",
        &format!("repos/{slug}/commits/{branch}"),
        "--jq",
        ".sha",
    ])?;
    Ok((branch, sha))
}

pub fn fetch(slug: &str, branch: &str, sha: &str) -> Result<Timeline> {
    let listing = gh::run(&[
        "run",
        "list",
        "-R",
        slug,
        "--branch",
        branch,
        "--commit",
        sha,
        "--limit",
        "50",
        "--json",
        "databaseId,workflowName,status,conclusion",
    ])?;
    let rows: Vec<RunRow> = serde_json::from_str(&listing).context("parsing gh run list output")?;
    let workflows = newest_per_workflow(rows)
        .into_iter()
        .map(|row| {
            let id = row.database_id.to_string();
            let jobs = parse_jobs(&gh::run(&[
                "run", "view", &id, "-R", slug, "--json", "jobs",
            ])?)?;
            Ok(Workflow {
                name: row.workflow_name,
                status: row.status,
                conclusion: row.conclusion,
                jobs,
            })
        })
        .collect::<Result<Vec<Workflow>>>()?;
    Ok(Timeline {
        slug: slug.to_string(),
        branch: branch.to_string(),
        sha: sha.to_string(),
        workflows,
    })
}

pub fn format_duration(delta: TimeDelta) -> String {
    let total = delta.num_seconds().max(0);
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}h {minutes:02}m {seconds:02}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

fn status_word<'a>(status: &'a str, conclusion: &'a str) -> &'a str {
    if status == "completed" && !conclusion.is_empty() {
        conclusion
    } else {
        status
    }
}

fn status_colour(word: &str) -> &'static str {
    match word {
        "success" => GREEN,
        "failure" | "timed_out" | "startup_failure" | "action_required" => RED,
        "in_progress" => YELLOW,
        _ => GREY,
    }
}

fn status_cell(status: &str, conclusion: &str) -> String {
    let word = status_word(status, conclusion);
    paint(status_colour(word), &format!("{word:<12}"))
}

fn job_line(job: &Job, width: usize, now: DateTime<Utc>) -> String {
    let started = job.started().map_or_else(
        || "--:--:--".to_string(),
        |time| time.with_timezone(&Local).format("%H:%M:%S").to_string(),
    );
    let duration = job.duration(now).map(format_duration).unwrap_or_default();
    format!(
        "  {} {:<width$}  {started}  {duration}",
        status_cell(&job.status, &job.conclusion),
        job.name
    )
}

pub fn render(timeline: &Timeline, now: DateTime<Utc>) -> Vec<String> {
    let width = timeline
        .jobs()
        .map(|job| job.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut lines = vec![
        format!(
            "{} {} @ {}",
            paint(BOLD, &timeline.slug),
            timeline.branch,
            timeline.sha
        ),
        String::new(),
    ];
    if timeline.workflows.is_empty() {
        lines.push(paint(GREY, "no workflow runs for this commit"));
    }
    for workflow in &timeline.workflows {
        lines.push(format!(
            "{} {}",
            paint(BOLD, &workflow.name),
            status_cell(&workflow.status, &workflow.conclusion)
        ));
        lines.extend(workflow.jobs.iter().map(|job| job_line(job, width, now)));
    }
    if let Some(elapsed) = timeline.elapsed(now) {
        lines.push(String::new());
        lines.push(format!("elapsed {}", format_duration(elapsed)));
    }
    lines
}

fn draw(timeline: &Timeline) -> Result<()> {
    if term::interactive() {
        term::clear()?;
    }
    for line in render(timeline, Utc::now()) {
        println!("{line}");
    }
    let refresh = if timeline.active() {
        "refreshes every 5 s; "
    } else {
        ""
    };
    println!();
    println!(
        "{}",
        paint(GREY, &format!("{refresh}q, Esc or Enter closes"))
    );
    Ok(())
}

fn watch(slug: &str, branch: &str, sha: &str) -> Result<()> {
    loop {
        let timeline = fetch(slug, branch, sha)?;
        draw(&timeline)?;
        if !term::interactive() {
            return Ok(());
        }
        let timeout = timeline.active().then_some(REFRESH);
        if let Some(Key::Char('q') | Key::Esc | Key::Enter) = term::read_key(timeout)? {
            return Ok(());
        }
    }
}

pub fn run(home: &Home, slug: &str) -> Result<()> {
    let (branch, sha) = trunk(home, slug)?;
    watch(slug, &branch, &sha)
}

pub fn run_pr(slug: &str, number: u64) -> Result<()> {
    let id = number.to_string();
    let head = |field: &str| {
        let query = format!(".{field}");
        gh::run(&[
            "pr", "view", &id, "-R", slug, "--json", field, "--jq", &query,
        ])
    };
    watch(slug, &head("headRefName")?, &head("headRefOid")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOBS: &str = r#"{"jobs":[
        {"completedAt":"2026-03-01T10:02:05Z","conclusion":"success","databaseId":1,"name":"build","startedAt":"2026-03-01T10:00:00Z","status":"completed","steps":[],"url":"https://example.test/1"},
        {"completedAt":"0001-01-01T00:00:00Z","conclusion":"","databaseId":2,"name":"test","startedAt":"2026-03-01T10:02:10Z","status":"in_progress","steps":[],"url":"https://example.test/2"},
        {"completedAt":"0001-01-01T00:00:00Z","conclusion":"","databaseId":3,"name":"deploy","startedAt":"0001-01-01T00:00:00Z","status":"queued","steps":[],"url":"https://example.test/3"}
    ]}"#;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn timeline(workflows: Vec<Workflow>) -> Timeline {
        Timeline {
            slug: "acme/widgets".to_string(),
            branch: "main".to_string(),
            sha: "abc123".to_string(),
            workflows,
        }
    }

    fn workflow(name: &str, status: &str, conclusion: &str, jobs: Vec<Job>) -> Workflow {
        Workflow {
            name: name.to_string(),
            status: status.to_string(),
            conclusion: conclusion.to_string(),
            jobs,
        }
    }

    #[test]
    fn job_durations_follow_their_state() {
        let jobs = parse_jobs(JOBS).unwrap();
        let now = at("2026-03-01T10:03:10Z");
        let durations: Vec<Option<String>> = jobs
            .iter()
            .map(|job| job.duration(now).map(format_duration))
            .collect();
        assert_eq!(
            durations,
            [Some("2m 05s".to_string()), Some("1m 00s".to_string()), None]
        );
        assert!(!jobs[0].active() && jobs[1].active() && jobs[2].active());
    }

    #[test]
    fn elapsed_runs_to_now_while_active_and_to_the_last_job_when_done() {
        let mut jobs = parse_jobs(JOBS).unwrap();
        let now = at("2026-03-01T10:10:00Z");
        let building = timeline(vec![workflow("ci", "in_progress", "", jobs.clone())]);
        assert!(building.active());
        assert_eq!(
            building.elapsed(now).map(format_duration).as_deref(),
            Some("10m 00s")
        );

        jobs.truncate(1);
        let done = timeline(vec![workflow("ci", "completed", "success", jobs)]);
        assert!(!done.active());
        assert_eq!(
            done.elapsed(now).map(format_duration).as_deref(),
            Some("2m 05s")
        );
        assert_eq!(timeline(Vec::new()).elapsed(now), None);
    }

    #[test]
    fn jobs_are_listed_under_their_workflow() {
        let jobs = parse_jobs(JOBS).unwrap();
        let lint = Job {
            name: "lint".to_string(),
            ..jobs[0].clone()
        };
        let timeline = timeline(vec![
            workflow("ci", "in_progress", "", jobs),
            workflow("checks", "completed", "failure", vec![lint]),
        ]);
        let lines = render(&timeline, at("2026-03-01T10:03:10Z"));
        let find = |needle: &str| lines.iter().position(|line| line.contains(needle)).unwrap();
        assert!(lines[0].contains("acme/widgets") && lines[0].contains("abc123"));
        assert!(find("ci") < find("build"));
        assert!(find("build") < find("test") && find("test") < find("deploy"));
        assert!(find("deploy") < find("checks") && find("checks") < find("lint"));
        assert!(lines[find("checks")].contains("failure"));
        assert!(
            lines[find("build")].contains("success") && lines[find("build")].contains("2m 05s")
        );
        assert!(lines[find("deploy")].contains("queued"));
        assert!(lines.last().unwrap().contains("elapsed 3m 10s"));
    }

    #[test]
    fn only_the_newest_run_of_a_workflow_is_kept() {
        let row = |id: u64, name: &str| RunRow {
            database_id: id,
            workflow_name: name.to_string(),
            status: "completed".to_string(),
            conclusion: "success".to_string(),
        };
        let kept: Vec<u64> = newest_per_workflow(vec![row(9, "ci"), row(8, "docs"), row(7, "ci")])
            .iter()
            .map(|row| row.database_id)
            .collect();
        assert_eq!(kept, [9, 8]);
    }

    #[test]
    fn durations_format_by_magnitude() {
        assert_eq!(format_duration(TimeDelta::seconds(7)), "7s");
        assert_eq!(format_duration(TimeDelta::seconds(3723)), "1h 02m 03s");
        assert_eq!(format_duration(TimeDelta::seconds(-4)), "0s");
    }
}
