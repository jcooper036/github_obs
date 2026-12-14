use std::process::Command;

use anyhow::{Context, Result};

use super::pr;
use super::term::{self, GREY, RED, paint};
use crate::gh;
use crate::home::Home;

pub fn gh_args(slug: &str, number: u64, comment: &str) -> Vec<String> {
    let number = number.to_string();
    ["pr", "close", &number, "-R", slug, "--comment", comment]
        .into_iter()
        .map(String::from)
        .collect()
}

pub fn run(home: &Home, slug: &str, number: u64) -> Result<()> {
    let live = pr::fetch(slug, number)?;
    pr::show(slug, &live);
    let comment = term::read_line("closing comment (empty cancels): ")?;
    if comment.is_empty() {
        println!("nothing was changed");
        return Ok(());
    }
    if !term::confirm(&format!("close #{number} with this comment?"))? {
        println!("nothing was changed");
        return Ok(());
    }
    let args = gh_args(slug, number, &comment);
    println!("{}", paint(GREY, &format!("$ gh {}", args.join(" "))));
    let status = Command::new(gh::program())
        .args(&args)
        .status()
        .context("running gh")?;
    if !status.success() {
        println!("{}", paint(RED, &format!("gh exited with {status}")));
        return Ok(());
    }
    home.touch(&home.refresh_path())
}

#[cfg(test)]
mod tests {
    use super::gh_args;

    #[test]
    fn the_comment_is_one_argument() {
        let args = gh_args("acme/widgets", 7, "superseded by #9; thanks");
        assert_eq!(
            args,
            [
                "pr",
                "close",
                "7",
                "-R",
                "acme/widgets",
                "--comment",
                "superseded by #9; thanks"
            ]
        );
    }
}
