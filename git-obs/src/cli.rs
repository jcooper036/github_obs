use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "git-obs",
    version,
    about = "GitHub status for the repositories you track, as a bar in every Rex tab",
    arg_required_else_help = true
)]
pub struct Cli {
    #[arg(
        long,
        global = true,
        env = "GIT_TOOLS_HOME",
        help = "State directory (default ~/.git_tools)"
    )]
    pub home: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    #[command(about = "Track the repository in DIR (default: the current directory)")]
    Add(AddArgs),
    #[command(about = "Stop tracking a repository")]
    Rm(RmArgs),
    #[command(about = "List tracked repositories")]
    List,
    #[command(about = "Print the last polled status of every tracked repository")]
    Status(StatusArgs),
    #[command(about = "Inspect or register native GitHub pull request stacks")]
    Stack {
        #[arg(short = 'R', long, global = true, value_name = "OWNER/REPO")]
        repo: Option<String>,
        #[command(subcommand)]
        command: StackCommand,
    },
    #[command(about = "Inspect or change the GitHub merge queue")]
    Queue {
        #[arg(short = 'R', long, global = true, value_name = "OWNER/REPO")]
        repo: Option<String>,
        #[command(subcommand)]
        command: QueueCommand,
    },
    #[command(about = "Poll GitHub and keep ~/.git_tools/state.json current")]
    Poll(PollArgs),
    #[command(about = "Draw the status bar in this Rex pane")]
    Bar,
    #[command(about = "Add a bar to every tab the Rex app opens and keep it at its minimum height")]
    Rexd,
    #[command(about = "Add a bar across the bottom of a Rex tab")]
    Attach(TabArgs),
    #[command(about = "Move keyboard focus to a Rex tab's bar, adding the bar if the tab has none")]
    Focus(TabArgs),
    #[command(about = "Run one of the bar's floating windows")]
    Popup(PopupArgs),
    #[command(about = "Check GitHub credentials, the request budget, and the Rex connection")]
    Doctor,
    #[command(about = "Rebuild and reinstall git-obs from its source checkout")]
    Update,
}

#[derive(Subcommand)]
pub enum StackCommand {
    Status(StatusArgs),
    #[command(about = "Register linked branches, bottom PR first")]
    Create {
        #[arg(required = true, num_args = 2..)]
        numbers: Vec<u64>,
    },
    #[command(about = "Append PRs above the stack containing the first PR")]
    Add {
        #[arg(required = true, num_args = 2..)]
        numbers: Vec<u64>,
    },
    #[command(about = "Open the configured agent to synchronize a stack by member PR")]
    Sync {
        number: u64,
    },
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum QueueCommand {
    Status(StatusArgs),
    #[command(about = "Confirm and enqueue reviewed PRs in selection order")]
    Add {
        #[arg(required = true)]
        numbers: Vec<u64>,
    },
    #[command(about = "Confirm and remove queued PRs")]
    Remove {
        #[arg(required = true)]
        numbers: Vec<u64>,
    },
}

#[derive(Args)]
pub struct TabArgs {
    #[arg(
        long,
        value_name = "SESSION",
        help = "Session id (default: this pane's session)"
    )]
    pub session: Option<String>,
    #[arg(
        long,
        value_name = "WINDOW",
        requires = "session",
        help = "Tab id (default with --session: its active tab)"
    )]
    pub window: Option<String>,
}

#[derive(Args)]
pub struct AddArgs {
    #[arg(
        value_name = "DIR",
        help = "A directory inside the repository, or with --slug where its clone will live"
    )]
    pub dir: Option<PathBuf>,
    #[arg(
        long,
        value_name = "OWNER/NAME",
        help = "Track a repository that is not cloned here (DIR defaults to ~/NAME)"
    )]
    pub slug: Option<String>,
}

#[derive(Args)]
pub struct RmArgs {
    #[arg(value_name = "OWNER/NAME")]
    pub slug: String,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct StatusArgs {
    #[arg(long, help = "Print the state as JSON")]
    pub json: bool,
}

#[derive(Args)]
pub struct PollArgs {
    #[arg(long, help = "Refresh once and exit")]
    pub once: bool,
}

#[derive(Args)]
pub struct PopupArgs {
    #[command(subcommand)]
    pub popup: Popup,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum Popup {
    #[command(about = "Build progress of the trunk's newest commit, with times")]
    Runs { slug: String },
    #[command(about = "Pick from the open issues")]
    Issues { slug: String },
    #[command(about = "Pick from the open pull requests")]
    Prs { slug: String },
    #[command(about = "Build progress of a pull request's newest commit, with times")]
    Checks { slug: String, number: u64 },
    #[command(about = "Show a pull request's files, then approve and merge it")]
    Merge { slug: String, number: u64 },
    MergeEach {
        slug: String,
        #[arg(required = true)]
        numbers: Vec<u64>,
    },
    Queue {
        slug: String,
        #[command(subcommand)]
        command: QueueCommand,
    },
    #[command(about = "Show a pull request's files, then close it with a comment")]
    Close { slug: String, number: u64 },
    #[command(
        about = "Review a pull request in the editor, then offer to merge it if you approved"
    )]
    Review { slug: String, number: u64 },
}
