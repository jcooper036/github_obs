use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{BufRead, BufReader, Write};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::cli::TabArgs;
use crate::home::Home;
use crate::layout;
use crate::rexctl::{self, Event, Window};

const SETTLE: Duration = Duration::from_millis(250);
const RECONNECT: Duration = Duration::from_secs(5);
const PIN_WINDOW: Duration = Duration::from_secs(10);
const PIN_LIMIT: usize = 5;

struct Daemon {
    log: File,
    app_made: HashSet<String>,
    pins: HashMap<String, Vec<Instant>>,
}

impl Daemon {
    fn note(&mut self, message: &str) {
        let _ = writeln!(self.log, "{} {message}", Utc::now().to_rfc3339());
    }

    fn handle(&mut self, event: &Event) -> Result<()> {
        match (event.kind.as_str(), event.session_id.as_deref()) {
            ("session_created", _) => self.on_session(event),
            ("block_owner_changed", Some(_)) => self.on_owner(event),
            ("block_closed", Some(_)) => self.on_closed(event),
            ("window_created", Some(session)) => self.on_window(session, event),
            ("session_view_changed", Some(session)) => self.pin(session),
            _ => Ok(()),
        }
    }

    fn on_owner(&mut self, event: &Event) -> Result<()> {
        let (Some(block), Some(owner)) = (&event.block_id, event.payload["owner"].as_str()) else {
            return Ok(());
        };
        if event.payload["reason"] != "create" {
            return Ok(());
        }
        if rexctl::app_clients()?.iter().any(|client| client == owner) {
            self.app_made.insert(block.clone());
        }
        Ok(())
    }

    fn on_closed(&mut self, event: &Event) -> Result<()> {
        if let Some(block) = &event.block_id {
            self.app_made.remove(block);
        }
        Ok(())
    }

    fn on_window(&mut self, session: &str, event: &Event) -> Result<()> {
        let Some(window_id) = event.payload["window_id"].as_str() else {
            return Ok(());
        };
        thread::sleep(SETTLE);
        let view = rexctl::view(session)?;
        let Some(window) = view.window(window_id) else {
            return Ok(());
        };
        let made_by_app = window.tiled().is_some_and(|layer| {
            layer
                .blocks
                .iter()
                .any(|block| self.app_made.contains(&block.block_id))
        });
        if made_by_app {
            self.give_bar(session, window)?;
        }
        Ok(())
    }

    fn on_session(&mut self, event: &Event) -> Result<()> {
        let Some(session) = event.payload["session"]["session_id"].as_str() else {
            return Ok(());
        };
        thread::sleep(SETTLE);
        let apps = rexctl::app_clients()?;
        let view = rexctl::view(session)?;
        for window in &view.windows {
            let owned_by_app = window.tiled().is_some_and(|layer| {
                layer.blocks.iter().any(|block| {
                    block
                        .owner
                        .as_ref()
                        .is_some_and(|owner| apps.contains(owner))
                })
            });
            if owned_by_app {
                self.give_bar(session, window)?;
            }
        }
        Ok(())
    }

    fn give_bar(&mut self, session: &str, window: &Window) -> Result<()> {
        if let Some(block) = layout::add_bar(session, window)? {
            self.note(&format!(
                "bar_added session={session} window={} block={block}",
                window.window_id
            ));
        }
        Ok(())
    }

    fn may_pin(&mut self, window_id: &str) -> bool {
        let recent = self.pins.entry(window_id.to_string()).or_default();
        recent.retain(|at| at.elapsed() < PIN_WINDOW);
        recent.len() < PIN_LIMIT
    }

    fn pin(&mut self, session: &str) -> Result<()> {
        let view = rexctl::view(session)?;
        for window in &view.windows {
            if window.bar().is_none() || !self.may_pin(&window.window_id) {
                continue;
            }
            if layout::pin_bar(session, window)? {
                self.pins
                    .entry(window.window_id.clone())
                    .or_default()
                    .push(Instant::now());
                self.note(&format!(
                    "bar_pinned session={session} window={}",
                    window.window_id
                ));
            }
        }
        Ok(())
    }

    fn follow(&mut self) -> Result<()> {
        let mut child = rexctl::events(None)?;
        let stdout = child.stdout.take().context("reading rex events")?;
        self.note("listening");
        for line in BufReader::new(stdout).lines() {
            let line = line.context("reading rex events")?;
            let Some(event) = rexctl::parse_event(&line) else {
                continue;
            };
            if let Err(err) = self.handle(&event) {
                self.note(&format!("event={} error={err:#}", event.kind));
            }
        }
        let status = child.wait().context("waiting for rex events")?;
        bail!("rex events ended with {status}")
    }
}

pub fn run(home: &Home) -> Result<()> {
    let lock = File::create(home.lock_path("rexd")).context("opening the rexd lock")?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(()),
        Err(TryLockError::Error(err)) => return Err(err).context("locking the rexd lock"),
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.log_path("rexd"))
        .context("opening the rexd log")?;
    let mut daemon = Daemon {
        log,
        app_made: HashSet::new(),
        pins: HashMap::new(),
    };
    loop {
        if let Err(err) = daemon.follow() {
            daemon.note(&format!("disconnected error={err:#}"));
        }
        thread::sleep(RECONNECT);
    }
}

fn tab(args: &TabArgs) -> Result<(String, String)> {
    let Some(session) = &args.session else {
        let me = rexctl::whoami()?;
        let session = me.session_id.context("not running inside a Rex pane")?;
        let window_id = me.window_id.context("this pane is not in a Rex tab")?;
        return Ok((session, window_id));
    };
    let window_id = match &args.window {
        Some(window_id) => window_id.clone(),
        None => rexctl::view(session)?
            .active_window_id
            .context("the session has no active tab")?,
    };
    Ok((session.clone(), window_id))
}

fn ensure_bar(session: &str, window_id: &str) -> Result<(String, bool)> {
    let view = rexctl::view(session)?;
    let window = view
        .window(window_id)
        .context("the tab is not in the session view")?;
    if let Some(bar) = window.bar() {
        return Ok((bar.block_id.clone(), false));
    }
    let block =
        layout::add_bar(session, window)?.context("the tab has no pane to put a bar under")?;
    thread::sleep(SETTLE);
    let view = rexctl::view(session)?;
    let window = view.window(window_id).context("the tab closed")?;
    layout::pin_bar(session, window)?;
    Ok((block, true))
}

pub fn attach(args: &TabArgs) -> Result<()> {
    let (session, window_id) = tab(args)?;
    let (_, created) = ensure_bar(&session, &window_id)?;
    if !created {
        bail!("this tab already has a bar");
    }
    Ok(())
}

pub fn focus(args: &TabArgs) -> Result<()> {
    let (session, window_id) = tab(args)?;
    let (block, _) = ensure_bar(&session, &window_id)?;
    rexctl::focus_block(&session, &block)
}
