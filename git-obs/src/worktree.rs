use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::proc;

pub fn find(repo: &Path, branch: &str) -> Result<Option<PathBuf>> {
    let listing = proc::capture("git", &["worktree", "list", "--porcelain"], Some(repo))?;
    Ok(find_in_listing(&listing, branch))
}

pub fn find_in_listing(listing: &str, branch: &str) -> Option<PathBuf> {
    let wanted = format!("branch refs/heads/{branch}");
    let mut current: Option<&str> = None;
    for line in listing.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            current = Some(path);
        } else if line == wanted {
            return current.map(PathBuf::from);
        }
    }
    None
}

pub fn ensure(repo: &Path, branch: &str) -> Result<PathBuf> {
    if let Some(existing) = find(repo, branch)? {
        return Ok(existing);
    }
    proc::capture("git", &["fetch", "origin", branch], Some(repo))?;
    let dest = repo.join(".worktrees").join(branch);
    let dest_arg = dest.to_string_lossy().to_string();
    let local = format!("refs/heads/{branch}");
    let known = proc::capture(
        "git",
        &["show-ref", "--verify", "--quiet", &local],
        Some(repo),
    )
    .is_ok();
    if known {
        proc::capture("git", &["worktree", "add", &dest_arg, branch], Some(repo))?;
    } else {
        let remote = format!("origin/{branch}");
        proc::capture(
            "git",
            &[
                "worktree", "add", "--track", "-b", branch, &dest_arg, &remote,
            ],
            Some(repo),
        )?;
    }
    Ok(dest)
}

pub fn remove(repo: &Path, branch: &str) -> Result<Option<PathBuf>> {
    let Some(path) = find(repo, branch)? else {
        return Ok(None);
    };
    if path == repo {
        return Ok(None);
    }
    let path_arg = path.to_string_lossy().to_string();
    proc::capture("git", &["worktree", "remove", &path_arg], Some(repo))?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_worktree_holding_a_branch() {
        let listing = "worktree /src/app\nHEAD aaa\nbranch refs/heads/trunk\n\nworktree /src/app/.worktrees/fix/login\nHEAD bbb\nbranch refs/heads/fix/login\n\nworktree /src/app/.worktrees/loose\nHEAD ccc\ndetached\n";
        assert_eq!(
            find_in_listing(listing, "fix/login"),
            Some(PathBuf::from("/src/app/.worktrees/fix/login"))
        );
        assert_eq!(find_in_listing(listing, "fix"), None);
        assert_eq!(find_in_listing(listing, "loose"), None);
    }
}
