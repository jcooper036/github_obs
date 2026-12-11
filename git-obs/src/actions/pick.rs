use std::io::{ErrorKind, Write};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};
use serde::Deserialize;

use super::term::{self, YELLOW, paint, shell_quote};
use crate::gh;

const TITLE_WIDTH: usize = 70;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Issues,
    Prs,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Kind::Issues => "issue",
            Kind::Prs => "pr",
        }
    }
}

#[derive(Deserialize)]
struct Author {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    number: u64,
    title: String,
    author: Author,
    updated_at: DateTime<Utc>,
}

pub fn rows(json: &str) -> Result<String> {
    let items: Vec<Item> = serde_json::from_str(json).context("parsing gh list output")?;
    let mut text = String::new();
    for item in items {
        let title: String = item.title.chars().take(TITLE_WIDTH).collect();
        let updated = item
            .updated_at
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M");
        text.push_str(&format!(
            "{:<6} {title:<TITLE_WIDTH$}  {:<20} {updated}\n",
            item.number, item.author.login
        ));
    }
    Ok(text)
}

fn view_command(kind: Kind, slug: &str, width: &str, extra: &str) -> String {
    format!(
        "GH_FORCE_TTY={width} {} {} view {{1}} -R {}{extra}",
        shell_quote(&gh::program()),
        kind.noun(),
        shell_quote(slug)
    )
}

pub fn fzf_args(kind: Kind, slug: &str) -> Vec<String> {
    let preview = view_command(kind, slug, "$FZF_PREVIEW_COLUMNS", "");
    let full = view_command(kind, slug, "100%", " --comments | less -R");
    vec![
        "--ansi".to_string(),
        "--layout=reverse".to_string(),
        format!("--prompt={slug} {}s> ", kind.noun()),
        "--header=Enter shows the item, Esc closes".to_string(),
        format!("--preview={preview}"),
        "--preview-window=down,60%,wrap".to_string(),
        format!("--bind=enter:execute({full})"),
    ]
}

fn listing(kind: Kind, slug: &str) -> Result<String> {
    let json = gh::run(&[
        kind.noun(),
        "list",
        "-R",
        slug,
        "--limit",
        "200",
        "--json",
        "number,title,author,updatedAt",
    ])?;
    rows(&json)
}

pub fn run(slug: &str, kind: Kind) -> Result<()> {
    let input = listing(kind, slug)?;
    let spawned = Command::new("fzf")
        .args(fzf_args(kind, slug))
        .stdin(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            println!(
                "{}",
                paint(YELLOW, "fzf is not installed; the picker needs it")
            );
            return term::wait_for_key();
        }
        Err(err) => return Err(err).context("running fzf"),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    child.wait().context("waiting for fzf")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_lead_with_the_number_and_carry_title_and_author() {
        let json = r#"[
            {"author":{"login":"ada"},"number":12,"title":"Fix the login form","updatedAt":"2026-03-01T10:00:00Z"},
            {"author":{"login":"grace"},"number":7,"title":"Add widgets","updatedAt":"2026-02-27T08:30:00Z"}
        ]"#;
        let text = rows(json).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].split_whitespace().next(), Some("12"));
        assert!(lines[0].contains("Fix the login form") && lines[0].contains("ada"));
        assert_eq!(lines[1].split_whitespace().next(), Some("7"));
        assert_eq!(lines[0].find("ada"), lines[1].find("grace"));
    }

    #[test]
    fn fzf_views_the_selected_number_in_the_right_repository() {
        let args = fzf_args(Kind::Prs, "acme/widgets");
        let preview = args
            .iter()
            .find(|arg| arg.starts_with("--preview="))
            .unwrap();
        assert!(preview.contains("pr view {1} -R 'acme/widgets'"));
        let bind = args.iter().find(|arg| arg.starts_with("--bind=")).unwrap();
        assert!(bind.starts_with("--bind=enter:execute("));
        assert!(bind.contains("pr view {1} -R 'acme/widgets' --comments | less -R"));
        let issues = fzf_args(Kind::Issues, "acme/widgets");
        assert!(issues.iter().any(|arg| arg.contains("issue view {1}")));
    }
}
