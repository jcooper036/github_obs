use crate::config::Config;
use crate::home::Home;
use crate::state::State;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Trunk { slug: String },
    Issues { slug: String },
    Prs { slug: String },
    PrOpen { slug: String, number: u64 },
    PrReview { slug: String, number: u64 },
    PrMerge { slug: String, number: u64 },
    PrApprove { slug: String, number: u64 },
    PrsOpen { slug: String, numbers: Vec<u64> },
    PrsReview { slug: String, numbers: Vec<u64> },
}

pub struct ActionCtx<'a> {
    pub home: &'a Home,
    pub config: &'a Config,
    pub state: &'a State,
    pub session: &'a str,
    pub window_id: &'a str,
    pub bar_block: &'a str,
}
