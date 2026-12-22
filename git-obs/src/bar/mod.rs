mod context;
mod feed;
#[cfg(test)]
mod fixtures;
mod input;
pub(crate) mod model;
mod render;

use std::env;
use std::mem;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use chrono::Utc;
use crossterm::event::{self, Event};
use ratatui::DefaultTerminal;

use crate::action::{Action, ActionCtx};
use crate::config::Config;
use crate::home::Home;
use crate::presence::{self, Level, Mark};
use crate::state::State;
use crate::{actions, poller, rexctl};

use context::Tracker;
use feed::{Feed, Signal, VIEW_CHANGED};
use input::Key;
use model::Model;

const TICK: Duration = Duration::from_millis(150);
const PULSE_MILLIS: i64 = 600;
const HEARTBEAT: Duration = Duration::from_secs(30);
const POLLER_CHECK: Duration = Duration::from_secs(60);
const DIRECTORY_CHECK: Duration = Duration::from_secs(2);
const PRESENCE: Duration = Duration::from_secs(2);
const MIN_SPIN: Duration = Duration::from_millis(800);
const POLLING_STALE: Duration = Duration::from_secs(120);
const SPIN_MILLIS: i64 = 100;
const OUTSIDE_REX: &str = "`git-obs bar` draws in a Rex pane; start it there";

struct Identity {
    session: String,
    bar_block: String,
    window_id: Option<String>,
}

fn probe() -> Result<Identity> {
    let bar_block =
        env::var("REX_BLOCK").with_context(|| format!("REX_BLOCK is not set. {OUTSIDE_REX}"))?;
    let who = rexctl::whoami().with_context(|| format!("Rex did not answer. {OUTSIDE_REX}"))?;
    let session = who
        .session_id
        .with_context(|| format!("Rex reports no session for {bar_block}. {OUTSIDE_REX}"))?;
    Ok(Identity {
        session,
        bar_block,
        window_id: who.window_id,
    })
}

struct Every {
    period: Duration,
    last: Option<Instant>,
}

impl Every {
    fn new(period: Duration) -> Self {
        Self { period, last: None }
    }

    fn due(&mut self) -> bool {
        let now = Instant::now();
        let due = self
            .last
            .is_none_or(|last| now.duration_since(last) >= self.period);
        if due {
            self.last = Some(now);
        }
        due
    }

    fn expire(&mut self) {
        self.last = None;
    }
}

struct Watched {
    path: PathBuf,
    stamp: Option<SystemTime>,
}

impl Watched {
    fn new(path: PathBuf) -> Self {
        Self { path, stamp: None }
    }

    fn changed(&mut self, home: &Home) -> bool {
        let stamp = home.modified(&self.path);
        mem::replace(&mut self.stamp, stamp) != stamp
    }
}

fn pulse_bright() -> bool {
    Utc::now().timestamp_millis().div_euclid(PULSE_MILLIS) % 2 == 0
}

struct App<'a> {
    home: &'a Home,
    session: String,
    bar_block: String,
    config: Config,
    model: Model,
    tracker: Tracker,
    feed: Feed,
    state_file: Watched,
    config_file: Watched,
    heartbeat: Every,
    poller: Every,
    directory: Every,
    presence: Every,
    mark: Mark,
    spin_until: Option<Instant>,
    view_stale: bool,
    dirty: bool,
    pending: Option<Action>,
}

impl<'a> App<'a> {
    fn new(home: &'a Home, identity: Identity) -> Self {
        let Identity {
            session,
            bar_block,
            window_id,
        } = identity;
        Self {
            home,
            config: Config::default(),
            model: Model::default(),
            tracker: Tracker::new(session.clone(), bar_block.clone(), window_id),
            feed: Feed::start(session.clone()),
            state_file: Watched::new(home.state_path()),
            config_file: Watched::new(home.config_path()),
            heartbeat: Every::new(HEARTBEAT),
            poller: Every::new(POLLER_CHECK),
            directory: Every::new(DIRECTORY_CHECK),
            presence: Every::new(PRESENCE),
            mark: Mark::default(),
            spin_until: None,
            view_stale: true,
            dirty: true,
            pending: None,
            session,
            bar_block,
        }
    }

    fn fault(&mut self, source: &'static str, outcome: Result<()>) {
        let text = outcome.err().map(|err| format!("{err:#}"));
        self.dirty |= self.model.set_fault(source, text);
    }

    fn reload(&mut self) {
        if self.state_file.changed(self.home) {
            let loaded = State::load(&self.state_file.path);
            let outcome = loaded.map(|state| self.model.set_state(state));
            self.fault("state", outcome);
            self.dirty = true;
        }
        if self.config_file.changed(self.home) {
            let outcome = Config::load(self.home).map(|config| self.config = config);
            self.fault("config", outcome);
            self.directory.expire();
        }
    }

    fn drain(&mut self) {
        while let Ok(signal) = self.feed.signals.try_recv() {
            match signal {
                Signal::Started => {
                    self.view_stale = true;
                    self.fault("events", Ok(()));
                }
                Signal::Ended(reason) => {
                    self.dirty |= self.model.set_fault("events", Some(reason));
                }
                Signal::Event(event) if event.kind == VIEW_CHANGED => self.view_stale = true,
                Signal::Event(event) => {
                    let target = self.tracker.focus().target.as_deref();
                    if event.block_id.is_some() && event.block_id.as_deref() == target {
                        self.directory.expire();
                    }
                }
            }
        }
    }

    fn refresh_view(&mut self) {
        let outcome = self.tracker.refresh();
        self.fault("view", outcome);
        let focused = self.tracker.focus().bar_focused;
        if self.model.set_focused(focused) {
            self.dirty = true;
            if focused {
                self.model.clear_notice();
            }
        }
        self.directory.expire();
    }

    fn publish_presence(&mut self) {
        let focus = self.tracker.focus();
        let level = match (focus.hidden, focus.bar_focused) {
            (true, _) => None,
            (false, true) => Some(Level::Pane),
            (false, false) => Some(Level::Tab),
        };
        let context = self.tracker.context();
        let changed = self
            .mark
            .observe(level, context, Utc::now().timestamp_millis());
        if !changed && !self.presence.due() {
            return;
        }
        let outcome = match self.mark.entry() {
            Some(entry) => presence::publish(self.home, &self.bar_block, entry),
            None => presence::withdraw(self.home, &self.bar_block),
        };
        self.fault("presence", outcome);
    }

    fn resolve(&mut self) {
        let outcome = self.tracker.resolve(&self.config);
        self.fault("context", outcome);
        if self.model.context() != self.tracker.context() {
            let context = self.tracker.context().map(String::from);
            self.dirty |= self.model.set_context(context);
        }
    }

    fn tick(&mut self) {
        if self.heartbeat.due() {
            let outcome = self.home.touch(&self.home.heartbeat_path());
            self.fault("heartbeat", outcome);
        }
        if self.poller.due() {
            let outcome = poller::ensure_running(self.home);
            self.fault("poller", outcome);
        }
        self.reload();
        self.drain();
        if mem::take(&mut self.view_stale) {
            self.refresh_view();
        }
        self.publish_presence();
        if !self.tracker.focus().hidden && self.directory.due() {
            self.resolve();
        }
        self.dirty |= self.model.observe_clock(Utc::now());
        self.dirty |= self.observe_spinner();
    }

    fn observe_spinner(&mut self) -> bool {
        let marked = self.home.modified(&self.home.polling_path());
        let running = marked.is_some_and(|at| {
            SystemTime::now()
                .duration_since(at)
                .is_ok_and(|age| age < POLLING_STALE)
        });
        let now = Instant::now();
        let showing = self.spin_until.is_some_and(|until| now < until);
        if running && !showing {
            self.spin_until = Some(now + MIN_SPIN);
        }
        let spinning = running || showing;
        let frame = Utc::now().timestamp_millis().div_euclid(SPIN_MILLIS);
        let frame = usize::try_from(frame).unwrap_or_default();
        self.model.set_spinner(spinning.then_some(frame))
    }

    fn perform(&self, action: &Action) -> Result<()> {
        let state = self.model.state().context("no state is loaded")?;
        let focus = self.tracker.focus();
        let window_id = focus.window_id.as_deref();
        let ctx = ActionCtx {
            home: self.home,
            config: &self.config,
            state,
            session: &self.session,
            window_id: window_id.context("Rex reports no tab for the bar")?,
            bar_block: &self.bar_block,
        };
        actions::run(&ctx, action)
    }

    fn dispatch(&mut self, action: &Action) {
        let outcome = self.perform(action);
        let touched = self.home.touch(&self.home.refresh_path());
        self.model.set_busy(None);
        match outcome.and(touched) {
            Ok(()) => {
                self.model.clear_selection();
            }
            Err(err) => self.model.set_notice(format!("{err:#}")),
        }
        self.dirty = true;
    }

    fn queue(&mut self, action: Action) {
        let wait = match &action {
            Action::PrOpen { number, .. }
            | Action::PrReady { number, .. }
            | Action::PrReview { number, .. }
            | Action::PrAgentReview { number, .. }
            | Action::PrChat { number, .. } => {
                Some(format!("preparing the worktree for #{number}…"))
            }
            Action::PrsOpen { numbers, .. }
            | Action::PrsAgentReview { numbers, .. }
            | Action::PrsStack { numbers, .. }
            | Action::PrsChat { numbers, .. } => {
                Some(format!("preparing {} worktrees…", numbers.len()))
            }
            _ => None,
        };
        self.model.set_busy(wait);
        self.pending = Some(action);
        self.dirty = true;
    }

    fn leave(&mut self) {
        let Some(target) = self.tracker.focus().target.as_deref() else {
            return;
        };
        if let Err(err) = rexctl::focus_block(&self.session, target) {
            self.model.set_notice(format!("{err:#}"));
            self.dirty = true;
        }
    }

    fn key(&mut self, key: Key) {
        self.dirty |= self.model.clear_notice();
        match key {
            Key::Left => self.dirty |= self.model.step(-1),
            Key::Right => self.dirty |= self.model.step(1),
            Key::Up => self.dirty |= self.model.climb(-1),
            Key::Down => self.dirty |= self.model.climb(1),
            Key::ExtendLeft => self.dirty |= self.model.extend(-1),
            Key::ExtendRight => self.dirty |= self.model.extend(1),
            Key::Select => self.dirty |= self.model.toggle_selecting(),
            Key::SelectAlike => self.dirty |= self.model.select_alike(),
            Key::Toggle => self.dirty |= self.model.toggle_mark(),
            Key::Escape if self.model.clear_selection() => self.dirty = true,
            Key::Escape => self.leave(),
            _ => {
                if let Some(action) = self.model.action(key) {
                    self.queue(action);
                }
            }
        }
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let mut shown_bright = true;
        loop {
            self.tick();
            let bright = pulse_bright();
            if self.dirty || (bright != shown_bright && self.model.pulsing()) {
                let model = &self.model;
                terminal
                    .draw(|frame| render::draw(model, bright, frame.area(), frame.buffer_mut()))
                    .context("drawing the bar")?;
                shown_bright = bright;
                self.dirty = false;
            }
            if let Some(action) = self.pending.take() {
                self.dispatch(&action);
                continue;
            }
            if !event::poll(TICK).context("waiting for input")? {
                continue;
            }
            match event::read().context("reading input")? {
                Event::Key(key) => match input::read(&key) {
                    Some(Key::Quit) => return Ok(()),
                    Some(key) => self.key(key),
                    None => {}
                },
                Event::Resize(..) => self.dirty = true,
                _ => {}
            }
        }
    }
}

pub fn run(home: &Home) -> Result<()> {
    let identity = probe()?;
    let bar_block = identity.bar_block.clone();
    let mut app = App::new(home, identity);
    let mut terminal = ratatui::try_init()
        .inspect_err(|_| ratatui::restore())
        .context("opening the terminal")?;
    let outcome = app.run(&mut terminal);
    drop(terminal);
    ratatui::restore();
    outcome.and(presence::withdraw(home, &bar_block))
}
