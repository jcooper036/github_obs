use std::fs;
use std::io::ErrorKind;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};

use crate::home::Home;

pub const TTL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Tab,
    Pane,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tab => "tab",
            Self::Pane => "pane",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "tab" => Some(Self::Tab),
            "pane" => Some(Self::Pane),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub level: Level,
    pub since_ms: i64,
}

impl Entry {
    fn render(self) -> String {
        format!("{} {}", self.level.as_str(), self.since_ms)
    }

    fn parse(text: &str) -> Option<Self> {
        let (level, since) = text.trim().split_once(' ')?;
        Some(Self {
            level: Level::parse(level)?,
            since_ms: since.parse().ok()?,
        })
    }
}

#[derive(Debug, Default)]
pub struct Mark {
    level: Option<Level>,
    context: Option<String>,
    since_ms: i64,
}

impl Mark {
    pub fn observe(&mut self, level: Option<Level>, context: Option<&str>, now_ms: i64) -> bool {
        let entered = context.filter(|slug| self.context.as_deref() != Some(*slug));
        if level == self.level && entered.is_none() {
            return false;
        }
        if level > self.level || entered.is_some() {
            self.since_ms = now_ms;
        }
        if let Some(slug) = entered {
            self.context = Some(slug.to_string());
        }
        self.level = level;
        true
    }

    pub fn entry(&self) -> Option<Entry> {
        self.level.map(|level| Entry {
            level,
            since_ms: self.since_ms,
        })
    }
}

fn file_name(block_id: &str) -> String {
    block_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

pub fn publish(home: &Home, block_id: &str, entry: Entry) -> Result<()> {
    let path = home.presence_dir().join(file_name(block_id));
    fs::write(&path, entry.render()).with_context(|| format!("writing {}", path.display()))
}

pub fn withdraw(home: &Home, block_id: &str) -> Result<()> {
    let path = home.presence_dir().join(file_name(block_id));
    match fs::remove_file(&path) {
        Err(err) if err.kind() != ErrorKind::NotFound => {
            Err(err).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

pub fn live(home: &Home, now: SystemTime) -> Vec<Entry> {
    let Ok(dir) = fs::read_dir(home.presence_dir()) else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|file| {
            let fresh = file.metadata().and_then(|meta| meta.modified()).ok();
            fresh.is_some_and(|at| now.duration_since(at).is_ok_and(|age| age < TTL))
        })
        .filter_map(|file| Entry::parse(&fs::read_to_string(file.path()).ok()?))
        .collect()
}

pub fn summarize(entries: &[Entry]) -> Option<Entry> {
    let level = entries.iter().map(|entry| entry.level).max()?;
    let since_ms = entries.iter().map(|entry| entry.since_ms).max()?;
    Some(Entry { level, since_ms })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_moves_only_when_attention_rises() {
        let mut mark = Mark::default();
        assert!(mark.observe(Some(Level::Tab), None, 100));
        assert!(mark.observe(Some(Level::Pane), None, 200));
        assert!(mark.observe(Some(Level::Tab), None, 300));
        assert_eq!(mark.entry().map(|entry| entry.since_ms), Some(200));
        assert!(!mark.observe(Some(Level::Tab), None, 400));
        assert!(mark.observe(None, None, 500));
        assert_eq!(mark.entry(), None);
        assert!(mark.observe(Some(Level::Tab), None, 600));
        assert_eq!(mark.entry().map(|entry| entry.since_ms), Some(600));
    }

    #[test]
    fn since_moves_when_the_pane_enters_another_repository() {
        let since = |mark: &Mark| mark.entry().map(|entry| entry.since_ms);
        let mut mark = Mark::default();
        assert!(mark.observe(Some(Level::Tab), Some("acme/widgets"), 100));
        assert!(!mark.observe(Some(Level::Tab), Some("acme/widgets"), 200));
        assert_eq!(since(&mark), Some(100));
        assert!(mark.observe(Some(Level::Tab), Some("acme/gadgets"), 300));
        assert_eq!(since(&mark), Some(300));
    }

    #[test]
    fn leaving_every_repository_and_coming_back_is_not_a_new_arrival() {
        let since = |mark: &Mark| mark.entry().map(|entry| entry.since_ms);
        let mut mark = Mark::default();
        assert!(mark.observe(Some(Level::Tab), Some("acme/widgets"), 100));
        assert!(!mark.observe(Some(Level::Tab), None, 200));
        assert!(!mark.observe(Some(Level::Tab), Some("acme/widgets"), 300));
        assert_eq!(since(&mark), Some(100));
    }

    #[test]
    fn summary_takes_the_highest_level_and_newest_arrival() {
        let entries = [
            Entry {
                level: Level::Pane,
                since_ms: 10,
            },
            Entry {
                level: Level::Tab,
                since_ms: 20,
            },
        ];
        assert_eq!(
            summarize(&entries),
            Some(Entry {
                level: Level::Pane,
                since_ms: 20
            })
        );
        assert_eq!(summarize(&[]), None);
    }

    #[test]
    fn entries_round_trip_and_reject_garbage() {
        let entry = Entry {
            level: Level::Pane,
            since_ms: 1_700_000_000_123,
        };
        assert_eq!(Entry::parse(&entry.render()), Some(entry));
        assert_eq!(Entry::parse("pane"), None);
        assert_eq!(Entry::parse("window 5"), None);
    }
}
