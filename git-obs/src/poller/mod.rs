mod decide;
mod log;
mod mergeq;
mod status;

use std::collections::HashMap;
use std::env;
use std::fmt::Display;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::mem;
use std::os::unix::process::CommandExt;
use std::process::{self, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Error, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};

use self::decide::{Decision, Gate, PollInputs, RefreshInputs};
use self::log::{Line, Logger};
use crate::budget::Budget;
use crate::config::Config;
use crate::github::{self, Client, Conditional, Snapshot};
use crate::home::Home;
use crate::machine::{self, Machine};
use crate::presence;
use crate::queue;
use crate::state::{State, Usage};

const NAME: &str = "poller";
const HEARTBEAT_LIMIT: Duration = Duration::from_secs(600);
const NAP: Duration = Duration::from_millis(250);
const SAMPLE: Duration = Duration::from_secs(1);

fn unknown<T: Display>(value: Option<T>) -> String {
    value.map_or_else(|| "unknown".to_string(), |value| value.to_string())
}

unsafe extern "C" {
    safe fn setsid() -> i32;
}

fn new_session() -> io::Result<()> {
    if setsid() == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn acquire(home: &Home) -> Result<Option<File>> {
    let path = home.lock_path(NAME);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("locking {}", path.display()))
        }
    }
}

pub fn run(home: &Home, once: bool) -> Result<()> {
    let Some(_lock) = acquire(home)? else {
        if once {
            home.touch(&home.refresh_path())?;
            println!("a poller is already running; asked it for a full refresh");
        }
        return Ok(());
    };
    let mut poller = Poller::start(home)?;
    if once { poller.once() } else { poller.watch() }
}

pub fn ensure_running(home: &Home) -> Result<()> {
    let Some(lock) = acquire(home)? else {
        return Ok(());
    };
    drop(lock);
    let exe = env::current_exe().context("finding the git-obs executable")?;
    let mut command = Command::new(exe);
    command
        .arg("--home")
        .arg(home.root())
        .arg("poll")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(new_session);
    }
    let mut child = command.spawn().context("starting the poller")?;
    thread::spawn(move || child.wait());
    Ok(())
}

pub fn status(home: &Home, json: bool) -> Result<()> {
    let path = home.state_path();
    if !path.exists() {
        bail!(
            "no state at {}; run `git-obs poll --once` or open a bar",
            path.display()
        );
    }
    if json {
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        println!("{}", text.trim_end());
        return Ok(());
    }
    let state = State::load(&path)?.with_context(|| format!("reading {}", path.display()))?;
    print!("{}", status::render(&state, Utc::now()));
    Ok(())
}

#[derive(Default)]
struct Tally {
    not_modified: u32,
    changed: u32,
    other: u32,
    failed: u32,
    skipped: u32,
}

struct Poller<'a> {
    home: &'a Home,
    log: Logger,
    client: Client,
    config: Config,
    config_seen: Option<SystemTime>,
    request_seen: Option<SystemTime>,
    etags: HashMap<String, String>,
    budget: Budget,
    viewer: Option<String>,
    state: Option<State>,
    dirty: bool,
    refreshed_at: Option<DateTime<Utc>>,
    throttled: bool,
    gate: Gate,
    machine: Machine,
    sampled: Option<Instant>,
    seen_since_ms: i64,
    last_poll: Option<Instant>,
}

impl<'a> Poller<'a> {
    fn start(home: &'a Home) -> Result<Self> {
        let log = Logger::new(home.log_path(NAME));
        let client = match Client::connect() {
            Ok(client) => client,
            Err(err) => {
                log.write(Line::new("probe_failed").kv("error", format!("{err:#}")))?;
                return Err(err);
            }
        };
        let config = Config::load(home)?;
        log.write(
            Line::new("start")
                .kv("pid", process::id())
                .kv("repos", config.repos.len()),
        )?;

        Ok(Self {
            home,
            log,
            client,
            config,
            config_seen: home.modified(&home.config_path()),
            request_seen: home.modified(&home.refresh_path()),
            etags: HashMap::new(),
            budget: Budget::default(),
            viewer: State::load(&home.state_path())
                .ok()
                .flatten()
                .map(|state| state.viewer),
            state: None,
            dirty: false,
            refreshed_at: None,
            throttled: false,
            gate: Gate::NoBar,
            machine: Machine::default(),
            sampled: None,
            seen_since_ms: 0,
            last_poll: None,
        })
    }

    fn once(&mut self) -> Result<()> {
        let now = Utc::now();
        if let Err(err) = self.refresh(now, "once") {
            self.report("once", &err)?;
            return Err(err);
        }
        self.store(now)
    }

    fn watch(&mut self) -> Result<()> {
        let started = SystemTime::now();
        loop {
            let beat = self.home.modified(&self.home.heartbeat_path());
            if decide::heartbeat_expired(beat, started, SystemTime::now(), HEARTBEAT_LIMIT) {
                let seen = beat.map_or_else(
                    || "missing".to_string(),
                    |beat| DateTime::<Utc>::from(beat).to_rfc3339_opts(SecondsFormat::Secs, true),
                );
                return self.log.write(
                    Line::new("exit")
                        .kv("heartbeat", seen)
                        .kv("limit_seconds", HEARTBEAT_LIMIT.as_secs()),
                );
            }
            self.tick(Utc::now())?;
            thread::sleep(NAP);
        }
    }

    fn requested(&mut self) -> bool {
        let request = self.home.modified(&self.home.refresh_path());
        mem::replace(&mut self.request_seen, request) != request
    }

    fn sample_machine(&mut self, watched: bool) {
        if !watched {
            self.sampled = None;
            return;
        }
        if self.sampled.is_none_or(|at| at.elapsed() >= SAMPLE) {
            self.machine = machine::sample(&self.config);
            self.sampled = Some(Instant::now());
        }
    }

    fn sense(&mut self) -> Result<bool> {
        let seen = presence::summarize(&presence::live(self.home, SystemTime::now()));
        self.sample_machine(seen.is_some());
        let next = decide::gate(
            seen,
            self.machine.rex_frontmost,
            self.machine.idle_seconds,
            self.config.idle_after_seconds,
        );
        let arrived = seen.is_some_and(|entry| entry.since_ms > self.seen_since_ms);
        self.seen_since_ms = seen.map_or(self.seen_since_ms, |entry| {
            entry.since_ms.max(self.seen_since_ms)
        });
        let was_open = matches!(self.gate, Gate::Open(_));
        let woke = matches!(next, Gate::Open(_)) && (arrived || !was_open);
        if next != self.gate {
            self.gate = next;
            self.log.write(
                Line::new("gate")
                    .kv("state", next.as_str())
                    .kv("rex_frontmost", unknown(self.machine.rex_frontmost))
                    .kv("idle_seconds", unknown(self.machine.idle_seconds)),
            )?;
        }
        Ok(woke)
    }

    fn tick(&mut self, now: DateTime<Utc>) -> Result<()> {
        self.reload_config()?;
        let requested = self.requested();
        let woke = self.sense()?;
        let due = PollInputs {
            gate: self.gate,
            woke,
            since_last: self.last_poll.map(|at| at.elapsed()),
            poll_seconds: self.config.poll_seconds,
            pane_poll_seconds: self.config.pane_poll_seconds,
            min_gap_seconds: self.config.min_poll_gap_seconds,
        };
        if !requested && !decide::poll_due(&due) {
            return Ok(());
        }
        self.last_poll = Some(Instant::now());
        self.home.touch(&self.home.polling_path())?;
        let outcome = self.poll(now, woke);
        let cleared = fs::remove_file(self.home.polling_path());
        outcome?;
        cleared.context("clearing the polling marker")
    }

    fn poll(&mut self, now: DateTime<Utc>, woke: bool) -> Result<()> {
        self.check_repos(now)?;
        let inputs = RefreshInputs {
            now,
            refreshed_at: self.refreshed_at,
            dirty: self.dirty,
            requested_at: self
                .home
                .modified(&self.home.refresh_path())
                .map(DateTime::<Utc>::from),
            woke,
            full_refresh_seconds: self.config.full_refresh_seconds,
            graphql_exhausted: self
                .budget
                .graphql_exhausted(now, self.config.hourly_budget),
        };
        if let Decision::Refresh(reason) = decide::refresh(&inputs)
            && let Err(err) = self.refresh(now, reason.as_str())
        {
            self.report(reason.as_str(), &err)?;
        }
        self.store(now)
    }

    fn report(&self, reason: &str, err: &Error) -> Result<()> {
        self.log.write(
            Line::new("refresh_failed")
                .kv("reason", reason)
                .kv("error", format!("{err:#}")),
        )
    }

    fn reload_config(&mut self) -> Result<()> {
        let seen = self.home.modified(&self.home.config_path());
        if seen == self.config_seen {
            return Ok(());
        }
        self.config_seen = seen;
        match Config::load(self.home) {
            Ok(config) => {
                self.config = config;
                self.sampled = None;
                self.dirty = true;
                self.log
                    .write(Line::new("config_reloaded").kv("repos", self.config.repos.len()))
            }
            Err(err) => self
                .log
                .write(Line::new("config_error").kv("error", format!("{err:#}"))),
        }
    }

    fn check_repos(&mut self, now: DateTime<Utc>) -> Result<()> {
        let paths: Vec<String> = self
            .config
            .repos
            .iter()
            .flat_map(|repo| github::watch_paths(&repo.slug))
            .collect();
        let mut tally = Tally::default();
        for path in paths {
            if self.budget.rest_exhausted(now, self.config.hourly_budget) {
                tally.skipped += 1;
                continue;
            }
            let etag = self.etags.get(&path).map(String::as_str);
            match self.client.conditional(&path, etag) {
                Ok(reply) => self.absorb(now, path, reply, &mut tally)?,
                Err(err) => {
                    tally.failed += 1;
                    self.log.write(
                        Line::new("rest_error")
                            .kv("path", &path)
                            .kv("error", format!("{err:#}")),
                    )?;
                }
            }
        }
        self.log.write(
            Line::new("rest_check")
                .kv("not_modified", tally.not_modified)
                .kv("changed", tally.changed)
                .kv("other", tally.other)
                .kv("failed", tally.failed)
                .kv("skipped", tally.skipped),
        )
    }

    fn absorb(
        &mut self,
        now: DateTime<Utc>,
        path: String,
        reply: Conditional,
        tally: &mut Tally,
    ) -> Result<()> {
        if reply.status == 304 {
            tally.not_modified += 1;
            return Ok(());
        }
        self.budget.record_rest(now);
        self.log.write(
            Line::new("rest")
                .kv("path", &path)
                .kv("status", reply.status),
        )?;
        if reply.status != 200 {
            tally.other += 1;
            return Ok(());
        }
        tally.changed += 1;
        self.dirty = true;
        match reply.etag {
            Some(etag) => self.etags.insert(path, etag),
            None => self.etags.remove(&path),
        };
        Ok(())
    }

    fn query(&mut self, now: DateTime<Utc>, viewer: Option<&str>) -> Result<Snapshot> {
        let snapshot = github::fetch(
            &self.client,
            &self.config.repos,
            viewer,
            &self.config.logins,
        )?;
        self.budget.record_graphql(now, snapshot.cost);
        self.log.write(
            Line::new("graphql")
                .kv("cost", snapshot.cost)
                .kv("remaining", snapshot.remaining)
                .kv("limit", snapshot.limit)
                .kv("viewer", &snapshot.viewer)
                .kv("repos", snapshot.repos.len()),
        )?;
        for error in &snapshot.errors {
            self.log
                .write(Line::new("graphql_error").kv("message", error))?;
        }
        Ok(snapshot)
    }

    fn fetch(&mut self, now: DateTime<Utc>) -> Result<Snapshot> {
        let known = self.viewer.clone();
        let snapshot = self.query(now, known.as_deref())?;
        if known.is_some_and(|known| known.eq_ignore_ascii_case(&snapshot.viewer)) {
            return Ok(snapshot);
        }
        self.viewer = Some(snapshot.viewer.clone());
        self.query(now, Some(&snapshot.viewer))
    }

    fn refresh(&mut self, now: DateTime<Utc>, reason: &str) -> Result<()> {
        let snapshot = self.fetch(now)?;
        self.log.write(
            Line::new("refresh")
                .kv("reason", reason)
                .kv("repos", snapshot.repos.len()),
        )?;
        self.refreshed_at = Some(now);
        self.dirty = false;
        let state = self.state.insert(State {
            viewer: snapshot.viewer,
            fetched_at: now,
            checked_at: now,
            repos: snapshot.repos,
            usage: Usage::default(),
        });
        mergeq::process(self.home, &self.config, state, &self.log)
    }

    fn store(&mut self, now: DateTime<Utc>) -> Result<()> {
        let usage = self.budget.usage(now, self.config.hourly_budget);
        if usage.throttled != self.throttled {
            self.throttled = usage.throttled;
            self.log.write(
                Line::new("throttle")
                    .kv("throttled", usage.throttled)
                    .kv("graphql_points", usage.graphql_points_last_hour)
                    .kv("rest_requests", usage.rest_requests_last_hour)
                    .kv("hourly_budget", usage.hourly_budget),
            )?;
        }
        let Some(state) = self.state.as_mut() else {
            return Ok(());
        };
        state.checked_at = now;
        state.usage = usage;
        match queue::load(self.home) {
            Ok(entries) => mergeq::mark_queued(&mut state.repos, &entries),
            Err(err) => self
                .log
                .write(Line::new("queue_error").kv("error", format!("{err:#}")))?,
        }
        state.store(&self.home.state_path())
    }
}
