use std::env;

use anyhow::Result;

use crate::proc;

pub fn program() -> String {
    env::var("GIT_OBS_GH").unwrap_or_else(|_| "gh".to_string())
}

pub fn run(args: &[&str]) -> Result<String> {
    proc::capture(&program(), args, None)
}

pub fn token() -> Result<String> {
    match env::var("GIT_OBS_TOKEN") {
        Ok(token) if !token.is_empty() => Ok(token),
        _ => run(&["auth", "token"]),
    }
}
