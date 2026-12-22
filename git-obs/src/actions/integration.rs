use std::collections::HashSet;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{agent, term};
use crate::cli::{QueueCommand, StackCommand, StatusArgs};
use crate::config::{self, Config};
use crate::home::Home;
use crate::state::Integration;
use crate::{gh, github, worktree};

#[cfg(test)]
mod tests;

const VERSION: &str = "X-GitHub-Api-Version: 2026-03-10";
const QUERY: &str = "query($owner:String!, $name:String!, $reviews:Boolean!, $endCursor:String) {
  repository(owner:$owner,name:$name) {
    pullRequests(states:OPEN,first:100,after:$endCursor) {
      pageInfo { hasNextPage endCursor }
      nodes { id number title headRefName headRefOid isDraft mergeable reviewDecision
        latestReviews(first:100) @include(if:$reviews) { nodes { state commit { oid } } }
        statusCheckRollup { state } ...Integration }
    }
  }
}";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Pull {
    number: u64,
    id: String,
    title: String,
    head_ref: String,
    head_sha: String,
    draft: bool,
    conflict: bool,
    review: Option<String>,
    #[serde(skip_serializing)]
    approved: bool,
    checks: Option<String>,
    #[serde(flatten)]
    integration: Integration,
}

impl Pull {
    fn read(node: &Value) -> Result<Self> {
        let string = |field: &str| {
            node[field]
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("missing {field}"))
        };
        Ok(Self {
            number: node["number"].as_u64().context("missing PR number")?,
            id: string("id")?,
            title: string("title")?,
            head_ref: string("headRefName")?,
            head_sha: string("headRefOid")?,
            draft: node["isDraft"].as_bool().context("missing draft state")?,
            conflict: string("mergeable")? == "CONFLICTING",
            review: node["reviewDecision"].as_str().map(str::to_owned),
            approved: node["reviewDecision"] == "APPROVED"
                || (node["reviewDecision"].is_null()
                    && node["latestReviews"]["nodes"]
                        .as_array()
                        .is_some_and(|reviews| {
                            reviews.iter().any(|r| {
                                r["state"] == "APPROVED" && r["commit"]["oid"] == node["headRefOid"]
                            }) && !reviews.iter().any(|r| r["state"] == "CHANGES_REQUESTED")
                        })),
            checks: node["statusCheckRollup"]["state"]
                .as_str()
                .map(str::to_owned),
            integration: github::integration(node)?,
        })
    }

    fn stack(&self) -> Option<u64> {
        self.integration.stack.as_ref().map(|s| s.number)
    }

    fn target(&self) -> &str {
        self.integration.target()
    }

    fn queued(&self) -> bool {
        self.integration.merge_queue_entry.is_some()
    }

    fn display(&self) {
        let info = &self.integration;
        print!(
            "#{} {} → {} @ {:.8}",
            self.number, self.head_ref, info.base_ref, self.head_sha
        );
        if let (Some(stack), Some(pos)) = (&info.stack, info.stack_position) {
            print!(
                " · stack {} {pos}/{} → {}",
                stack.number, stack.size, stack.base_ref
            );
        }
        if let Some(q) = &info.merge_queue_entry {
            print!(" · queue {} {}", q.position, q.state);
        } else if info.auto_merge_enabled_at.is_some() {
            print!(" · auto-merge");
        } else if info.merge_queue_enabled {
            print!(" · queue enabled");
        }
        println!(" · {}", self.title);
    }
}

fn graphql(slug: &str, args: &[&str]) -> Result<Value> {
    let out = Command::new(gh::program())
        .env("GH_REPO", slug)
        .args(["api", "graphql"])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "GitHub GraphQL: {} {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn open(slug: &str) -> Result<Vec<Pull>> {
    inventory(slug, false)
}

fn inventory(slug: &str, reviews: bool) -> Result<Vec<Pull>> {
    let (owner, name) = slug.split_once('/').context("expected OWNER/REPO")?;
    for part in [owner, name] {
        ensure!(
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "expected OWNER/REPO"
        );
    }
    let query = format!(
        "query={QUERY} fragment Integration on PullRequest {{ {} }}",
        github::INTEGRATION_FIELDS
    );
    let pages = graphql(
        slug,
        &[
            "--paginate",
            "--slurp",
            "-f",
            &query,
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
            "-F",
            &format!("reviews={reviews}"),
        ],
    )?;
    let mut pulls = Vec::new();
    for page in pages.as_array().context("missing GitHub pages")? {
        let nodes = page["data"]["repository"]["pullRequests"]["nodes"]
            .as_array()
            .context("cannot list open pull requests")?;
        for node in nodes {
            pulls.push(Pull::read(node)?);
        }
    }
    Ok(pulls)
}

fn find(pulls: &[Pull], number: u64) -> Result<&Pull> {
    pulls
        .iter()
        .find(|pr| pr.number == number)
        .with_context(|| format!("#{number} is not open"))
}

fn status(slug: &str, args: &StatusArgs, queue: bool) -> Result<()> {
    let mut pulls = open(slug)?;
    if queue {
        let position = |p: &Pull| {
            p.integration
                .merge_queue_entry
                .as_ref()
                .map_or(u32::MAX, |q| q.position)
        };
        pulls.sort_by(|a, b| {
            a.target()
                .cmp(b.target())
                .then_with(|| position(a).cmp(&position(b)))
        });
    } else {
        pulls.sort_by_key(|p| (p.stack(), p.integration.stack_position, p.number));
    }
    if args.json {
        println!("{}", serde_json::to_string(&pulls)?);
    } else {
        for pr in &pulls {
            pr.display();
        }
    }
    Ok(())
}

fn stack_request(pulls: &[Pull], numbers: &[u64], extend: bool) -> Result<String> {
    let (&first, rest) = numbers
        .split_first()
        .context("select the bottom PR first")?;
    let mut parent = find(pulls, first)?;
    let mut path = "stacks".to_string();
    if extend {
        let stack = parent.stack().context("first PR is not in a stack")?;
        parent = pulls
            .iter()
            .filter(|p| p.stack() == Some(stack))
            .max_by_key(|p| p.integration.stack_position)
            .unwrap();
        ensure!(
            !pulls.iter().any(|p| p.stack() == Some(stack)
                && (p.queued() || p.integration.auto_merge_enabled_at.is_some())),
            "stack is already landing"
        );
        path = format!("stacks/{stack}/add");
    } else {
        ensure!(
            parent.stack().is_none(),
            "use stack add to extend an existing stack"
        );
    }
    ensure!(!rest.is_empty(), "select at least two PRs");
    let mut refs = HashSet::from([parent.target()]);
    let bottom = parent.number;
    for (i, &number) in numbers.iter().enumerate() {
        let pr = find(pulls, if i == 0 { bottom } else { number })?;
        ensure!(
            pr.integration.same_repo,
            "#{}: cross-fork stacks are unsupported",
            pr.number
        );
        ensure!(
            !pr.queued() && pr.integration.auto_merge_enabled_at.is_none(),
            "#{} is already landing",
            pr.number
        );
        ensure!(
            refs.insert(&pr.head_ref),
            "duplicate branch or cycle at #{}",
            pr.number
        );
        if pr.number != parent.number {
            ensure!(
                pr.stack().is_none(),
                "#{} already belongs to a stack",
                pr.number
            );
            ensure!(
                pr.integration.base_ref == parent.head_ref,
                "#{} must target {} before stacking",
                pr.number,
                parent.head_ref
            );
        }
        parent = pr;
    }
    Ok(path)
}

fn sync(home: &Home, slug: &str, number: u64) -> Result<()> {
    let config = Config::load(home)?;
    let dir = std::env::current_dir()?;
    let cwd = config
        .repo(slug)
        .map_or(dir.as_path(), |r| r.path.as_path());
    let repo = config::entry_for_dir(cwd)?;
    ensure!(
        repo.slug.eq_ignore_ascii_case(slug),
        "run in a checkout of {slug}"
    );
    let pulls = open(slug)?;
    let stack = find(&pulls, number)?
        .stack()
        .context("PR is not in a native stack")?;
    let mut layers: Vec<_> = pulls.iter().filter(|p| p.stack() == Some(stack)).collect();
    layers.sort_by_key(|p| p.integration.stack_position);
    let mut members = Vec::new();
    for pr in layers {
        ensure!(
            pr.integration.same_repo
                && !pr.queued()
                && pr.integration.auto_merge_enabled_at.is_none(),
            "cannot sync #{}",
            pr.number
        );
        members.push(agent::Member {
            number: pr.number,
            branch: pr.head_ref.clone(),
            seen: format!(
                "stack {stack}, targets {} @ {}",
                pr.integration.base_ref, pr.head_sha
            ),
            worktree: worktree::ensure(&repo.path, &pr.head_ref)?,
        });
    }
    let prompt = agent::write_prompt(home, &agent::stack_prompt(slug, &members))?;
    let args = agent::command(&config.agent, &prompt);
    let result = Command::new(&args[0])
        .args(&args[1..])
        .current_dir(repo.path)
        .status()?;
    ensure!(result.success(), "stack agent exited with {result}");
    home.touch(&home.refresh_path())
}

pub(crate) fn stack(home: &Home, slug: &str, command: &StackCommand) -> Result<()> {
    let (numbers, extend) = match command {
        StackCommand::Status(args) => return status(slug, args, false),
        StackCommand::Create { numbers } => (numbers, false),
        StackCommand::Add { numbers } => (numbers, true),
        StackCommand::Sync { number } => return sync(home, slug, *number),
    };
    let pulls = open(slug)?;
    let path = stack_request(&pulls, numbers, extend)?;
    let url = format!("repos/{slug}/{path}");
    let mut fields = vec![
        "api".to_owned(),
        url,
        "-H".into(),
        VERSION.into(),
        "-X".into(),
        "POST".into(),
    ];
    for number in &numbers[usize::from(extend)..] {
        fields.extend(["-F".into(), format!("pull_requests[]={number}")]);
    }
    let output = gh::run(&fields.iter().map(String::as_str).collect::<Vec<_>>())?;
    let result: Value = serde_json::from_str(&output)?;
    println!(
        "{slug} stack {}",
        result["number"].as_u64().context("missing stack number")?
    );
    home.touch(&home.refresh_path())
}

fn linked(pulls: &[Pull], pr: &Pull) -> Result<()> {
    for other in pulls {
        let related = (pr.integration.same_repo && other.integration.base_ref == pr.head_ref)
            || (other.integration.same_repo && other.head_ref == pr.target());
        if related && (pr.stack().is_none() || pr.stack() != other.stack()) {
            bail!(
                "#{} and #{} have a branch dependency outside a native stack; use s first",
                pr.number,
                other.number
            );
        }
    }
    Ok(())
}

fn scope<'a>(pulls: &'a [Pull], pr: &'a Pull, remove: bool) -> Result<Vec<&'a Pull>> {
    let Some(stack) = pr.stack() else {
        return Ok(vec![pr]);
    };
    let pos = pr
        .integration
        .stack_position
        .context("missing stack position")?;
    let mut affected = Vec::new();
    for other in pulls.iter().filter(|p| p.stack() == Some(stack)) {
        let layer = other
            .integration
            .stack_position
            .context("missing stack position")?;
        if (remove && layer >= pos && other.queued()) || (!remove && layer <= pos) {
            affected.push(other);
        }
    }
    affected.sort_by_key(|p| p.integration.stack_position);
    if !remove {
        let mut base = pr.target();
        for layer in &affected {
            ensure!(
                layer.integration.base_ref == base,
                "stack {stack} has a missing or retargeted layer"
            );
            base = &layer.head_ref;
        }
    }
    Ok(affected)
}

#[derive(Debug, PartialEq, Eq)]
struct Operation<'a> {
    request: &'a Pull,
    affected: Vec<&'a Pull>,
}

fn plan<'a>(pulls: &'a [Pull], numbers: &[u64], remove: bool) -> Result<Vec<Operation<'a>>> {
    let mut ops: Vec<Operation> = Vec::new();
    for &number in numbers {
        let pr = find(pulls, number)?;
        ensure!(
            pr.queued() == remove,
            "#{number}: {}",
            if remove {
                "not in GitHub's merge queue"
            } else {
                "already queued"
            }
        );
        let affected = scope(pulls, pr, remove)?;
        if !remove {
            for p in &affected {
                linked(pulls, p)?;
                let n = p.number;
                ensure!(
                    p.integration.merge_queue_enabled,
                    "#{n}: no GitHub merge queue on {}",
                    p.target()
                );
                ensure!(p.approved, "#{n} needs approval");
                ensure!(
                    !p.draft
                        && !p.conflict
                        && !matches!(p.checks.as_deref(), Some("FAILURE" | "ERROR")),
                    "#{n} is draft, conflicting or failing checks"
                );
                ensure!(
                    !p.queued() && p.integration.auto_merge_enabled_at.is_none(),
                    "#{n} is already landing"
                );
            }
        }
        let op = Operation {
            request: pr,
            affected,
        };
        if let Some(previous) = ops.iter_mut().find(|o| {
            o.request.number == number || (pr.stack().is_some() && o.request.stack() == pr.stack())
        }) {
            if previous.affected.len() < op.affected.len() {
                *previous = op;
            }
        } else {
            ops.push(op);
        }
    }
    Ok(ops)
}

pub(crate) fn queue(home: &Home, slug: &str, command: &QueueCommand) -> Result<()> {
    let (numbers, remove) = match command {
        QueueCommand::Status(args) => return status(slug, args, true),
        QueueCommand::Add { numbers } => (numbers, false),
        QueueCommand::Remove { numbers } => (numbers, true),
    };
    let snapshot = inventory(slug, !remove)?;
    let operations = plan(&snapshot, numbers, remove)?;
    let verb = if remove { "dequeue" } else { "enqueue" };
    println!("{slug} · GitHub merge queue");
    for op in &operations {
        for layer in &op.affected {
            layer.display();
        }
    }
    ensure!(
        term::interactive(),
        "queue changes require interactive confirmation"
    );
    if !term::confirm(&format!("{verb} all shown PRs?"))? {
        return Ok(());
    }
    for op in operations {
        let number = op.request.number;
        let current = inventory(slug, !remove)?;
        let checked = plan(&current, &[number], remove)?;
        ensure!(
            checked[0] == op,
            "#{number} or its stack changed; review again"
        );
        let result = if remove {
            let query =
                "query=mutation($id:ID!){dequeuePullRequest(input:{id:$id}){clientMutationId}}";
            let reply = graphql(slug, &["-f", query, "-f", &format!("id={}", op.request.id)])?;
            ensure!(
                reply["data"]["dequeuePullRequest"].is_object(),
                "dequeue was not confirmed"
            );
            "dequeued"
        } else {
            submit(slug, op.request, true)?
        };
        println!("#{number}: {result}");
        home.touch(&home.refresh_path())?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct MergeResult {
    status: String,
    details: Value,
}

fn submit(slug: &str, pr: &Pull, queue: bool) -> Result<&'static str> {
    let path = format!("repos/{slug}/pulls/{}/merge-async", pr.number);
    let mut fields = vec!["api", &path, "-H", VERSION, "-X", "PUT", "-f"];
    let sha = format!("sha={}", pr.head_sha);
    fields.extend([
        sha.as_str(),
        "-f",
        if queue {
            "merge_action=merge_queue"
        } else {
            "merge_action=direct_merge"
        },
    ]);
    if !queue {
        fields.extend(["-f", "merge_method=squash"]);
    }
    let mut reply: MergeResult = serde_json::from_str(&gh::run(&fields)?)?;
    for attempt in 0..=20 {
        match reply.status.as_str() {
            "merged" if !queue => return Ok("merged"),
            "enqueued" if queue => return Ok("enqueued"),
            "pending" if attempt == 20 => break,
            "pending" => {
                let id = reply.details["uuid"]
                    .as_str()
                    .context("missing merge request id")?;
                let url = format!("{path}/{id}");
                std::thread::sleep(Duration::from_millis(500));
                reply = serde_json::from_str(&gh::run(&["api", &url, "-H", VERSION])?)?;
            }
            status => bail!("#{}: {status}: {}", pr.number, reply.details["message"]),
        }
    }
    bail!(
        "#{} still pending: inspect {path}/{} before retrying",
        pr.number,
        reply.details["uuid"]
    )
}

fn single<'a>(pulls: &'a [Pull], number: u64, sha: &str, base: &str) -> Result<&'a Pull> {
    let pr = find(pulls, number)?;
    ensure!(
        pr.head_sha == sha && pr.integration.base_ref == base,
        "#{number} changed head or base; review again"
    );
    linked(pulls, pr)?;
    ensure!(
        scope(pulls, pr, false)?.len() == 1,
        "merging #{number} also lands lower PRs; land the bottom PR first or use q for a reviewed stack"
    );
    ensure!(
        !pr.queued() && pr.integration.auto_merge_enabled_at.is_none(),
        "#{number} is already landing"
    );
    ensure!(
        !pr.integration.merge_queue_enabled,
        "{} uses GitHub's merge queue; review and press q",
        pr.target()
    );
    Ok(pr)
}

pub(crate) fn guard(slug: &str, number: u64, sha: &str, base: &str) -> Result<bool> {
    Ok(single(&open(slug)?, number, sha, base)?.stack().is_some())
}

pub(crate) fn merge(slug: &str, number: u64, sha: &str, base: &str, waiting: bool) -> Result<()> {
    let pulls = open(slug)?;
    let pr = single(&pulls, number, sha, base)?;
    if waiting {
        ensure!(
            !pr.draft
                && !pr.conflict
                && pr.checks.as_deref() == Some("SUCCESS")
                && !matches!(
                    pr.review.as_deref(),
                    Some("CHANGES_REQUESTED" | "REVIEW_REQUIRED")
                ),
            "#{number} no longer ready"
        );
    }
    submit(slug, pr, false)?;
    Ok(())
}
