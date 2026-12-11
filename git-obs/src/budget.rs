use std::collections::VecDeque;

use chrono::{DateTime, Duration, Utc};

use crate::state::Usage;

fn window() -> Duration {
    Duration::hours(1)
}

#[derive(Debug, Default)]
pub struct Ledger {
    entries: VecDeque<(DateTime<Utc>, u32)>,
}

impl Ledger {
    pub fn record(&mut self, at: DateTime<Utc>, amount: u32) {
        let cutoff = at - window();
        while self
            .entries
            .front()
            .is_some_and(|(seen, _)| *seen <= cutoff)
        {
            self.entries.pop_front();
        }
        self.entries.push_back((at, amount));
    }

    pub fn spent(&self, now: DateTime<Utc>) -> u32 {
        let cutoff = now - window();
        self.entries
            .iter()
            .filter(|(seen, _)| *seen > cutoff)
            .map(|(_, amount)| amount)
            .sum()
    }
}

#[derive(Debug, Default)]
pub struct Budget {
    graphql: Ledger,
    rest: Ledger,
}

impl Budget {
    pub fn record_graphql(&mut self, at: DateTime<Utc>, cost: u32) {
        self.graphql.record(at, cost);
    }

    pub fn record_rest(&mut self, at: DateTime<Utc>) {
        self.rest.record(at, 1);
    }

    pub fn graphql_exhausted(&self, now: DateTime<Utc>, hourly_budget: u32) -> bool {
        self.graphql.spent(now) >= hourly_budget
    }

    pub fn rest_exhausted(&self, now: DateTime<Utc>, hourly_budget: u32) -> bool {
        self.rest.spent(now) >= hourly_budget
    }

    pub fn usage(&self, now: DateTime<Utc>, hourly_budget: u32) -> Usage {
        Usage {
            graphql_points_last_hour: self.graphql.spent(now),
            rest_requests_last_hour: self.rest.spent(now),
            hourly_budget,
            throttled: self.graphql_exhausted(now, hourly_budget)
                || self.rest_exhausted(now, hourly_budget),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + Duration::minutes(minute)
    }

    #[test]
    fn spending_leaves_the_window_after_an_hour() {
        let mut ledger = Ledger::default();
        ledger.record(at(0), 3);
        ledger.record(at(30), 2);
        assert_eq!(ledger.spent(at(30)), 5);
        assert_eq!(ledger.spent(at(59)), 5);
        assert_eq!(ledger.spent(at(60)), 2);
        assert_eq!(ledger.spent(at(90)), 0);
    }

    #[test]
    fn old_entries_are_discarded_when_recording() {
        let mut ledger = Ledger::default();
        for minute in 0..200 {
            ledger.record(at(minute), 1);
        }
        assert_eq!(ledger.entries.len(), 60);
        assert_eq!(ledger.spent(at(199)), 60);
    }

    #[test]
    fn graphql_is_exhausted_by_points_not_by_query_count() {
        let mut budget = Budget::default();
        budget.record_graphql(at(0), 4);
        assert!(!budget.graphql_exhausted(at(1), 5));
        budget.record_graphql(at(1), 1);
        assert!(budget.graphql_exhausted(at(1), 5));
        assert!(!budget.rest_exhausted(at(1), 5));
        assert!(!budget.graphql_exhausted(at(60), 5));
        assert!(budget.graphql_exhausted(at(60), 1));
    }

    #[test]
    fn usage_reports_both_ledgers_and_throttles_on_either() {
        let mut budget = Budget::default();
        budget.record_graphql(at(0), 1);
        budget.record_rest(at(0));
        budget.record_rest(at(1));
        assert_eq!(
            budget.usage(at(2), 3),
            Usage {
                graphql_points_last_hour: 1,
                rest_requests_last_hour: 2,
                hourly_budget: 3,
                throttled: false,
            }
        );
        budget.record_rest(at(2));
        assert!(budget.usage(at(2), 3).throttled);
        assert!(!budget.usage(at(61), 3).throttled);
    }
}
