use crate::config::Config;
use crate::home::Home;
use crate::state::State;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Trunk { slug: String },
    Issues { slug: String },
    Prs { slug: String },
    PrOpen { slug: String, number: u64 },
    PrReady { slug: String, number: u64 },
    PrReview { slug: String, number: u64 },
    PrAgentReview { slug: String, number: u64 },
    PrChat { slug: String, number: u64 },
    PrChecks { slug: String, number: u64 },
    PrMerge { slug: String, number: u64 },
    PrClose { slug: String, number: u64 },
    PrsOpen { slug: String, numbers: Vec<u64> },
    PrsAgentReview { slug: String, numbers: Vec<u64> },
    PrsChat { slug: String, numbers: Vec<u64> },
    PrsStack { slug: String, numbers: Vec<u64> },
    PrsMerge { slug: String, numbers: Vec<u64> },
    Enqueue { slug: String, numbers: Vec<u64> },
    Dequeue { slug: String, numbers: Vec<u64> },
}

pub struct ActionCtx<'a> {
    pub home: &'a Home,
    pub config: &'a Config,
    pub state: &'a State,
    pub session: &'a str,
    pub window_id: &'a str,
    pub bar_block: &'a str,
}
