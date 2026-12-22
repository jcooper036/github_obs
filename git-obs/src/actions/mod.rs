mod agent;
mod close;
pub(crate) mod integration;
mod manifest;
mod merge;
mod pick;
mod pr;
mod review;
mod runs;
mod term;

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::action::{Action, ActionCtx};
use crate::cli::Popup;
use crate::config::short_name;
use crate::gh;
use crate::home::Home;
use crate::state::{Pr, Repo, TrunkDot};
use crate::{layout, rexctl, worktree};

struct Brief {
    prompt: String,
    cwd: PathBuf,
}

fn repo<'a>(ctx: &'a ActionCtx, slug: &str) -> Result<&'a Repo> {
    ctx.state
        .repo(slug)
        .with_context(|| format!("{slug} is not in the polled state"))
}

fn float(ctx: &ActionCtx, slug: &str, args: &[&str]) -> Result<()> {
    let home = ctx.home.root().to_string_lossy();
    let mut full = vec!["--home", home.as_ref(), "popup"];
    full.extend_from_slice(args);
    let command = layout::own_command(&full)?;
    let label = format!("{} {}", args[0], short_name(slug));
    let cwd = ctx.state.repo(slug).map(|repo| repo.path.as_path());
    layout::open_float(ctx.session, ctx.window_id, &label, &command, cwd).map(|_| ())
}

fn launch(
    ctx: &ActionCtx,
    key: &str,
    label: &str,
    prepare: impl FnOnce() -> Result<Brief>,
) -> Result<String> {
    let open = || {
        let brief = prepare()?;
        let prompt = agent::write_prompt(ctx.home, &brief.prompt)?;
        let view = rexctl::view(ctx.session)?;
        let window = view
            .window(ctx.window_id)
            .with_context(|| format!("window {} is not in the session", ctx.window_id))?;
        let command = agent::command(&ctx.config.agent, &prompt);
        layout::open_agent_column(ctx.session, window, label, &command, &brief.cwd)
    };
    let exists = |block: &str| rexctl::block_exists(ctx.session, block);
    match agent::ensure(&ctx.home.agents_path(), key, exists, open)? {
        agent::Outcome::Reused(block) => {
            rexctl::focus_block(ctx.session, &block)?;
            Ok(block)
        }
        agent::Outcome::Opened(block) => Ok(block),
    }
}

fn trunk(ctx: &ActionCtx, slug: &str) -> Result<()> {
    let failing = ctx
        .state
        .repo(slug)
        .filter(|repo| repo.trunk.dot() == TrunkDot::Failing);
    let Some(repo) = failing else {
        return float(ctx, slug, &["runs", slug]);
    };
    let label = format!("trunk {}", repo.name());
    let opened = launch(ctx, &format!("trunk:{slug}"), &label, || {
        Ok(Brief {
            prompt: agent::trunk_prompt(slug, &repo.trunk.branch, &repo.trunk.sha),
            cwd: repo.path.clone(),
        })
    });
    opened.map(|_| ())
}

type Prompt = fn(&str, &Pr) -> String;

fn pr_agent(ctx: &ActionCtx, slug: &str, number: u64, role: &str, prompt: Prompt) -> Result<()> {
    let repo = repo(ctx, slug)?;
    let pr = repo
        .pr(number)
        .with_context(|| format!("{slug}#{number} is not in the polled state"))?;
    let label = format!("{role} {}#{number}", repo.name());
    let opened = launch(ctx, &format!("{role}:{slug}#{number}"), &label, || {
        Ok(Brief {
            prompt: prompt(slug, pr),
            cwd: worktree::ensure(&repo.path, &pr.head_ref)?,
        })
    });
    opened.map(|_| ())
}

type BatchPrompt = fn(&str, &[agent::Member]) -> String;

fn member(repo: &Repo, pr: &Pr) -> Result<agent::Member> {
    let worktree = worktree::ensure(&repo.path, &pr.head_ref)?;
    Ok(agent::Member::new(pr, worktree))
}

fn prs_agent(
    ctx: &ActionCtx,
    slug: &str,
    numbers: &[u64],
    role: &str,
    prompt: BatchPrompt,
) -> Result<()> {
    let repo = repo(ctx, slug)?;
    let find = |number: &u64| {
        repo.pr(*number)
            .with_context(|| format!("{slug}#{number} is not in the polled state"))
    };
    let prs: Vec<&Pr> = numbers.iter().map(find).collect::<Result<_>>()?;
    let list: Vec<String> = numbers.iter().map(u64::to_string).collect();
    let list = list.join("+");
    let label = format!("{role} {}#{list}", repo.name());
    let block = launch(ctx, &format!("{role}:{slug}#{list}"), &label, || {
        let members: Vec<agent::Member> = prs
            .iter()
            .map(|pr| member(repo, pr))
            .collect::<Result<_>>()?;
        Ok(Brief {
            prompt: prompt(slug, &members),
            cwd: repo.path.clone(),
        })
    })?;
    let keys: Vec<String> = numbers
        .iter()
        .map(|number| format!("{role}:{slug}#{number}"))
        .collect();
    let exists = |block: &str| rexctl::block_exists(ctx.session, block);
    agent::alias(&ctx.home.agents_path(), &keys, &block, exists)
}

fn review_float(ctx: &ActionCtx, slug: &str, number: u64) -> Result<()> {
    let repo = repo(ctx, slug)?;
    let pr = repo
        .pr(number)
        .with_context(|| format!("{slug}#{number} is not in the polled state"))?;
    let label = format!("review {}#{number}", repo.name());
    let home = ctx.home.root().to_string_lossy();
    let id = number.to_string();
    let args = ["--home", home.as_ref(), "popup", "review", slug, &id];
    let command = layout::own_command(&args)?;
    let open = || {
        let cwd = worktree::ensure(&repo.path, &pr.head_ref)?;
        layout::open_float_sized(
            ctx.session,
            ctx.window_id,
            &label,
            &command,
            Some(&cwd),
            layout::REVIEW_BOUNDS,
        )
    };
    let exists = |block: &str| rexctl::block_exists(ctx.session, block);
    let key = format!("my-review:{slug}#{number}");
    match agent::ensure(&ctx.home.agents_path(), &key, exists, open)? {
        agent::Outcome::Reused(block) => rexctl::focus_block(ctx.session, &block),
        agent::Outcome::Opened(_) => Ok(()),
    }
}

pub fn run(ctx: &ActionCtx, action: &Action) -> Result<()> {
    match action {
        Action::Trunk { slug } => trunk(ctx, slug),
        Action::Issues { slug } => float(ctx, slug, &["issues", slug]),
        Action::Prs { slug } => float(ctx, slug, &["prs", slug]),
        Action::PrOpen { slug, number } => pr_agent(ctx, slug, *number, "pr", agent::fix_prompt),
        Action::PrReady { slug, number } => {
            pr_agent(ctx, slug, *number, "ready", agent::ready_prompt)
        }
        Action::PrAgentReview { slug, number } => {
            pr_agent(ctx, slug, *number, "agent-review", agent::review_prompt)
        }
        Action::PrChat { slug, number } => pr_agent(ctx, slug, *number, "chat", agent::chat_prompt),
        Action::PrReview { slug, number } => review_float(ctx, slug, *number),
        Action::PrChecks { slug, number } => {
            float(ctx, slug, &["checks", slug, &number.to_string()])
        }
        Action::PrMerge { slug, number } => float(ctx, slug, &["merge", slug, &number.to_string()]),
        Action::PrClose { slug, number } => float(ctx, slug, &["close", slug, &number.to_string()]),
        Action::PrsStack { slug, numbers } => {
            let repo = repo(ctx, slug)?;
            anyhow::ensure!(
                numbers
                    .iter()
                    .all(|n| repo.pr(*n).is_some_and(|pr| pr.integration.same_repo)),
                "stacking requires same-repository branches"
            );
            prs_agent(ctx, slug, numbers, "stack", agent::stack_prompt)
        }
        Action::Enqueue { slug, numbers }
        | Action::Dequeue { slug, numbers }
        | Action::PrsMerge { slug, numbers } => {
            let ids: Vec<_> = numbers.iter().map(u64::to_string).collect();
            let mut args = match action {
                Action::Enqueue { .. } => vec!["queue", slug.as_str(), "add"],
                Action::Dequeue { .. } => vec!["queue", slug.as_str(), "remove"],
                _ => vec!["merge-each", slug.as_str()],
            };
            args.extend(ids.iter().map(String::as_str));
            float(ctx, slug, &args)
        }
        Action::PrsOpen { slug, numbers } => {
            prs_agent(ctx, slug, numbers, "pr", agent::batch_fix_prompt)
        }
        Action::PrsAgentReview { slug, numbers } => prs_agent(
            ctx,
            slug,
            numbers,
            "agent-review",
            agent::batch_review_prompt,
        ),
        Action::PrsChat { slug, numbers } => {
            prs_agent(ctx, slug, numbers, "chat", agent::batch_chat_prompt)
        }
    }
}

fn probe() -> Result<()> {
    gh::run(&["--version"])
        .map(|_| ())
        .context("the GitHub CLI did not run; install gh or point GIT_OBS_GH at it")
}

fn show(home: &Home, popup: &Popup) -> Result<()> {
    if !matches!(popup, Popup::Review { .. }) {
        probe()?;
    }
    match popup {
        Popup::Runs { slug } => runs::run(home, slug),
        Popup::Issues { slug } => pick::run(slug, pick::Kind::Issues),
        Popup::Prs { slug } => pick::run(slug, pick::Kind::Prs),
        Popup::Checks { slug, number } => runs::run_pr(slug, *number),
        Popup::Merge { slug, number } => merge::run(home, slug, *number).map(|_| ()),
        Popup::MergeEach { slug, numbers } => {
            for &number in numbers {
                if !merge::run(home, slug, number)? {
                    break;
                }
            }
            Ok(())
        }
        Popup::Queue { slug, command } => {
            integration::queue(home, slug, command)?;
            term::wait_for_key()
        }
        Popup::Close { slug, number } => close::run(home, slug, *number),
        Popup::Review { slug, number } => review::run(home, slug, *number),
    }
}

pub fn popup(home: &Home, popup: Popup) -> Result<()> {
    let outcome = show(home, &popup);
    if let Err(err) = &outcome {
        println!("{}", term::paint(term::RED, &format!("error: {err:#}")));
    }
    if outcome.is_err() {
        term::wait_for_key()?;
    }
    Ok(())
}
