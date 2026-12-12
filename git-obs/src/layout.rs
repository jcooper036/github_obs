use std::env;
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::rexctl::{self, BAR_LABEL, Node, Window};

pub const BAR_RATIO: f64 = 0.99;
const AGENT_RATIO: f64 = 0.7;
const FLOAT_BOUNDS: [f64; 4] = [0.15, 0.12, 0.7, 0.7];
const SETTLE: Duration = Duration::from_millis(400);

pub fn own_command(args: &[&str]) -> Result<Vec<String>> {
    let exe = env::current_exe().context("locating the git-obs binary")?;
    let mut command = vec![exe.to_string_lossy().to_string()];
    command.extend(args.iter().map(|arg| arg.to_string()));
    Ok(command)
}

struct BarPlace<'a> {
    bar: &'a str,
    main: &'a Node,
    ratio: f64,
}

fn bar_place(window: &Window) -> Option<BarPlace<'_>> {
    let bar = window.bar()?;
    let split = window.tiled()?.layout.as_ref()?.split.as_ref()?;
    let at_bottom = split.direction == "vertical"
        && split.after.block_id.as_deref() == Some(bar.block_id.as_str());
    at_bottom.then_some(BarPlace {
        bar: &bar.block_id,
        main: &split.before,
        ratio: split.ratio,
    })
}

fn first_new_block(reply: &Value) -> Result<String> {
    reply["block_ids"][0]
        .as_str()
        .map(String::from)
        .context("rex returned no block id")
}

fn resize(session: &str, direction: &str, before: &str, after: &str, ratio: f64) -> Result<()> {
    let args = json!({
        "direction": direction,
        "before_block_id": before,
        "after_block_id": after,
        "ratio": ratio,
    });
    rexctl::api(Some(session), "session.resize_pane", args).map(|_| ())
}

pub fn add_bar(session: &str, window: &Window) -> Result<Option<String>> {
    if window.bar().is_some() {
        return Ok(None);
    }
    let Some(anchor) = window
        .tiled()
        .and_then(|layer| layer.layout.as_ref())
        .and_then(Node::id)
    else {
        return Ok(None);
    };
    let args = json!({
        "anchor_id": anchor,
        "direction": "vertical",
        "side": "after",
        "ratio": BAR_RATIO,
        "focus": false,
        "layout": rexctl::terminal_block(BAR_LABEL, &own_command(&["bar"])?, None),
    });
    let reply = rexctl::api(Some(session), "session.new_split", args)?;
    first_new_block(&reply).map(Some)
}

pub fn pin_bar(session: &str, window: &Window) -> Result<bool> {
    let Some(place) = bar_place(window) else {
        return Ok(false);
    };
    if (place.ratio - BAR_RATIO).abs() < 0.001 {
        return Ok(false);
    }
    let Some(above) = place.main.first_block() else {
        return Ok(false);
    };
    resize(session, "vertical", above, place.bar, BAR_RATIO)?;
    Ok(true)
}

pub fn open_float(
    session: &str,
    window_id: &str,
    label: &str,
    command: &[String],
    cwd: Option<&Path>,
) -> Result<String> {
    let args = json!({
        "window_id": window_id,
        "bounds": FLOAT_BOUNDS,
        "focus": true,
        "layout": rexctl::terminal_block(label, command, cwd),
    });
    let reply = rexctl::api(Some(session), "session.new_layer", args)?;
    first_new_block(&reply)
}

pub fn open_tab(session: &str, label: &str, command: &[String], cwd: &Path) -> Result<String> {
    let args = json!({
        "window_label": label,
        "focus": true,
        "layout": rexctl::terminal_block(label, command, Some(cwd)),
    });
    let reply = rexctl::api(Some(session), "session.new_window", args)?;
    first_new_block(&reply)
}

pub fn open_agent_column(
    session: &str,
    window: &Window,
    label: &str,
    command: &[String],
    cwd: &Path,
) -> Result<String> {
    let root = window
        .tiled()
        .and_then(|layer| layer.layout.as_ref())
        .context("the tab has no layout")?;
    let main = bar_place(window).map_or(root, |place| place.main);
    let anchor = main.id().context("the tab has no pane to split")?;
    let left = main.first_block().context("the tab has no pane to split")?;
    let args = json!({
        "anchor_id": anchor,
        "direction": "horizontal",
        "side": "after",
        "ratio": AGENT_RATIO,
        "focus": true,
        "layout": rexctl::terminal_block(label, command, Some(cwd)),
    });
    let reply = rexctl::api(Some(session), "session.new_split", args)?;
    let block = first_new_block(&reply)?;
    thread::sleep(SETTLE);
    resize(session, "horizontal", left, &block, AGENT_RATIO)?;
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(layout: Value, bar_label: &str) -> Window {
        serde_json::from_value(json!({
            "window_id": "window:1",
            "layers": [{
                "layer_id": "layer:1",
                "kind": "tiled",
                "layout": layout,
                "blocks": [
                    { "block_id": "block:a", "label": "shell" },
                    { "block_id": "block:b", "label": "shell" },
                    { "block_id": "block:bar", "label": bar_label },
                ],
            }],
        }))
        .unwrap()
    }

    fn bottom_bar_layout() -> Value {
        json!({ "split": {
            "split_id": "split:root", "direction": "vertical", "ratio": 0.5,
            "before": { "split": {
                "split_id": "split:main", "direction": "horizontal", "ratio": 0.5,
                "before": { "block_id": "block:a" },
                "after": { "block_id": "block:b" },
            }},
            "after": { "block_id": "block:bar" },
        }})
    }

    #[test]
    fn main_area_is_everything_above_a_bottom_bar() {
        let window = window(bottom_bar_layout(), BAR_LABEL);
        let place = bar_place(&window).unwrap();
        assert_eq!(place.bar, "block:bar");
        assert_eq!(place.main.id(), Some("split:main"));
        assert_eq!(place.main.first_block(), Some("block:a"));
    }

    #[test]
    fn a_bar_moved_off_the_bottom_is_left_alone() {
        let layout = json!({ "split": {
            "split_id": "split:root", "direction": "horizontal", "ratio": 0.5,
            "before": { "block_id": "block:a" },
            "after": { "block_id": "block:bar" },
        }});
        assert!(bar_place(&window(layout, BAR_LABEL)).is_none());
        assert!(bar_place(&window(bottom_bar_layout(), "shell")).is_none());
    }
}
