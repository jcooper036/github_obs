# github_obs

GitHub from the command line, as a status bar in Rex.

## git-obs

A status bar at the bottom of every Rex tab. It shows the trunk build of every tracked repository, and for the repository the focused pane is in: open issues, open pull requests, and a dot per pull request that is yours or waiting on your review.

### Install

```bash
git clone git@github.com:jcooper036/github_obs.git ~/github_obs
cargo install --path ~/github_obs/git-obs
```

Install from the main checkout, not a worktree: `git-obs update` rebuilds from the directory the binary was built in.

`rex/git-obs.lua` starts `git-obs rexd` and binds `ctrl+a>g`. Load it from `init.lua` (the Rex config, which lives outside this repository):

```lua
package.path = os.getenv("HOME") .. "/github_obs/rex/?.lua;" .. package.path
require("git-obs")
```

Then `rex config check && rex config reload`. `git-obs update` reinstalls from the checkout it was built from. `git-obs doctor` checks the token, Rex and the last poll.

Set Rex's pane headers to Hidden (Settings > Interface > Panes). Rex will not make a pane shorter than about 105 px, so the bar is 7 rows; with headers shown it loses two of them.

### Tracked repositories live in `~/.git_tools`, not in this repository

```bash
git-obs add ~/some/checkout
git-obs add --slug owner/name
```

`--slug` tracks a repository that is not cloned on this machine. `logins` in `~/.git_tools/config.toml` lists other accounts whose pull requests count as yours, such as a bot.

### One poller serves every bar

The first bar starts `git-obs poll`. It writes `~/.git_tools/state.json` and every bar reads that file, so the number of tabs does not change the number of GitHub requests. The poller exits ten minutes after the last bar closes.

### Polling stays under 5% of GitHub's hourly limits

The poller asks GitHub whether each repository's workflow runs or pull request list changed, using conditional requests that are free when the answer is no. Only a change, `full_refresh_seconds` without one, or you arriving somewhere (below) triggers the full query, which costs one GraphQL point. A ledger caps both kinds of request at `hourly_budget` per hour and the bar says when it is throttled.

It polls only while someone is looking. Each bar reports whether its tab is the visible one, and whether the bar pane has focus, in `~/.git_tools/presence/`. The poller is quiet unless all of these hold:

- a bar's tab is visible
- Rex is the frontmost macOS app (`rex_bundle_id`)
- the machine has had input in the last `idle_after_seconds` (0 turns this off)

While open, it polls every `poll_seconds` (default 10) when the tab is visible, or every `pane_poll_seconds` (default 10) when the bar pane has focus. It also polls at once, and runs the full query whether or not anything changed, when a tab becomes visible, when the bar pane gains focus, when the focused pane moves into a different tracked repository, or when Rex or the machine comes back, but never twice within `min_poll_gap_seconds`. A request made through `git-obs add`, `rm`, `poll --once` or a bar action is honoured whatever the gate says. A merge queued for when checks go green waits until the poller is polling again.

Rex does not say which session the app is showing, so a bar in the active tab of any session counts as visible. This costs nothing extra: requests depend on the tracked repositories, not on the number of bars. On a machine without `lsappinfo` and `ioreg`, such as a remote Linux session, Rex focus and idleness are unknown and treated as open; `git-obs` writes the state to `poller.log` as `event=gate`.

All of these are in `~/.git_tools/config.toml`, which `git-obs` creates empty on first run and rewrites with only the settings that differ from the defaults. A setting you leave out follows the default in the installed version, so a changed default reaches you on the next install. A setting that differs stays as you wrote it; one that equals the default is dropped the next time `git-obs` rewrites the file, for example on `add` or `rm`.

A braille spinner at the right end of the bar's first row shows while a poll is in flight, for at least 0.8 seconds. The poller writes `~/.git_tools/polling` for the length of the poll and the bars watch it.

### The bar follows the focused pane

The directory of the pane's foreground process decides the repository, so a worktree under a tracked checkout counts as that repository. `ctrl+a>g` moves focus to the bar, reopening it across the bottom of the tab if it was closed, and Esc returns to the pane you came from.

A session on another machine gets its bar from that machine: `ctrl+a>g` runs `git-obs focus` there, so `git-obs` must be installed and the repositories tracked on the machine that owns the session, not the one you are typing on. If no bar appears, `/tmp/git-obs-focus.log` on that machine has the output.

### Dot colours, highest priority first

| Dot | Meaning |
| --- | --- |
| orange | merge conflict |
| white | draft |
| red | build failing |
| red ring | changes requested |
| yellow, pulsing | building |
| blue | approved |
| green | ready, build passing |
| diamond | waiting locally for green checks |
| `a` | GitHub auto-merge enabled |
| `?` | your review requested on a linked or queued PR |

Each PR appears once. Queue takes precedence over Linked, then RevReq and MyPRs. Asking for your review again after you requested changes clears the red ring.

### Keys

| Item | Key | Effect |
| --- | --- | --- |
| trunk, failing | Enter | agent pane: investigate, fix, open a pull request |
| trunk, otherwise | Enter | floating build timeline |
| Issues, PRs | Enter | floating picker; Enter shows the item |
| blue dot | Enter | merge |
| green dot | Enter | review it yourself |
| white dot | Enter | agent pane: finish the draft and mark it ready |
| yellow dot | Enter | floating build progress for that pull request |
| red, red ring, orange dot | Enter | agent pane: make the changes reviews asked for, fix the build and conflicts, push |
| any dot | `r` | review it yourself in a large floating window on this tab |
| any dot | `c` | agent pane that reads the pull request and waits for your questions |
| any dot | `g` | agent pane: review and post it as a comment |
| any dot | `m` | file manifest, then approve and squash-merge |
| any dot | `x` | file manifest, then close with a comment you type; empty cancels |
| any dot | `v`, then left/right | select a run of dots in the group; shift+left/right does the same |
| any dot | `*` | select every dot in the group with the same colour |
| PR | Space | toggle a PR in the selection, including across rows |
| PR or selection | `s` | ask an agent to prepare a stack or sync an existing one |
| PR or selection | `q`, `u` | preview and confirm enqueue or dequeue on GitHub |
| selection | Enter, `c`, `g` | one agent pane for all of them, started in the repository checkout |

Arrow keys move between items and rows. Agent panes open as a column on the right. Acting again on something that still has an agent pane or review window focuses it.

### Your review runs in Octo, and git-obs handles the merge

`r` opens a floating window over the tab, in the pull request's worktree, and runs `review_command` from the config, by default `nvim -c 'Octo pr edit {number} {slug}' -c 'Octo review'`. The first tab is the pull request itself, with its description and existing comments, and the second is the diff; `gt` switches between them. The pull request is fetched while the editor starts, so a failed fetch is reported when the editor exits. Comments and the decision are made there: `,ca` comments on a line or selection, `,vs` opens the submit window, then `,a` approves, `,c` comments and `,r` requests changes. `,?` lists the keys for the buffer you are in. The Octo setup is in `nvim/custom/plugins.lua`.

When the editor exits, git-obs looks at what you submitted. After an approval it offers to merge; on your own pull request, which GitHub will not let you approve, it offers without one. It refuses, saying why, if the branch moved since the review opened, checks are failing, it conflicts with its base, a review requests changes, or it is a draft. A build still running is not a refusal: it merges when green. A review left unsubmitted is reported as pending.

### Opening an agent on a pull request means work on it

The agent is told to do everything reviews requested, including requests that widen the pull request's scope, and may only report without changing anything when no review asks for anything, checks pass and there are no conflicts. It is given the state the bar showed and told to test for conflicts with `git merge-tree` against the base branch, because GitHub's `mergeable` is stale right after the base moves.

### A stack expresses dependency. A queue orders delivery.

`(● ●)` is a native GitHub stack, bottom first. `●→#42` only targets the branch of #42. Register linked branches with `git-obs stack create 42 43`, append with `git-obs stack add 43 44`, or open the stack agent with `git-obs stack sync 43`. Do not stack independent work.

`[● ●]` is GitHub's queue for one target branch, in queue order. `q` submits reviewed PRs in selection order. A stack includes the open layers below the selection. `u` removes a queued layer and the layers above it. Review the full list before confirming. Separate submissions are not atomic; if one fails, earlier entries stay queued.

`git-obs stack status --json` and `git-obs queue status --json` read GitHub live. `git-obs status --json` reads the cache. Use `-R OWNER/REPO` outside a checkout.

### A single merge cannot land an unseen layer

`m` shows a separate manifest and confirmation for each selected PR, then checks the head and base again. Declining stops the sequence. Land native stacks from the bottom or use `q`. Resolve unregistered dependencies with `s` first. A build can wait locally for the poller or use GitHub auto-merge. Neither is a merge queue. Esc clears a selection; `r` and `x` act on one PR at a time.

### Approvals come from your own `gh` login

The bar and its floating windows run in your terminal's environment. Agent panes run `agent` from the config through an interactive shell, so they get whatever identity your shell gives that command.
