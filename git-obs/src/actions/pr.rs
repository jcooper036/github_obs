use std::collections::BTreeMap;
use std::thread;

use anyhow::{Context, Result};
use serde::Deserialize;

use super::manifest::{self, FileChange};
use super::term::{BLUE, BOLD, CYAN, GREEN, GREY, RED, YELLOW, paint};
use crate::gh;
use crate::state::{Dot, Group, Mergeable, Pr, Review, Rollup};

const VIEW_FIELDS: &str = "files,headRefOid,headRefName,baseRefName,isDraft,mergeable,\
     reviewDecision,statusCheckRollup,author,title";

const CHECKS_QUERY: &str = "query($owner:String!,$name:String!,$number:Int!){\
repository(owner:$owner,name:$name){autoMergeAllowed pullRequest(number:$number){\
commits(last:1){nodes{commit{statusCheckRollup{state contexts(first:100){nodes{__typename \
... on CheckRun{status isRequired(pullRequestNumber:$number)} \
... on StatusContext{state isRequired(pullRequestNumber:$number)}}}}}}}}}}";

#[derive(Debug, Clone, Deserialize)]
struct Author {
    login: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Check {
    status: String,
    conclusion: String,
    state: String,
}

impl Check {
    fn word(&self) -> String {
        [&self.state, &self.conclusion, &self.status]
            .into_iter()
            .find(|word| !word.is_empty())
            .map_or_else(|| "unknown".to_string(), |word| word.to_lowercase())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct View {
    title: String,
    author: Author,
    head_ref_oid: String,
    head_ref_name: String,
    #[serde(default)]
    base_ref_name: String,
    is_draft: bool,
    mergeable: String,
    #[serde(default)]
    review_decision: String,
    #[serde(default)]
    files: Vec<FileChange>,
    #[serde(default)]
    status_check_rollup: Vec<Check>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct CheckContext {
    status: Option<String>,
    state: Option<String>,
    is_required: bool,
}

impl CheckContext {
    fn pending(&self) -> bool {
        let running = self
            .status
            .as_deref()
            .is_some_and(|status| status != "COMPLETED");
        running || matches!(self.state.as_deref(), Some("PENDING" | "EXPECTED"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checks {
    pub rollup: Rollup,
    pub required_pending: bool,
    pub auto_merge_allowed: bool,
}

pub fn parse_checks(json: &str) -> Result<Checks> {
    let reply: serde_json::Value =
        serde_json::from_str(json).context("parsing the check query reply")?;
    let repository = &reply["data"]["repository"];
    let auto_merge_allowed = repository["autoMergeAllowed"]
        .as_bool()
        .context("the check query reply has no autoMergeAllowed")?;
    let summary = &repository["pullRequest"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"];
    let rollup = match summary["state"].as_str() {
        Some("SUCCESS") => Rollup::Success,
        Some("FAILURE" | "ERROR") => Rollup::Failure,
        Some("PENDING" | "EXPECTED") => Rollup::Pending,
        _ => Rollup::None,
    };
    let contexts: Vec<CheckContext> = match summary["contexts"]["nodes"].clone() {
        serde_json::Value::Null => Vec::new(),
        nodes => serde_json::from_value(nodes).context("reading the check contexts")?,
    };
    Ok(Checks {
        rollup,
        required_pending: contexts
            .iter()
            .any(|context| context.is_required && context.pending()),
        auto_merge_allowed,
    })
}

#[derive(Debug, Clone)]
pub struct LivePr {
    pub pr: Pr,
    pub files: Vec<FileChange>,
    pub checks: Checks,
    pub viewer: String,
    pub base_ref: String,
    check_words: BTreeMap<String, usize>,
    mergeable_word: String,
    review_word: String,
}

impl LivePr {
    pub fn author_is_viewer(&self) -> bool {
        self.pr.author.eq_ignore_ascii_case(&self.viewer)
    }
}

fn build(number: u64, view: View, checks: Checks, viewer: String) -> LivePr {
    let mut check_words = BTreeMap::new();
    for check in &view.status_check_rollup {
        *check_words.entry(check.word()).or_insert(0) += 1;
    }
    let pr = Pr {
        number,
        title: view.title,
        author: view.author.login,
        url: String::new(),
        head_ref: view.head_ref_name,
        head_sha: view.head_ref_oid,
        is_draft: view.is_draft,
        mergeable: match view.mergeable.as_str() {
            "MERGEABLE" => Mergeable::Mergeable,
            "CONFLICTING" => Mergeable::Conflicting,
            _ => Mergeable::Unknown,
        },
        review: match view.review_decision.as_str() {
            "APPROVED" => Review::Approved,
            "CHANGES_REQUESTED" => Review::ChangesRequested,
            "REVIEW_REQUIRED" => Review::Required,
            _ => Review::None,
        },
        rollup: checks.rollup,
        group: Group::Other,
        queued: false,
        integration: Default::default(),
    };
    LivePr {
        pr,
        files: view.files,
        checks,
        viewer,
        base_ref: view.base_ref_name,
        check_words,
        mergeable_word: view.mergeable,
        review_word: view.review_decision,
    }
}

pub fn parse(number: u64, view_json: &str, checks_json: &str, viewer: &str) -> Result<LivePr> {
    let view: View = serde_json::from_str(view_json).context("parsing gh pr view output")?;
    let checks = parse_checks(checks_json)?;
    Ok(build(number, view, checks, viewer.to_string()))
}

pub fn fetch(slug: &str, number: u64) -> Result<LivePr> {
    let (owner, name) = slug
        .split_once('/')
        .with_context(|| format!("{slug} is not OWNER/NAME"))?;
    let id = number.to_string();
    let owner = format!("owner={owner}");
    let name = format!("name={name}");
    let number_field = format!("number={number}");
    let query = format!("query={CHECKS_QUERY}");
    let (viewer, view, checks) = thread::scope(|scope| {
        let viewer = scope.spawn(|| gh::run(&["api", "user", "--jq", ".login"]));
        let view = scope.spawn(|| gh::run(&["pr", "view", &id, "-R", slug, "--json", VIEW_FIELDS]));
        let checks = gh::run(&[
            "api",
            "graphql",
            "-f",
            &owner,
            "-f",
            &name,
            "-F",
            &number_field,
            "-f",
            &query,
        ]);
        let joined = "a gh call panicked";
        (
            viewer.join().expect(joined),
            view.join().expect(joined),
            checks,
        )
    });
    parse(number, &view?, &checks?, &viewer?)
}

pub fn dot_words(dot: Dot) -> &'static str {
    match dot {
        Dot::Conflict => "merge conflict",
        Dot::Draft => "draft",
        Dot::Failing => "checks failing",
        Dot::ChangesRequested => "changes requested",
        Dot::Building => "checks running",
        Dot::Approved => "approved",
        Dot::Passing => "checks passing",
    }
}

fn dot_colour(dot: Dot) -> &'static str {
    match dot {
        Dot::Conflict | Dot::Building => YELLOW,
        Dot::Draft => BOLD,
        Dot::Failing | Dot::ChangesRequested => RED,
        Dot::Approved => BLUE,
        Dot::Passing => GREEN,
    }
}

fn or_none(word: &str) -> &str {
    if word.is_empty() { "none" } else { word }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn checks_line(live: &LivePr) -> String {
    if live.check_words.is_empty() {
        return "none".to_string();
    }
    live.check_words
        .iter()
        .map(|(word, count)| format!("{count} {word}"))
        .collect::<Vec<String>>()
        .join(", ")
}

pub fn header(slug: &str, live: &LivePr) -> Vec<String> {
    let pr = &live.pr;
    let dot = pr.dot();
    let label = |name: &str| paint(GREY, &format!("{name:<11}"));
    vec![
        format!(
            "{} {}",
            paint(CYAN, &format!("{slug}#{}", pr.number)),
            paint(BOLD, &pr.title)
        ),
        format!("{}{}", label("author"), pr.author),
        format!(
            "{}{}",
            label("state"),
            paint(dot_colour(dot), dot_words(dot))
        ),
        format!(
            "{}mergeable {}, review {}",
            label("github"),
            or_none(&live.mergeable_word),
            or_none(&live.review_word)
        ),
        format!(
            "{}{} (required check pending: {}; repository allows auto-merge: {})",
            label("checks"),
            checks_line(live),
            yes_no(live.checks.required_pending),
            yes_no(live.checks.auto_merge_allowed)
        ),
        format!("{}{} @ {}", label("head"), pr.head_ref, pr.head_sha),
        format!("{}{}", label("base"), live.base_ref),
    ]
}

pub fn show(slug: &str, live: &LivePr) {
    for line in header(slug, live) {
        println!("{line}");
    }
    println!();
    for line in manifest::render(&manifest::group(&live.files)) {
        println!("{line}");
    }
    println!();
}

#[cfg(test)]
pub mod fixtures {
    pub const VIEW: &str = r#"{
        "author":{"id":"U_1","is_bot":false,"login":"ada","name":"Ada"},
        "files":[
            {"path":"src/lib.rs","additions":14,"deletions":5,"changeType":"MODIFIED"},
            {"path":"README.md","additions":2,"deletions":0,"changeType":"MODIFIED"}
        ],
        "headRefName":"fix/login",
        "headRefOid":"0123456789abcdef0123456789abcdef01234567",
        "isDraft":false,
        "mergeable":"MERGEABLE",
        "reviewDecision":"",
        "statusCheckRollup":[
            {"__typename":"CheckRun","conclusion":"SUCCESS","name":"lint","status":"COMPLETED"},
            {"__typename":"CheckRun","conclusion":"","name":"build","status":"IN_PROGRESS"},
            {"__typename":"StatusContext","context":"deploy/preview","state":"PENDING"}
        ],
        "title":"Fix the login form"
    }"#;

    pub fn checks(state: &str, auto_merge: bool, build_required: bool) -> String {
        format!(
            r#"{{"data":{{"repository":{{"autoMergeAllowed":{auto_merge},"pullRequest":{{"commits":{{"nodes":[{{"commit":{{"statusCheckRollup":{{"state":"{state}","contexts":{{"nodes":[
                {{"__typename":"CheckRun","status":"COMPLETED","isRequired":true}},
                {{"__typename":"CheckRun","status":"IN_PROGRESS","isRequired":{build_required}}},
                {{"__typename":"StatusContext","state":"PENDING","isRequired":false}}
            ]}}}}}}}}]}}}}}}}}}}"#
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{VIEW, checks};
    use super::*;

    #[test]
    fn a_pending_check_counts_only_when_required() {
        let required = parse_checks(&checks("PENDING", true, true)).unwrap();
        assert_eq!(
            required,
            Checks {
                rollup: Rollup::Pending,
                required_pending: true,
                auto_merge_allowed: true
            }
        );
        let optional = parse_checks(&checks("PENDING", false, false)).unwrap();
        assert!(!optional.required_pending && !optional.auto_merge_allowed);
    }

    #[test]
    fn a_commit_without_checks_has_no_rollup() {
        let json = r#"{"data":{"repository":{"autoMergeAllowed":false,"pullRequest":{"commits":{"nodes":[{"commit":{"statusCheckRollup":null}}]}}}}}"#;
        let checks = parse_checks(json).unwrap();
        assert_eq!(checks.rollup, Rollup::None);
        assert!(!checks.required_pending);
    }

    #[test]
    fn live_data_decides_the_dot_and_the_author_match() {
        let building = parse(42, VIEW, &checks("PENDING", true, true), "Ada").unwrap();
        assert_eq!(building.pr.dot(), Dot::Building);
        assert!(building.author_is_viewer());
        assert_eq!(building.pr.head_ref, "fix/login");

        let failing = parse(42, VIEW, &checks("FAILURE", true, false), "grace").unwrap();
        assert_eq!(failing.pr.dot(), Dot::Failing);
        assert!(!failing.author_is_viewer());

        let conflicted = VIEW.replace("\"MERGEABLE\"", "\"CONFLICTING\"");
        let conflict = parse(42, &conflicted, &checks("SUCCESS", true, false), "grace").unwrap();
        assert_eq!(conflict.pr.dot(), Dot::Conflict);
    }

    #[test]
    fn the_header_names_title_author_state_and_head() {
        let live = parse(42, VIEW, &checks("PENDING", false, true), "grace").unwrap();
        let text = header("acme/widgets", &live).join("\n");
        assert!(text.contains("acme/widgets#42"));
        assert!(text.contains("Fix the login form"));
        assert!(text.contains("ada"));
        assert!(text.contains("checks running"));
        assert!(text.contains("1 in_progress, 1 pending, 1 success"));
        assert!(text.contains("required check pending: yes"));
        assert!(text.contains("fix/login @ 0123456789abcdef0123456789abcdef01234567"));
    }
}
