# Moving from dotfiles to github_obs

`git-obs` used to live in `~/dotfiles/gh-tools/`. It now lives here, with its history. State in `~/.git_tools` (tracked repositories, `config.toml`) is untouched; nothing there needs to change.

| Was | Now |
| --- | --- |
| `~/dotfiles/gh-tools/git-obs` | `~/github_obs/git-obs` |
| `~/dotfiles/gh-tools/README.md` | `~/github_obs/README.md` |
| Rex glue inline in `~/dotfiles/rex/init.lua` | `~/github_obs/rex/git-obs.lua`, loaded from `init.lua` |

## Steps on each machine

1. Clone the repository.

   ```bash
   git clone git@github.com:jcooper036/github_obs.git ~/github_obs
   ```

2. Reinstall the binary from the new checkout. The installed one remembers `~/dotfiles/gh-tools/git-obs` as its source, so `git-obs update` fails once that directory is gone.

   ```bash
   cargo install --path ~/github_obs/git-obs --locked
   ```

   Do this from the main checkout, not a worktree: `git-obs update` rebuilds from the directory the binary was built in.

3. Pull the dotfiles change that removes `gh-tools/` and replaces the git-obs block in `rex/init.lua` with:

   ```lua
   package.path = os.getenv("HOME") .. "/github_obs/rex/?.lua;" .. package.path
   local loaded, err = pcall(require, "git-obs")
   if not loaded then print("git-obs not loaded: " .. err) end
   ```

   A dotfiles checkout that predates that change still works: it carries its own copy of the block. Do not load both, or the key binding and `git-obs rexd` are registered twice.

4. Reload Rex, which does not watch its config.

   ```bash
   rex config check && rex config reload
   ```

5. Check.

   ```bash
   git-obs doctor
   git-obs update
   ```

   `update` should build from `~/github_obs/git-obs`.

## Machines without `~/github_obs`

The `pcall` means a machine that should not run git-obs loads the rest of the Rex config and skips the bar. A bare `require("git-obs")` raises an error when the file is missing, and that stops the whole config from loading.

## Remote sessions

`ctrl+a>g` runs `git-obs focus` on the machine that owns the session, so the binary must be installed there with the same steps. Clone and install on that machine; its `~/.git_tools` is separate.

## Working on git-obs

Work in a worktree of `~/github_obs` and merge back before relying on `git-obs update`. Open PRs against `github_obs`, not `dotfiles`.
