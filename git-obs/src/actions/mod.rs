mod agent;
mod manifest;
mod merge;
mod pick;
mod pr;
mod runs;
mod term;

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::action::{Action, ActionCtx};
use crate::cli::Popup;
use crate::config::short_name;
use crate::gh;
use crate::home::Home;
use crate::state::{Repo, TrunkDot};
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
) -> Result<()> {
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
        agent::Outcome::Reused(block) => rexctl::focus_block(ctx.session, &block),
        agent::Outcome::Opened(_) => Ok(()),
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
    launch(ctx, &format!("trunk:{slug}"), &label, || {
        Ok(Brief {
            prompt: agent::trunk_prompt(slug, &repo.trunk.branch, &repo.trunk.sha),
            cwd: repo.path.clone(),
        })
    })
}

type Prompt = fn(&str, u64, &str) -> String;

fn pr_agent(ctx: &ActionCtx, slug: &str, number: u64, role: &str, prompt: Prompt) -> Result<()> {
    let repo = repo(ctx, slug)?;
    let pr = repo
        .pr(number)
        .with_context(|| format!("{slug}#{number} is not in the polled state"))?;
    let label = format!("{role} {}#{number}", repo.name());
    launch(ctx, &format!("{role}:{slug}#{number}"), &label, || {
        Ok(Brief {
            prompt: prompt(slug, number, &pr.head_ref),
            cwd: worktree::ensure(&repo.path, &pr.head_ref)?,
        })
    })
}

pub fn run(ctx: &ActionCtx, action: &Action) -> Result<()> {
    match action {
        Action::Trunk { slug } => trunk(ctx, slug),
        Action::Issues { slug } => float(ctx, slug, &["issues", slug]),
        Action::Prs { slug } => float(ctx, slug, &["prs", slug]),
        Action::PrOpen { slug, number } => pr_agent(ctx, slug, *number, "pr", agent::fix_prompt),
        Action::PrReview { slug, number } => {
            pr_agent(ctx, slug, *number, "review", agent::review_prompt)
        }
        Action::PrMerge { slug, number } => float(ctx, slug, &["merge", slug, &number.to_string()]),
        Action::PrApprove { slug, number } => {
            float(ctx, slug, &["approve", slug, &number.to_string()])
        }
    }
}

fn probe() -> Result<()> {
    gh::run(&["--version"])
        .map(|_| ())
        .context("the GitHub CLI did not run; install gh or point GIT_OBS_GH at it")
}

fn show(home: &Home, popup: &Popup) -> Result<()> {
    probe()?;
    match popup {
        Popup::Runs { slug } => runs::run(home, slug),
        Popup::Issues { slug } => pick::run(slug, pick::Kind::Issues),
        Popup::Prs { slug } => pick::run(slug, pick::Kind::Prs),
        Popup::Merge { slug, number } => merge::run(home, slug, *number),
        Popup::Approve { slug, number } => merge::approve(home, slug, *number),
    }
}

pub fn popup(home: &Home, popup: Popup) -> Result<()> {
    let outcome = show(home, &popup);
    if let Err(err) = &outcome {
        println!("{}", term::paint(term::RED, &format!("error: {err:#}")));
    }
    let acted = matches!(popup, Popup::Merge { .. } | Popup::Approve { .. });
    if acted || outcome.is_err() {
        term::wait_for_key()?;
    }
    Ok(())
}
