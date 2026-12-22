use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use ureq::Agent;

use crate::config::RepoEntry;
use crate::gh;
use crate::state::{
    Group, Integration, Mergeable, Pr, QueueEntry, Repo, Review, Rollup, Stack, Trunk,
};

const API: &str = "https://api.github.com";
const USER_AGENT: &str = concat!("git-obs/", env!("CARGO_PKG_VERSION"));
const TIMEOUT: Duration = Duration::from_secs(20);
const ERROR_BODY_CHARS: usize = 300;
const REVIEW_REQUESTED: &str = "revreq";
const REVIEWED: &str = "reviewed";
const APP_PREFIX: &str = "app/";
const BOT_SUFFIX: &str = "[bot]";

const REPO_FIELDS: &str = "defaultBranchRef { name target { ... on Commit { oid statusCheckRollup { state } } } } \
issues(states: OPEN) { totalCount } \
pullRequests(states: OPEN, first: 100, orderBy: {field: CREATED_AT, direction: ASC}) { totalCount nodes { \
number title url isDraft mergeable reviewDecision headRefOid headRefName author { login } statusCheckRollup { state }";

pub(crate) const INTEGRATION_FIELDS: &str = "baseRefName isCrossRepository \
stack { number size baseRefName } stackEntry { position } \
isMergeQueueEnabled mergeQueueEntry { position state } autoMergeRequest { enabledAt }";

const SEARCH_FIELDS: &str = "nodes { ... on PullRequest { number repository { nameWithOwner } } }";

pub struct Client {
    agent: Agent,
    token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conditional {
    pub status: u16,
    pub etag: Option<String>,
}

impl Client {
    pub fn connect() -> Result<Self> {
        let token = gh::token().context("finding a GitHub token")?;
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(TIMEOUT))
            .user_agent(USER_AGENT)
            .build()
            .into();
        let client = Self { agent, token };
        client.probe()?;
        Ok(client)
    }

    pub fn probe(&self) -> Result<()> {
        let reply = self.conditional("/rate_limit", None)?;
        if reply.status != 200 {
            bail!(
                "GitHub probe GET /rate_limit returned HTTP {}",
                reply.status
            );
        }
        Ok(())
    }

    pub fn conditional(&self, path: &str, etag: Option<&str>) -> Result<Conditional> {
        let mut request = self
            .agent
            .get(format!("{API}{path}"))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Accept", "application/vnd.github+json");
        if let Some(etag) = etag {
            request = request.header("If-None-Match", etag);
        }
        let response = request.call().with_context(|| format!("GET {path}"))?;
        let etag = response
            .headers()
            .get("etag")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        Ok(Conditional {
            status: response.status().as_u16(),
            etag,
        })
    }

    pub fn graphql(&self, query: &str) -> Result<Value> {
        let mut response = self
            .agent
            .post(format!("{API}/graphql"))
            .header("Authorization", format!("Bearer {}", self.token))
            .send_json(json!({ "query": query }))
            .context("POST /graphql")?;
        let status = response.status().as_u16();
        if status != 200 {
            let body = response.body_mut().read_to_string().unwrap_or_default();
            let shown: String = body.chars().take(ERROR_BODY_CHARS).collect();
            bail!("POST /graphql returned HTTP {status}: {shown}");
        }
        response
            .body_mut()
            .read_json()
            .context("decoding the GraphQL response")
    }
}

pub fn watch_paths(slug: &str) -> [String; 2] {
    [
        format!("/repos/{slug}/actions/runs?per_page=20"),
        format!("/repos/{slug}/pulls?state=open&per_page=100"),
    ]
}

fn literal(text: &str) -> String {
    Value::String(text.to_string()).to_string()
}

fn canonical(login: &str) -> String {
    let login = login.trim();
    let login = login.strip_prefix(APP_PREFIX).unwrap_or(login);
    let login = login.strip_suffix(BOT_SUFFIX).unwrap_or(login);
    login.to_ascii_lowercase()
}

pub fn same_login(left: &str, right: &str) -> bool {
    canonical(left) == canonical(right)
}

pub fn reviewer_qualifiers(viewer: &str, logins: &[String]) -> Vec<String> {
    let mut forms: Vec<String> = vec![viewer.to_string()];
    for login in logins {
        let login = login.trim();
        forms.push(login.to_string());
        if !login.starts_with(APP_PREFIX) {
            forms.push(format!("{APP_PREFIX}{login}"));
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    forms.retain(|form| !form.is_empty() && seen.insert(form.to_ascii_lowercase()));
    forms
}

fn search_field(alias: &str, scope: &str, qualifier: &str) -> String {
    let query = literal(&format!("is:pr is:open {scope} {qualifier}"));
    format!(" {alias}: search(type: ISSUE, first: 100, query: {query}) {{ {SEARCH_FIELDS} }}")
}

pub fn build_query(repos: &[RepoEntry], viewer: Option<&str>, logins: &[String]) -> String {
    let mut query = String::from("query { viewer { login } rateLimit { cost remaining limit }");
    let Some(viewer) = viewer else {
        query.push_str(" }");
        return query;
    };
    for (index, repo) in repos.iter().enumerate() {
        let (owner, name) = repo.slug.split_once('/').unwrap_or((&repo.slug, ""));
        query.push_str(&format!(
            " r{index}: repository(owner: {}, name: {}) {{ {REPO_FIELDS} {INTEGRATION_FIELDS} }} }} }}",
            literal(owner),
            literal(name)
        ));
    }
    if repos.is_empty() {
        query.push_str(" }");
        return query;
    }
    let scope = repos
        .iter()
        .map(|repo| format!("repo:{}", repo.slug))
        .collect::<Vec<_>>()
        .join(" ");
    query.push_str(&search_field(
        REVIEW_REQUESTED,
        &scope,
        &format!("review-requested:{viewer}"),
    ));
    for (index, form) in reviewer_qualifiers(viewer, logins).iter().enumerate() {
        query.push_str(&search_field(
            &format!("{REVIEWED}{index}"),
            &scope,
            &format!("reviewed-by:{form}"),
        ));
    }
    query.push_str(" }");
    query
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub viewer: String,
    pub repos: Vec<Repo>,
    pub cost: u32,
    pub remaining: u32,
    pub limit: u32,
    pub errors: Vec<String>,
}

#[derive(Deserialize)]
struct Envelope {
    data: Option<Map<String, Value>>,
    #[serde(default)]
    errors: Vec<ApiError>,
}

#[derive(Deserialize)]
struct ApiError {
    message: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    path: Vec<Value>,
}

impl ApiError {
    fn text(&self) -> String {
        let path = self
            .path
            .iter()
            .map(|part| {
                part.as_str()
                    .map_or_else(|| part.to_string(), str::to_string)
            })
            .collect::<Vec<_>>()
            .join(".");
        format!(
            "{} {path}: {}",
            self.kind.as_deref().unwrap_or("ERROR"),
            self.message
        )
    }
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
struct RateLimit {
    cost: u32,
    remaining: u32,
    limit: u32,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum StatusState {
    Success,
    Failure,
    Error,
    Pending,
    Expected,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum MergeableState {
    Mergeable,
    Conflicting,
    Unknown,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

#[derive(Deserialize)]
struct RollupNode {
    state: StatusState,
}

fn rollup(node: Option<&RollupNode>) -> Rollup {
    match node.map(|node| node.state) {
        Some(StatusState::Success) => Rollup::Success,
        Some(StatusState::Failure | StatusState::Error) => Rollup::Failure,
        Some(StatusState::Pending | StatusState::Expected) => Rollup::Pending,
        None => Rollup::None,
    }
}

impl From<MergeableState> for Mergeable {
    fn from(state: MergeableState) -> Self {
        match state {
            MergeableState::Mergeable => Self::Mergeable,
            MergeableState::Conflicting => Self::Conflicting,
            MergeableState::Unknown => Self::Unknown,
        }
    }
}

fn review(decision: Option<ReviewDecision>, review_requested: bool) -> Review {
    match decision {
        Some(ReviewDecision::Approved) => Review::Approved,
        Some(ReviewDecision::ChangesRequested) if review_requested => Review::Required,
        Some(ReviewDecision::ChangesRequested) => Review::ChangesRequested,
        Some(ReviewDecision::ReviewRequired) => Review::Required,
        None => Review::None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitNode {
    oid: Option<String>,
    status_check_rollup: Option<RollupNode>,
}

#[derive(Deserialize)]
struct BranchNode {
    name: String,
    target: Option<CommitNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrNode {
    number: u64,
    title: String,
    url: String,
    is_draft: bool,
    mergeable: MergeableState,
    review_decision: Option<ReviewDecision>,
    head_ref_oid: String,
    head_ref_name: String,
    author: Option<Login>,
    status_check_rollup: Option<RollupNode>,
    #[serde(flatten)]
    integration: IntegrationNode,
}

#[derive(Deserialize)]
struct StackEntry {
    position: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoMergeRequest {
    enabled_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IntegrationNode {
    base_ref_name: String,
    is_cross_repository: bool,
    stack: Option<Stack>,
    stack_entry: Option<StackEntry>,
    is_merge_queue_enabled: bool,
    merge_queue_entry: Option<QueueEntry>,
    auto_merge_request: Option<AutoMergeRequest>,
}

impl From<IntegrationNode> for Integration {
    fn from(node: IntegrationNode) -> Self {
        Self {
            base_ref: node.base_ref_name,
            same_repo: !node.is_cross_repository,
            stack: node.stack,
            stack_position: node.stack_entry.map(|entry| entry.position),
            merge_queue_enabled: node.is_merge_queue_enabled,
            merge_queue_entry: node.merge_queue_entry,
            auto_merge_enabled_at: node.auto_merge_request.map(|request| request.enabled_at),
        }
    }
}

pub(crate) fn integration(node: &Value) -> Result<Integration> {
    Ok(IntegrationNode::deserialize(node)?.into())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrConnection {
    total_count: u32,
    nodes: Vec<Option<PrNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoNode {
    default_branch_ref: Option<BranchNode>,
    issues: Count,
    pull_requests: PrConnection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoName {
    name_with_owner: String,
}

#[derive(Deserialize)]
struct SearchNode {
    number: Option<u64>,
    repository: Option<RepoName>,
}

#[derive(Deserialize)]
struct SearchConnection {
    nodes: Vec<Option<SearchNode>>,
}

type PrKey = (String, u64);

fn pr_key(slug: &str, number: u64) -> PrKey {
    (slug.to_ascii_lowercase(), number)
}

fn take<T: DeserializeOwned>(data: &mut Map<String, Value>, key: &str) -> Result<Option<T>> {
    match data.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value(value)
            .map(Some)
            .with_context(|| format!("decoding {key} in the GraphQL response")),
    }
}

fn required<T: DeserializeOwned>(data: &mut Map<String, Value>, key: &str) -> Result<T> {
    take(data, key)?.with_context(|| format!("the GraphQL response has no {key}"))
}

#[derive(Default)]
struct Membership {
    review_requested: HashSet<PrKey>,
    reviewed: HashSet<PrKey>,
}

impl Membership {
    fn collect(data: &mut Map<String, Value>, errors: &mut Vec<String>) -> Self {
        let aliases: Vec<String> = data
            .keys()
            .filter(|key| *key == REVIEW_REQUESTED || key.starts_with(REVIEWED))
            .cloned()
            .collect();
        let mut membership = Self::default();
        for alias in aliases {
            let connection = match take::<SearchConnection>(data, &alias) {
                Ok(Some(connection)) => connection,
                Ok(None) => continue,
                Err(err) => {
                    errors.push(format!("{err:#}"));
                    continue;
                }
            };
            let target = if alias == REVIEW_REQUESTED {
                &mut membership.review_requested
            } else {
                &mut membership.reviewed
            };
            target.extend(
                connection.nodes.into_iter().flatten().filter_map(|node| {
                    Some(pr_key(&node.repository?.name_with_owner, node.number?))
                }),
            );
        }
        membership
    }
}

pub fn group_for(review_requested: bool, authored: bool, reviewed: bool) -> Group {
    if review_requested {
        Group::RevReq
    } else if authored || reviewed {
        Group::Mine
    } else {
        Group::Other
    }
}

struct Grouping<'a> {
    viewer: &'a str,
    logins: &'a [String],
    membership: Membership,
}

impl Grouping<'_> {
    fn authored(&self, author: &str) -> bool {
        same_login(author, self.viewer) || self.logins.iter().any(|login| same_login(author, login))
    }

    fn pr(&self, slug: &str, node: PrNode) -> Pr {
        let author = node.author.map(|author| author.login).unwrap_or_default();
        let key = pr_key(slug, node.number);
        let review_requested = self.membership.review_requested.contains(&key);
        let group = group_for(
            review_requested,
            self.authored(&author),
            self.membership.reviewed.contains(&key),
        );
        Pr {
            number: node.number,
            title: node.title,
            author,
            url: node.url,
            head_ref: node.head_ref_name,
            head_sha: node.head_ref_oid,
            is_draft: node.is_draft,
            mergeable: node.mergeable.into(),
            review: review(node.review_decision, review_requested),
            rollup: rollup(node.status_check_rollup.as_ref()),
            group,
            queued: false,
            integration: node.integration.into(),
        }
    }

    fn repo(&self, entry: &RepoEntry, node: RepoNode) -> Repo {
        let trunk = match node.default_branch_ref {
            Some(branch) => Trunk {
                rollup: rollup(
                    branch
                        .target
                        .as_ref()
                        .and_then(|commit| commit.status_check_rollup.as_ref()),
                ),
                sha: branch
                    .target
                    .and_then(|commit| commit.oid)
                    .unwrap_or_default(),
                branch: branch.name,
            },
            None => Trunk {
                branch: String::new(),
                sha: String::new(),
                rollup: Rollup::None,
            },
        };
        let mut prs: Vec<Pr> = node
            .pull_requests
            .nodes
            .into_iter()
            .flatten()
            .map(|pr| self.pr(&entry.slug, pr))
            .collect();
        prs.sort_by_key(|pr| pr.number);
        Repo {
            slug: entry.slug.clone(),
            path: entry.path.clone(),
            trunk,
            issues_open: node.issues.total_count,
            prs_open: node.pull_requests.total_count,
            prs,
        }
    }
}

pub fn parse_snapshot(body: Value, repos: &[RepoEntry], logins: &[String]) -> Result<Snapshot> {
    let envelope: Envelope =
        serde_json::from_value(body).context("decoding the GraphQL response")?;
    let mut errors: Vec<String> = envelope.errors.iter().map(ApiError::text).collect();
    let Some(mut data) = envelope.data else {
        bail!("GraphQL returned no data: {}", errors.join("; "));
    };
    let viewer: Login = required(&mut data, "viewer")?;
    let rate: RateLimit = required(&mut data, "rateLimit")?;
    let grouping = Grouping {
        viewer: &viewer.login,
        logins,
        membership: Membership::collect(&mut data, &mut errors),
    };
    let mut resolved: Vec<Repo> = Vec::with_capacity(repos.len());
    for (index, entry) in repos.iter().enumerate() {
        match take::<RepoNode>(&mut data, &format!("r{index}")) {
            Ok(Some(node)) => resolved.push(grouping.repo(entry, node)),
            Ok(None) => {}
            Err(err) => errors.push(format!("{err:#}")),
        }
    }
    Ok(Snapshot {
        viewer: viewer.login,
        repos: resolved,
        cost: rate.cost,
        remaining: rate.remaining,
        limit: rate.limit,
        errors,
    })
}

pub fn fetch(
    client: &Client,
    repos: &[RepoEntry],
    viewer: Option<&str>,
    logins: &[String],
) -> Result<Snapshot> {
    let body = client.graphql(&build_query(repos, viewer, logins))?;
    parse_snapshot(body, repos, logins)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::bar::model::enter_action;
    use crate::state::Dot;

    fn entry(slug: &str) -> RepoEntry {
        RepoEntry {
            slug: slug.to_string(),
            path: PathBuf::from("/src").join(slug),
        }
    }

    fn pr_node(number: u64, author: Value, state: Value) -> Value {
        let rollup = if state.is_null() {
            Value::Null
        } else {
            json!({ "state": state })
        };
        json!({
            "number": number,
            "title": format!("change {number}"),
            "url": format!("https://example.test/acme/widgets/pull/{number}"),
            "isDraft": number == 6,
            "mergeable": if number == 5 { "CONFLICTING" } else { "MERGEABLE" },
            "reviewDecision": if number == 1 { json!("APPROVED") } else { Value::Null },
            "headRefOid": format!("sha{number}"),
            "headRefName": format!("branch-{number}"),
            "baseRefName": "trunk",
            "isCrossRepository": false,
            "isMergeQueueEnabled": false,
            "author": author,
            "statusCheckRollup": rollup,
        })
    }

    fn found(number: u64) -> Value {
        json!({ "number": number, "repository": { "nameWithOwner": "Acme/Widgets" } })
    }

    fn fixture() -> Value {
        json!({
            "data": {
                "viewer": { "login": "octo" },
                "rateLimit": { "cost": 1, "remaining": 4990, "limit": 5000 },
                "r0": {
                    "defaultBranchRef": { "name": "trunk", "target": {
                        "oid": "aaa", "statusCheckRollup": { "state": "FAILURE" } } },
                    "issues": { "totalCount": 7 },
                    "pullRequests": { "totalCount": 9, "nodes": [
                        pr_node(6, json!({ "login": "stranger" }), json!("EXPECTED")),
                        pr_node(1, json!({ "login": "octo" }), json!("SUCCESS")),
                        pr_node(2, json!({ "login": "helper-bot" }), json!("FAILURE")),
                        pr_node(3, json!({ "login": "stranger" }), json!("ERROR")),
                        pr_node(4, json!({ "login": "stranger" }), json!("PENDING")),
                        pr_node(5, Value::Null, Value::Null),
                        pr_node(7, json!({ "login": "octo" }), json!("SUCCESS")),
                    ] }
                },
                "r1": null,
                "r2": {
                    "defaultBranchRef": null,
                    "issues": { "totalCount": 0 },
                    "pullRequests": { "totalCount": 0, "nodes": [] }
                },
                "revreq": { "nodes": [found(3), found(7), {}] },
                "reviewed0": { "nodes": [found(4)] },
                "reviewed1": { "nodes": [found(3)] },
                "reviewed2": null
            },
            "errors": [{
                "type": "NOT_FOUND",
                "path": ["r1"],
                "message": "Could not resolve to a Repository with the name 'acme/gone'."
            }]
        })
    }

    fn snapshot() -> Snapshot {
        let repos = [
            entry("acme/widgets"),
            entry("acme/gone"),
            entry("acme/empty"),
        ];
        parse_snapshot(fixture(), &repos, &["app/helper-bot".to_string()]).unwrap()
    }

    #[test]
    fn unresolved_repository_is_reported_without_losing_the_others() {
        let snapshot = snapshot();
        let slugs: Vec<&str> = snapshot
            .repos
            .iter()
            .map(|repo| repo.slug.as_str())
            .collect();
        assert_eq!(slugs, ["acme/widgets", "acme/empty"]);
        assert_eq!(
            snapshot.errors,
            ["NOT_FOUND r1: Could not resolve to a Repository with the name 'acme/gone'."]
        );
        assert_eq!(snapshot.viewer, "octo");
        assert_eq!(
            (snapshot.cost, snapshot.remaining, snapshot.limit),
            (1, 4990, 5000)
        );
    }

    #[test]
    fn repository_fields_map_onto_state() {
        let snapshot = snapshot();
        let widgets = &snapshot.repos[0];
        assert_eq!(widgets.path, PathBuf::from("/src/acme/widgets"));
        assert_eq!(
            widgets.trunk,
            Trunk {
                branch: "trunk".to_string(),
                sha: "aaa".to_string(),
                rollup: Rollup::Failure
            }
        );
        assert_eq!((widgets.issues_open, widgets.prs_open), (7, 9));
        let numbers: Vec<u64> = widgets.prs.iter().map(|pr| pr.number).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5, 6, 7]);
        let first = &widgets.prs[0];
        assert_eq!(first.head_ref, "branch-1");
        assert_eq!(first.head_sha, "sha1");
        assert_eq!(first.review, Review::Approved);
        assert_eq!(widgets.prs[4].mergeable, Mergeable::Conflicting);
        assert_eq!(widgets.prs[4].author, "");
        assert!(widgets.prs[5].is_draft);
        assert_eq!(snapshot.repos[1].trunk.rollup, Rollup::None);
        assert_eq!(snapshot.repos[1].trunk.branch, "");
    }

    #[test]
    fn queued_layers_target_the_stack_base_without_marking_a_local_merge() {
        let mut response = fixture();
        let node = &mut response["data"]["r0"]["pullRequests"]["nodes"][1];
        node["baseRefName"] = json!("bottom");
        node["stack"] = json!({"number": 7, "size": 2, "baseRefName": "release"});
        node["stackEntry"] = json!({"position": 2});
        node["isMergeQueueEnabled"] = json!(true);
        node["mergeQueueEntry"] = json!({"position": 4, "state": "AWAITING_CHECKS"});
        node["autoMergeRequest"] = json!({"enabledAt": "2026-12-20T00:00:00Z"});
        let snapshot = parse_snapshot(response, &[entry("acme/widgets")], &[]).unwrap();
        let pr = snapshot.repos[0].pr(1).unwrap();
        assert!(!pr.queued);
        let link = &pr.integration;
        assert_eq!(link.base_ref, "bottom");
        assert_eq!(link.target(), "release");
        assert_eq!(link.stack_position, Some(2));
        assert_eq!(link.merge_queue_entry.as_ref().unwrap().position, 4);
        assert!(link.same_repo && link.merge_queue_enabled);
        assert_eq!(
            link.auto_merge_enabled_at.as_deref(),
            Some("2026-12-20T00:00:00Z")
        );
    }

    #[test]
    fn every_status_state_maps_to_a_rollup() {
        let snapshot = snapshot();
        let rollups: Vec<Rollup> = snapshot.repos[0].prs.iter().map(|pr| pr.rollup).collect();
        assert_eq!(
            rollups,
            [
                Rollup::Success,
                Rollup::Failure,
                Rollup::Failure,
                Rollup::Pending,
                Rollup::None,
                Rollup::Pending,
                Rollup::Success,
            ]
        );
    }

    #[test]
    fn groups_follow_requests_then_authorship_and_reviews() {
        let snapshot = snapshot();
        let groups: Vec<Group> = snapshot.repos[0].prs.iter().map(|pr| pr.group).collect();
        assert_eq!(
            groups,
            [
                Group::Mine,
                Group::Mine,
                Group::RevReq,
                Group::Mine,
                Group::Other,
                Group::Other,
                Group::RevReq,
            ]
        );
    }

    #[test]
    fn review_request_wins_over_mine() {
        assert_eq!(group_for(true, true, true), Group::RevReq);
        assert_eq!(group_for(true, false, false), Group::RevReq);
        assert_eq!(group_for(false, true, false), Group::Mine);
        assert_eq!(group_for(false, false, true), Group::Mine);
        assert_eq!(group_for(false, false, false), Group::Other);
    }

    #[test]
    fn bot_logins_match_in_any_spelling() {
        assert!(same_login("helper-bot", "app/helper-bot"));
        assert!(same_login("helper-bot[bot]", "app/Helper-Bot"));
        assert!(same_login("Octo", "octo"));
        assert!(!same_login("helper", "app/helper-bot"));
    }

    #[test]
    fn plain_logins_are_searched_as_user_and_as_app() {
        let logins = [
            "helper-bot".to_string(),
            "app/builder".to_string(),
            "Octo".to_string(),
        ];
        assert_eq!(
            reviewer_qualifiers("octo", &logins),
            [
                "octo",
                "helper-bot",
                "app/helper-bot",
                "app/builder",
                "app/Octo"
            ]
        );
    }

    #[test]
    fn query_without_a_viewer_only_asks_who_is_calling() {
        let query = build_query(&[entry("acme/widgets")], None, &[]);
        assert_eq!(
            query,
            "query { viewer { login } rateLimit { cost remaining limit } }"
        );
    }

    #[test]
    fn query_scopes_every_search_to_the_configured_repositories() {
        let repos = [entry("acme/widgets"), entry("acme/gears")];
        let query = build_query(&repos, Some("octo"), &["app/helper-bot".to_string()]);
        assert!(query.contains(r#"r0: repository(owner: "acme", name: "widgets")"#));
        assert!(query.contains(r#"r1: repository(owner: "acme", name: "gears")"#));
        assert!(query.contains(
            r#"revreq: search(type: ISSUE, first: 100, query: "is:pr is:open repo:acme/widgets repo:acme/gears review-requested:octo")"#
        ));
        assert!(query.contains("repo:acme/widgets repo:acme/gears reviewed-by:octo\""));
        assert!(query.contains("repo:acme/widgets repo:acme/gears reviewed-by:app/helper-bot\""));
        assert_eq!(query.matches("search(").count(), 3);
        assert_eq!(query.matches('{').count(), query.matches('}').count());
    }

    fn lifecycle_snapshot(decision: Value, requested: bool, reviewed: bool) -> Pr {
        let nodes = |found_in: bool| if found_in { vec![found(42)] } else { vec![] };
        let body = json!({
            "data": {
                "viewer": { "login": "octo" },
                "rateLimit": { "cost": 1, "remaining": 4990, "limit": 5000 },
                "r0": {
                    "defaultBranchRef": null,
                    "issues": { "totalCount": 0 },
                    "pullRequests": { "totalCount": 1, "nodes": [{
                        "number": 42,
                        "title": "Retry flaky uploads",
                        "url": "https://github.com/acme/widgets/pull/42",
                        "isDraft": false,
                        "mergeable": "MERGEABLE",
                        "reviewDecision": decision,
                        "headRefOid": "9f2c1ab",
                        "headRefName": "fix/retry-uploads",
                        "baseRefName": "main",
                        "isCrossRepository": false,
                        "isMergeQueueEnabled": false,
                        "author": { "login": "app/helper-bot" },
                        "statusCheckRollup": { "state": "SUCCESS" }
                    }] }
                },
                "revreq": { "nodes": nodes(requested) },
                "reviewed0": { "nodes": nodes(reviewed) },
                "reviewed1": { "nodes": nodes(reviewed) }
            }
        });
        let snapshot = parse_snapshot(body, &[entry("acme/widgets")], &[]).unwrap();
        snapshot.repos[0].prs[0].clone()
    }

    #[test]
    fn rerequested_review_is_treated_like_an_initial_request() {
        let initial = lifecycle_snapshot(json!("REVIEW_REQUIRED"), true, false);
        assert_eq!(initial.group, Group::RevReq);
        assert_eq!(initial.dot(), Dot::Passing);

        let blocked = lifecycle_snapshot(json!("CHANGES_REQUESTED"), false, true);
        assert_eq!(blocked.group, Group::Mine);
        assert_eq!(blocked.dot(), Dot::ChangesRequested);

        let rerequested = lifecycle_snapshot(json!("CHANGES_REQUESTED"), true, true);
        assert_eq!(rerequested.group, Group::RevReq);
        assert_eq!(rerequested.review, Review::Required);
        assert_eq!(rerequested.dot(), initial.dot());
        assert_eq!(
            enter_action(rerequested.dot(), "acme/widgets".to_string(), 42),
            enter_action(initial.dot(), "acme/widgets".to_string(), 42)
        );
    }

    #[test]
    fn response_without_data_is_an_error_carrying_the_api_text() {
        let body =
            json!({ "errors": [{ "type": "RATE_LIMITED", "message": "API rate limit exceeded" }] });
        let err = parse_snapshot(body, &[], &[]).unwrap_err();
        assert!(format!("{err:#}").contains("RATE_LIMITED : API rate limit exceeded"));
    }
}
