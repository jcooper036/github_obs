use std::io::{self, IsTerminal, Read, Write};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;

pub const RED: &str = "31";
pub const GREEN: &str = "32";
pub const YELLOW: &str = "33";
pub const BLUE: &str = "34";
pub const CYAN: &str = "36";
pub const GREY: &str = "90";
pub const BOLD: &str = "1";

pub fn paint(colour: &str, text: &str) -> String {
    format!("\x1b[{colour}m{text}\x1b[0m")
}

pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Esc,
    Other,
}

impl From<KeyEvent> for Key {
    fn from(key: KeyEvent) -> Self {
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Key::Esc,
            KeyCode::Char(c) => Key::Char(c.to_ascii_lowercase()),
            KeyCode::Enter => Key::Enter,
            KeyCode::Esc => Key::Esc,
            _ => Key::Other,
        }
    }
}

struct Raw;

impl Raw {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode().context("switching the terminal to raw mode")?;
        Ok(Self)
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

pub fn interactive() -> bool {
    io::stdin().is_terminal()
}

fn piped_key() -> Result<Key> {
    let mut byte = [0u8; 1];
    loop {
        let read = io::stdin()
            .read(&mut byte)
            .context("reading a key from stdin")?;
        if read == 0 {
            return Ok(Key::Esc);
        }
        let c = char::from(byte[0]);
        if !c.is_whitespace() {
            return Ok(Key::Char(c.to_ascii_lowercase()));
        }
    }
}

pub fn read_key(timeout: Option<Duration>) -> Result<Option<Key>> {
    if !interactive() {
        return piped_key().map(Some);
    }
    let _raw = Raw::enter()?;
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    loop {
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if !event::poll(left).context("waiting for a key")? {
                return Ok(None);
            }
        }
        if let Event::Key(key) = event::read().context("reading a key")?
            && key.kind == KeyEventKind::Press
        {
            return Ok(Some(Key::from(key)));
        }
    }
}

fn prompt(text: &str) -> Result<()> {
    print!("{text}");
    io::stdout().flush().context("writing to the terminal")
}

pub fn confirm(question: &str) -> Result<bool> {
    prompt(&format!("{question} [y/n] "))?;
    loop {
        let answer = match read_key(None)? {
            Some(Key::Char('y')) => true,
            Some(Key::Char('n') | Key::Esc | Key::Enter) => false,
            _ => continue,
        };
        println!("{}", if answer { "y" } else { "n" });
        return Ok(answer);
    }
}

pub fn read_line(question: &str) -> Result<String> {
    prompt(question)?;
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .context("reading a line from stdin")?;
    Ok(line.trim().to_string())
}

pub fn wait_for_key() -> Result<()> {
    println!();
    prompt(&paint(GREY, "press any key to close"))?;
    read_key(None)?;
    println!();
    Ok(())
}

pub fn clear() -> Result<()> {
    prompt("\x1b[2J\x1b[H")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_spaces_and_quotes() {
        assert_eq!(shell_quote("/tmp/a b.md"), "'/tmp/a b.md'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
