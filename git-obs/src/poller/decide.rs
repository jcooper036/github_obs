use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

use crate::presence::{Entry, Level};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NoState,
    Dirty,
    Requested,
    Woke,
    Timed,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoState => "no_state",
            Self::Dirty => "dirty",
            Self::Requested => "refresh_file",
            Self::Woke => "woke",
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
    pub woke: bool,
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
    if inputs.woke {
        return Some(Reason::Woke);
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
pub enum Gate {
    NoBar,
    RexBackground,
    Idle,
    Open(Level),
}

impl Gate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoBar => "no_visible_bar",
            Self::RexBackground => "rex_not_frontmost",
            Self::Idle => "machine_idle",
            Self::Open(Level::Tab) => "open_tab",
            Self::Open(Level::Pane) => "open_pane",
        }
    }
}

pub fn gate(
    seen: Option<Entry>,
    rex_frontmost: Option<bool>,
    idle_seconds: Option<u64>,
    idle_after_seconds: u64,
) -> Gate {
    let Some(seen) = seen else {
        return Gate::NoBar;
    };
    if rex_frontmost == Some(false) {
        return Gate::RexBackground;
    }
    let idle = idle_after_seconds > 0 && idle_seconds.is_some_and(|s| s >= idle_after_seconds);
    if idle {
        return Gate::Idle;
    }
    Gate::Open(seen.level)
}

#[derive(Debug, Clone, Copy)]
pub struct PollInputs {
    pub gate: Gate,
    pub woke: bool,
    pub since_last: Option<Duration>,
    pub poll_seconds: u64,
    pub pane_poll_seconds: u64,
    pub min_gap_seconds: u64,
}

pub fn poll_due(inputs: &PollInputs) -> bool {
    let Gate::Open(level) = inputs.gate else {
        return false;
    };
    let Some(since) = inputs.since_last else {
        return true;
    };
    if since < Duration::from_secs(inputs.min_gap_seconds) {
        return false;
    }
    let interval = match level {
        Level::Tab => inputs.poll_seconds,
        Level::Pane => inputs.pane_poll_seconds,
    };
    inputs.woke || since >= Duration::from_secs(interval.max(1))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::{config::Config, machine};

    fn at(second: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + chrono::Duration::seconds(second)
    }

    fn quiet() -> RefreshInputs {
        RefreshInputs {
            now: at(30),
            refreshed_at: Some(at(0)),
            dirty: false,
            requested_at: None,
            woke: false,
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
    fn arriving_refreshes_in_full_even_when_nothing_changed() {
        let woke = RefreshInputs {
            woke: true,
            ..quiet()
        };
        assert_eq!(refresh(&woke), Decision::Refresh(Reason::Woke));
        let throttled = RefreshInputs {
            graphql_exhausted: true,
            ..woke
        };
        assert_eq!(refresh(&throttled), Decision::Throttled(Reason::Woke));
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
    fn gate_is_closed_without_a_visible_bar_or_without_rex_focus() {
        let seen = Some(Entry {
            level: Level::Tab,
            since_ms: 0,
        });
        assert_eq!(gate(None, Some(true), Some(0), 300), Gate::NoBar);
        assert_eq!(gate(seen, Some(false), Some(0), 300), Gate::RexBackground);
        assert_eq!(gate(seen, Some(true), Some(300), 300), Gate::Idle);
        assert_eq!(
            gate(seen, Some(true), Some(299), 300),
            Gate::Open(Level::Tab)
        );
    }

    #[test]
    fn remote_polling_still_requires_a_visible_bar() {
        let config: Config =
            toml::from_str("require_rex_frontmost = false\nidle_after_seconds = 0").unwrap();
        let host = machine::sample(&config);
        assert_eq!(host, machine::Machine::default());
        let decide = |seen| {
            gate(
                seen,
                host.rex_frontmost,
                host.idle_seconds,
                config.idle_after_seconds,
            )
        };
        assert_eq!(decide(None), Gate::NoBar);
        for level in [Level::Tab, Level::Pane] {
            let seen = Some(Entry { level, since_ms: 0 });
            assert_eq!(decide(seen), Gate::Open(level));
        }
    }

    #[test]
    fn unknown_machine_state_does_not_close_the_gate() {
        let seen = Some(Entry {
            level: Level::Pane,
            since_ms: 0,
        });
        assert_eq!(gate(seen, None, None, 300), Gate::Open(Level::Pane));
        assert_eq!(
            gate(seen, Some(true), Some(9_999), 0),
            Gate::Open(Level::Pane)
        );
    }

    fn due_inputs() -> PollInputs {
        PollInputs {
            gate: Gate::Open(Level::Tab),
            woke: false,
            since_last: Some(Duration::from_secs(5)),
            poll_seconds: 10,
            pane_poll_seconds: 4,
            min_gap_seconds: 3,
        }
    }

    #[test]
    fn interval_follows_the_level_of_attention() {
        let tab = due_inputs();
        let pane = PollInputs {
            gate: Gate::Open(Level::Pane),
            ..tab
        };
        assert!(!poll_due(&tab));
        assert!(poll_due(&pane));
        let later = PollInputs {
            since_last: Some(Duration::from_secs(10)),
            ..tab
        };
        assert!(poll_due(&later));
    }

    #[test]
    fn a_wake_polls_at_once_but_never_inside_the_minimum_gap() {
        let woke = PollInputs {
            woke: true,
            ..due_inputs()
        };
        assert!(poll_due(&woke));
        let flapping = PollInputs {
            since_last: Some(Duration::from_secs(2)),
            ..woke
        };
        assert!(!poll_due(&flapping));
    }

    #[test]
    fn a_closed_gate_never_polls_and_a_first_poll_is_immediate() {
        for gate in [Gate::NoBar, Gate::RexBackground, Gate::Idle] {
            let closed = PollInputs {
                gate,
                woke: true,
                since_last: None,
                ..due_inputs()
            };
            assert!(!poll_due(&closed));
        }
        let first = PollInputs {
            since_last: None,
            ..due_inputs()
        };
        assert!(poll_due(&first));
    }
}
