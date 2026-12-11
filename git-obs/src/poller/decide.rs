use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NoState,
    Dirty,
    Requested,
    Timed,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoState => "no_state",
            Self::Dirty => "dirty",
            Self::Requested => "refresh_file",
            Self::Timed => "timed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Refresh(Reason),
    Throttled(Reason),
    Skip,
}

#[derive(Debug, Clone, Copy)]
pub struct RefreshInputs {
    pub now: DateTime<Utc>,
    pub refreshed_at: Option<DateTime<Utc>>,
    pub dirty: bool,
    pub requested_at: Option<DateTime<Utc>>,
    pub full_refresh_seconds: u64,
    pub graphql_exhausted: bool,
}

fn wanted(inputs: &RefreshInputs) -> Option<Reason> {
    let Some(refreshed_at) = inputs.refreshed_at else {
        return Some(Reason::NoState);
    };
    if inputs.dirty {
        return Some(Reason::Dirty);
    }
    if inputs.requested_at.is_some_and(|at| at > refreshed_at) {
        return Some(Reason::Requested);
    }
    let elapsed = (inputs.now - refreshed_at).num_seconds();
    let due = i64::try_from(inputs.full_refresh_seconds).unwrap_or(i64::MAX);
    (elapsed >= due).then_some(Reason::Timed)
}

pub fn refresh(inputs: &RefreshInputs) -> Decision {
    match wanted(inputs) {
        None => Decision::Skip,
        Some(reason) if inputs.graphql_exhausted => Decision::Throttled(reason),
        Some(reason) => Decision::Refresh(reason),
    }
}

pub fn heartbeat_expired(
    heartbeat: Option<SystemTime>,
    started: SystemTime,
    now: SystemTime,
    limit: Duration,
) -> bool {
    let alive_at = heartbeat.map_or(started, |beat| beat.max(started));
    now.duration_since(alive_at)
        .is_ok_and(|quiet| quiet >= limit)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cadence {
    pub idle: bool,
    pub poll_seconds: u64,
    pub full_refresh_seconds: u64,
}

impl Cadence {
    pub fn active(config: &Config) -> Self {
        Self {
            idle: false,
            poll_seconds: config.poll_seconds,
            full_refresh_seconds: config.full_refresh_seconds,
        }
    }

    pub fn idle(config: &Config) -> Self {
        Self {
            idle: true,
            poll_seconds: config.idle_poll_seconds,
            full_refresh_seconds: config.idle_full_refresh_seconds,
        }
    }
}

pub fn cadence(config: &Config, activity: Option<SystemTime>, now: SystemTime) -> Cadence {
    let limit = Duration::from_secs(config.idle_after_seconds);
    let recent =
        activity.is_some_and(|at| now.duration_since(at).map_or(true, |quiet| quiet < limit));
    if recent {
        Cadence::active(config)
    } else {
        Cadence::idle(config)
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(second: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + chrono::Duration::seconds(second)
    }

    fn quiet() -> RefreshInputs {
        RefreshInputs {
            now: at(30),
            refreshed_at: Some(at(0)),
            dirty: false,
            requested_at: None,
            full_refresh_seconds: 60,
            graphql_exhausted: false,
        }
    }

    #[test]
    fn nothing_changed_and_not_yet_due_skips() {
        assert_eq!(refresh(&quiet()), Decision::Skip);
    }

    #[test]
    fn first_tick_refreshes() {
        let inputs = RefreshInputs {
            refreshed_at: None,
            ..quiet()
        };
        assert_eq!(refresh(&inputs), Decision::Refresh(Reason::NoState));
    }

    #[test]
    fn changed_etag_refreshes() {
        let inputs = RefreshInputs {
            dirty: true,
            ..quiet()
        };
        assert_eq!(refresh(&inputs), Decision::Refresh(Reason::Dirty));
    }

    #[test]
    fn refresh_is_due_once_the_interval_has_passed() {
        let early = RefreshInputs {
            now: at(59),
            ..quiet()
        };
        let due = RefreshInputs {
            now: at(60),
            ..quiet()
        };
        assert_eq!(refresh(&early), Decision::Skip);
        assert_eq!(refresh(&due), Decision::Refresh(Reason::Timed));
    }

    #[test]
    fn refresh_file_counts_only_when_touched_after_the_last_refresh() {
        let stale = RefreshInputs {
            requested_at: Some(at(0)),
            ..quiet()
        };
        let fresh = RefreshInputs {
            requested_at: Some(at(1)),
            ..quiet()
        };
        assert_eq!(refresh(&stale), Decision::Skip);
        assert_eq!(refresh(&fresh), Decision::Refresh(Reason::Requested));
    }

    #[test]
    fn exhausted_budget_blocks_every_reason_but_not_a_skip() {
        let throttled = RefreshInputs {
            graphql_exhausted: true,
            ..quiet()
        };
        assert_eq!(refresh(&throttled), Decision::Skip);
        let dirty = RefreshInputs {
            dirty: true,
            ..throttled
        };
        assert_eq!(refresh(&dirty), Decision::Throttled(Reason::Dirty));
        let timed = RefreshInputs {
            now: at(600),
            ..throttled
        };
        assert_eq!(refresh(&timed), Decision::Throttled(Reason::Timed));
        let first = RefreshInputs {
            refreshed_at: None,
            ..throttled
        };
        assert_eq!(refresh(&first), Decision::Throttled(Reason::NoState));
    }

    #[test]
    fn missing_heartbeat_counts_from_process_start() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let limit = Duration::from_secs(600);
        let after = |seconds: u64| started + Duration::from_secs(seconds);
        assert!(!heartbeat_expired(None, started, after(599), limit));
        assert!(heartbeat_expired(None, started, after(600), limit));
    }

    #[test]
    fn heartbeat_keeps_the_poller_alive_until_it_goes_quiet() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let limit = Duration::from_secs(600);
        let after = |seconds: u64| started + Duration::from_secs(seconds);
        assert!(!heartbeat_expired(
            Some(after(500)),
            started,
            after(1_099),
            limit
        ));
        assert!(heartbeat_expired(
            Some(after(500)),
            started,
            after(1_100),
            limit
        ));
        let before_start = started - Duration::from_secs(5_000);
        assert!(!heartbeat_expired(
            Some(before_start),
            started,
            after(599),
            limit
        ));
        assert!(heartbeat_expired(
            Some(before_start),
            started,
            after(600),
            limit
        ));
    }

    #[test]
    fn polling_slows_once_activity_goes_quiet() {
        let config = Config::default();
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let later = |seconds: u64| start + Duration::from_secs(seconds);
        assert_eq!(
            cadence(&config, Some(start), later(299)),
            Cadence::active(&config)
        );
        assert_eq!(
            cadence(&config, Some(start), later(300)),
            Cadence::idle(&config)
        );
        assert_eq!(cadence(&config, None, later(0)), Cadence::idle(&config));
        assert_eq!(
            cadence(&config, Some(later(5)), later(0)),
            Cadence::active(&config)
        );
        assert!(
            Cadence::idle(&config).full_refresh_seconds
                > Cadence::active(&config).full_refresh_seconds
        );
    }
}
