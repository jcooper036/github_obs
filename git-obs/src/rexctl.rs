use std::env;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

pub const BAR_LABEL: &str = "git-obs";
pub const TERMINAL_FLAVOR: &str = "com.superlogical.terminal.shell";
const TERMINAL_CREATOR: &str = "com.superlogical.terminal";

fn program() -> PathBuf {
    if let Ok(explicit) = env::var("GIT_OBS_REX") {
        return PathBuf::from(explicit);
    }
    let bundled = env::var("REX_BIN_DIR").map(|dir| Path::new(&dir).join("rex"));
    match bundled {
        Ok(path) if path.exists() => path,
        _ => PathBuf::from("rex"),
    }
}

fn json_output(mut command: Command, what: &str) -> Result<Value> {
    let output = command
        .output()
        .with_context(|| format!("running rex for {what}"))?;
    if !output.status.success() {
        bail!(
            "rex {what} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    serde_json::from_slice(&output.stdout).with_context(|| format!("parsing rex {what} output"))
}

pub fn api(session: Option<&str>, method: &str, args: Value) -> Result<Value> {
    let mut command = Command::new(program());
    command.args(["api", "call"]);
    if let Some(session) = session {
        command.args(["-s", session]);
    }
    command.arg(method).arg(args.to_string());
    json_output(command, method)
}

pub fn block_call(session: &str, block: &str, method: &str) -> Result<Value> {
    let mut command = Command::new(program());
    command.args(["block", "call", "-s", session, "-b", block, method]);
    json_output(command, method)
}

#[derive(Debug, Clone, Deserialize)]
pub struct Whoami {
    pub session_id: Option<String>,
    pub window_id: Option<String>,
    pub block_id: Option<String>,
}

pub fn whoami() -> Result<Whoami> {
    let mut command = Command::new(program());
    command.args(["whoami", "--json"]);
    let value = json_output(command, "whoami")?;
    serde_json::from_value(value).context("reading rex whoami")
}

pub fn probe() -> Result<()> {
    whoami().map(|_| ())
}

#[derive(Debug, Clone, Deserialize)]
pub struct Split {
    pub split_id: String,
    pub direction: String,
    pub ratio: f64,
    pub before: Node,
    pub after: Node,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Node {
    #[serde(default)]
    pub block_id: Option<String>,
    #[serde(default)]
    pub split: Option<Box<Split>>,
}

impl Node {
    pub fn id(&self) -> Option<&str> {
        match &self.split {
            Some(split) => Some(&split.split_id),
            None => self.block_id.as_deref(),
        }
    }

    pub fn first_block(&self) -> Option<&str> {
        match &self.split {
            Some(split) => split.before.first_block(),
            None => self.block_id.as_deref(),
        }
    }

    pub fn block_count(&self) -> usize {
        match &self.split {
            Some(split) => split.before.block_count() + split.after.block_count(),
            None => usize::from(self.block_id.is_some()),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct BlockRef {
    pub block_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Layer {
    pub layer_id: String,
    pub kind: String,
    #[serde(default)]
    pub layout: Option<Node>,
    #[serde(default)]
    pub blocks: Vec<BlockRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Window {
    pub window_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub focused_block_id: Option<String>,
    #[serde(default)]
    pub layers: Vec<Layer>,
}

impl Window {
    pub fn tiled(&self) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.kind == "tiled")
    }

    pub fn bar(&self) -> Option<&BlockRef> {
        self.tiled()?
            .blocks
            .iter()
            .find(|block| block.label == BAR_LABEL)
    }

    pub fn contains(&self, block_id: &str) -> bool {
        self.layers
            .iter()
            .flat_map(|layer| &layer.blocks)
            .any(|block| block.block_id == block_id)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct View {
    pub revision: u64,
    #[serde(default)]
    pub active_window_id: Option<String>,
    #[serde(default)]
    pub windows: Vec<Window>,
}

impl View {
    pub fn window_of(&self, block_id: &str) -> Option<&Window> {
        self.windows.iter().find(|window| window.contains(block_id))
    }

    pub fn window(&self, window_id: &str) -> Option<&Window> {
        self.windows
            .iter()
            .find(|window| window.window_id == window_id)
    }

    pub fn active_window(&self) -> Option<&Window> {
        self.window(self.active_window_id.as_deref()?)
    }
}

pub fn view(session: &str) -> Result<View> {
    let value = api(Some(session), "session.view", json!({}))?;
    serde_json::from_value(value).context("reading the session view")
}

pub fn focus_block(session: &str, block_id: &str) -> Result<()> {
    api(
        Some(session),
        "session.focus_block",
        json!({ "block_id": block_id }),
    )
    .map(|_| ())
}

pub fn focus_window(session: &str, window_id: &str) -> Result<()> {
    api(
        Some(session),
        "session.focus_window",
        json!({ "window_id": window_id }),
    )
    .map(|_| ())
}

pub fn block_exists(session: &str, block_id: &str) -> Result<bool> {
    Ok(view(session)?.window_of(block_id).is_some())
}

pub fn foreground_cwd(session: &str, block_id: &str) -> Result<Option<PathBuf>> {
    let process = block_call(session, block_id, "process")?;
    Ok(process["foreground"]["cwd"].as_str().map(PathBuf::from))
}

fn collect_app_clients(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Array(items) => items
            .iter()
            .for_each(|item| collect_app_clients(item, found)),
        Value::Object(map) => {
            let is_app = map.get("info").and_then(|info| info["kind"].as_str()) == Some("app");
            match map.get("client_id").and_then(Value::as_str) {
                Some(id) if is_app => found.push(id.to_string()),
                _ => map
                    .values()
                    .for_each(|item| collect_app_clients(item, found)),
            }
        }
        _ => {}
    }
}

pub fn app_clients() -> Result<Vec<String>> {
    let mut command = Command::new(program());
    command.args(["client", "ls", "--json"]);
    let value = json_output(command, "client ls")?;
    let mut found = Vec::new();
    collect_app_clients(&value, &mut found);
    Ok(found)
}

pub fn events(session: Option<&str>) -> Result<Child> {
    let mut command = Command::new(program());
    command.arg("events");
    match session {
        Some(session) => command.args(["-s", session]),
        None => command.arg("--all"),
    };
    command
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting rex events")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub session_id: Option<String>,
    pub kind: String,
    pub block_id: Option<String>,
    pub payload: Value,
}

pub fn parse_event(line: &str) -> Option<Event> {
    let raw: Value = serde_json::from_str(line).ok()?;
    let (session_id, inner) = match raw["type"].as_str()? {
        "session_event" => (
            raw["payload"]["session_id"].as_str().map(String::from),
            raw["payload"]["event"].clone(),
        ),
        _ => (None, raw),
    };
    let kind = inner["type"].as_str()?;
    let payload = &inner["payload"];
    let block_id = payload["block_id"].as_str().map(String::from);
    if kind != "block_event" {
        return Some(Event {
            session_id,
            kind: kind.to_string(),
            block_id,
            payload: payload.clone(),
        });
    }
    let creator = payload["creator_name"].as_str()?;
    let name = payload["name"].as_str()?;
    let prefix = if creator == TERMINAL_CREATOR {
        "terminal"
    } else {
        creator
    };
    Some(Event {
        session_id,
        kind: format!("{prefix}.{name}"),
        block_id,
        payload: payload["payload"].clone(),
    })
}

pub fn terminal_block(label: &str, command: &[String], cwd: Option<&Path>) -> Value {
    let mut options = json!({ "command": command, "interactive": true });
    if let Some(cwd) = cwd {
        options["cwd"] = json!(cwd);
    }
    json!({ "block": { "flavor": TERMINAL_FLAVOR, "label": label, "options": options } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_events_are_unwrapped() {
        let line = r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"block_owner_changed","payload":{"block_id":"block:9","owner":"client:7","reason":"create"}}}}"#;
        let event = parse_event(line).unwrap();
        assert_eq!(event.session_id.as_deref(), Some("session:1"));
        assert_eq!(event.kind, "block_owner_changed");
        assert_eq!(event.block_id.as_deref(), Some("block:9"));
        assert_eq!(event.payload["reason"], "create");
    }

    #[test]
    fn terminal_block_events_get_dotted_names() {
        let line = r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"block_event","payload":{"block_id":"block:9","creator_name":"com.superlogical.terminal","name":"pwd_changed","payload":{"pwd":"file://host/src/app"}}}}}"#;
        let event = parse_event(line).unwrap();
        assert_eq!(event.kind, "terminal.pwd_changed");
        assert_eq!(event.block_id.as_deref(), Some("block:9"));
        assert_eq!(event.payload["pwd"], "file://host/src/app");
    }

    #[test]
    fn server_events_have_no_session() {
        let line = r#"{"type":"client_joined","payload":{"client":{"client_id":"client:3","info":{"kind":"cli"}}}}"#;
        let event = parse_event(line).unwrap();
        assert_eq!(event.session_id, None);
        assert_eq!(event.kind, "client_joined");
        assert!(parse_event("not json").is_none());
    }

    #[test]
    fn only_app_clients_are_collected() {
        let listing = json!([
            { "client_id": "client:app", "info": { "kind": "app" } },
            { "client_id": "client:cli", "info": { "kind": "cli" } }
        ]);
        let mut found = Vec::new();
        collect_app_clients(&listing, &mut found);
        assert_eq!(found, vec!["client:app".to_string()]);
    }
}
