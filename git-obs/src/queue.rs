use std::fs;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::home::Home;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub slug: String,
    pub number: u64,
    pub head_sha: String,
    #[serde(default)]
    pub base_ref: String,
    pub queued_at: DateTime<Utc>,
}

pub fn load(home: &Home) -> Result<Vec<QueueEntry>> {
    let path = home.queue_path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

pub fn save(home: &Home, entries: &[QueueEntry]) -> Result<()> {
    let path = home.queue_path();
    let staging = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(entries).context("serializing the merge queue")?;
    fs::write(&staging, text).with_context(|| format!("writing {}", staging.display()))?;
    fs::rename(&staging, &path).with_context(|| format!("replacing {}", path.display()))
}

pub fn add(home: &Home, entry: QueueEntry) -> Result<()> {
    let mut entries = load(home)?;
    entries.retain(|existing| !(existing.slug == entry.slug && existing.number == entry.number));
    entries.push(entry);
    save(home, &entries)
}
