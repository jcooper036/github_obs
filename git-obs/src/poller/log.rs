use std::fmt::Display;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};

const MAX_BYTES: u64 = 1024 * 1024;

pub struct Line(String);

impl Line {
    pub fn new(event: &str) -> Self {
        Self(format!("event={event}"))
    }

    pub fn kv(mut self, key: &str, value: impl Display) -> Self {
        let value = value.to_string();
        let plain = !value.is_empty()
            && !value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '"');
        if plain {
            self.0.push_str(&format!(" {key}={value}"));
        } else {
            self.0.push_str(&format!(" {key}={value:?}"));
        }
        self
    }

    pub fn text(&self) -> &str {
        &self.0
    }
}

pub struct Logger {
    path: PathBuf,
    max_bytes: u64,
}

impl Logger {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            max_bytes: MAX_BYTES,
        }
    }

    pub fn write(&self, line: Line) -> Result<()> {
        self.trim()?;
        let stamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        writeln!(file, "{stamp} {}", line.text())
            .with_context(|| format!("appending to {}", self.path.display()))
    }

    fn trim(&self) -> Result<()> {
        let size = fs::metadata(&self.path).map_or(0, |meta| meta.len());
        if size <= self.max_bytes {
            return Ok(());
        }
        let bytes =
            fs::read(&self.path).with_context(|| format!("reading {}", self.path.display()))?;
        fs::write(&self.path, newest_half(&bytes))
            .with_context(|| format!("truncating {}", self.path.display()))
    }
}

pub fn newest_half(bytes: &[u8]) -> &[u8] {
    let middle = bytes.len() / 2;
    match bytes[middle..].iter().position(|byte| *byte == b'\n') {
        Some(offset) => &bytes[middle + offset + 1..],
        None => &[],
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;

    use super::*;

    #[test]
    fn values_with_spaces_are_quoted_on_one_line() {
        let line = Line::new("merge")
            .kv("number", 7)
            .kv("error", "not mergeable\nretry later")
            .kv("empty", "");
        assert_eq!(
            line.text(),
            r#"event=merge number=7 error="not mergeable\nretry later" empty="""#
        );
    }

    #[test]
    fn newest_half_starts_on_a_line_boundary() {
        assert_eq!(
            newest_half(b"aaaa\nbbbb\ncc\ndddd\neeee\n"),
            b"dddd\neeee\n"
        );
        assert_eq!(newest_half(b"one long line without an end"), b"");
    }

    #[test]
    fn lines_start_with_a_timestamp_and_the_file_stays_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let logger = Logger {
            path: dir.path().join("poller.log"),
            max_bytes: 400,
        };
        for index in 0..100 {
            logger.write(Line::new("tick").kv("index", index)).unwrap();
        }
        let text = fs::read_to_string(&logger.path).unwrap();
        assert!(text.len() < 500);
        let last = text.lines().last().unwrap();
        let (stamp, rest) = last.split_once(' ').unwrap();
        assert!(DateTime::parse_from_rfc3339(stamp).is_ok());
        assert_eq!(rest, "event=tick index=99");
        assert!(text.lines().all(|line| line.contains(" event=tick index=")));
    }
}
