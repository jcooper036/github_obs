use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::rexctl::{self, Event};

pub const VIEW_CHANGED: &str = "session_view_changed";
const WATCHED: [&str; 3] = [
    VIEW_CHANGED,
    "terminal.process_changed",
    "terminal.pwd_changed",
];
const RETRY: Duration = Duration::from_secs(5);

pub enum Signal {
    Started,
    Ended(String),
    Event(Event),
}

type Slot = Arc<Mutex<Option<Child>>>;

pub struct Feed {
    pub signals: Receiver<Signal>,
    child: Slot,
}

impl Feed {
    pub fn start(session: String) -> Self {
        let (sender, signals) = mpsc::channel();
        let child = Slot::default();
        let slot = Arc::clone(&child);
        thread::spawn(move || pump(&session, &sender, &slot));
        Self { signals, child }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        stop(&self.child);
    }
}

fn stop(slot: &Slot) -> Option<String> {
    let mut child = slot.lock().ok()?.take()?;
    let _ = child.kill();
    let status = child.wait().ok()?;
    Some(format!("rex events ended: {status}"))
}

fn pump(session: &str, sender: &Sender<Signal>, slot: &Slot) {
    loop {
        let outcome = follow(session, sender, slot);
        let stopped = stop(slot);
        let reason = match outcome {
            Ok(()) => stopped.unwrap_or_else(|| "rex events ended".to_string()),
            Err(err) => format!("{err:#}"),
        };
        if sender.send(Signal::Ended(reason)).is_err() {
            return;
        }
        thread::sleep(RETRY);
    }
}

fn follow(session: &str, sender: &Sender<Signal>, slot: &Slot) -> Result<()> {
    let mut child = rexctl::events(Some(session))?;
    let output = child.stdout.take();
    if let Ok(mut held) = slot.lock() {
        *held = Some(child);
    }
    let output = output.context("rex events has no output pipe")?;
    if sender.send(Signal::Started).is_ok() {
        forward(output, sender)?;
    }
    Ok(())
}

fn forward(output: ChildStdout, sender: &Sender<Signal>) -> Result<()> {
    for line in BufReader::new(output).lines() {
        let line = line.context("reading rex events")?;
        let Some(event) = rexctl::parse_event(&line) else {
            continue;
        };
        let watched = WATCHED.contains(&event.kind.as_str());
        if watched && sender.send(Signal::Event(event)).is_err() {
            break;
        }
    }
    Ok(())
}
