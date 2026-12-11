use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::config::{self, Config};
use crate::proc;
use crate::rexctl::{self, View, Window};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Focus {
    pub window_id: Option<String>,
    pub target: Option<String>,
    pub bar_focused: bool,
    pub hidden: bool,
}

fn is_tiled(window: &Window, block_id: &str) -> bool {
    window
        .tiled()
        .is_some_and(|layer| layer.blocks.iter().any(|block| block.block_id == block_id))
}

impl Focus {
    pub fn observe(&mut self, view: &View, bar_block: &str) {
        let Some(window) = view.window_of(bar_block) else {
            return;
        };
        if self.window_id.as_deref() != Some(&window.window_id) {
            self.window_id = Some(window.window_id.clone());
        }
        let shown = view.active_window_id.as_deref();
        self.hidden = shown.is_some_and(|id| id != window.window_id);
        let focused = window.focused_block_id.as_deref();
        self.bar_focused = focused == Some(bar_block);
        let pane = focused.filter(|id| *id != bar_block && is_tiled(window, id));
        match pane {
            Some(id) => self.target = Some(id.to_string()),
            None => {
                self.target.take_if(|target| !window.contains(target));
            }
        }
    }
}

pub fn registered_slug(
    config: &Config,
    dir: &Path,
    origin: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let entry = config.repo_for_dir(dir).or_else(|| config.repo(&origin()?));
    entry.map(|entry| entry.slug.clone())
}

fn origin_slug(dir: &Path) -> Option<String> {
    let url = proc::capture("git", &["remote", "get-url", "origin"], Some(dir)).ok()?;
    config::parse_slug(&url)
}

pub struct Tracker {
    session: String,
    bar_block: String,
    focus: Focus,
    context: Option<String>,
    origins: HashMap<PathBuf, Option<String>>,
}

impl Tracker {
    pub fn new(session: String, bar_block: String, window_id: Option<String>) -> Self {
        let focus = Focus {
            window_id,
            ..Focus::default()
        };
        Self {
            session,
            bar_block,
            focus,
            context: None,
            origins: HashMap::new(),
        }
    }

    pub fn focus(&self) -> &Focus {
        &self.focus
    }

    pub fn context(&self) -> Option<&str> {
        self.context.as_deref()
    }

    pub fn refresh(&mut self) -> Result<()> {
        let view = rexctl::view(&self.session)?;
        self.focus.observe(&view, &self.bar_block);
        Ok(())
    }

    pub fn resolve(&mut self, config: &Config) -> Result<()> {
        let Some(target) = self.focus.target.as_deref() else {
            return Ok(());
        };
        self.context = None;
        let Some(dir) = rexctl::foreground_cwd(&self.session, target)? else {
            return Ok(());
        };
        let origins = &mut self.origins;
        let origin = || {
            if let Some(known) = origins.get(&dir) {
                return known.clone();
            }
            let slug = origin_slug(&dir);
            origins.insert(dir.clone(), slug.clone());
            slug
        };
        self.context = registered_slug(config, &dir, origin);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RepoEntry;
    use serde_json::{Value, json};

    const BAR: &str = "block:bar";

    fn config() -> Config {
        let mut config = Config::default();
        for (slug, path) in [
            ("acme/widgets", "/src/widgets"),
            ("acme/gadgets", "/src/gadgets"),
        ] {
            config.add(RepoEntry {
                slug: slug.to_string(),
                path: PathBuf::from(path),
            });
        }
        config
    }

    fn slug(dir: &str, origin: Option<&str>) -> Option<String> {
        registered_slug(&config(), Path::new(dir), || origin.map(String::from))
    }

    fn view(focused: Value, floating: &[&str]) -> View {
        let float = |id: &&str| json!({ "block_id": id, "label": "popup" });
        serde_json::from_value(json!({
            "revision": 1,
            "active_window_id": "window:1",
            "windows": [
                {
                    "window_id": "window:0",
                    "focused_block_id": "block:elsewhere",
                    "layers": [{
                        "layer_id": "layer:0",
                        "kind": "tiled",
                        "blocks": [{ "block_id": "block:elsewhere", "label": "shell" }],
                    }],
                },
                {
                    "window_id": "window:1",
                    "focused_block_id": focused,
                    "layers": [
                        {
                            "layer_id": "layer:1",
                            "kind": "tiled",
                            "blocks": [
                                { "block_id": "block:a", "label": "shell" },
                                { "block_id": "block:b", "label": "shell" },
                                { "block_id": BAR, "label": "git-obs" },
                            ],
                        },
                        {
                            "layer_id": "layer:2",
                            "kind": "floating",
                            "blocks": floating.iter().map(float).collect::<Vec<_>>(),
                        },
                    ],
                },
            ],
        }))
        .unwrap()
    }

    #[test]
    fn a_worktree_directory_inside_a_repo_path_is_that_repo() {
        let never = || panic!("the path already matched");
        let dir = Path::new("/src/widgets/.worktrees/fix-parser/src/bar");
        let found = registered_slug(&config(), dir, never);
        assert_eq!(found.as_deref(), Some("acme/widgets"));
        let root = registered_slug(&config(), Path::new("/src/gadgets"), never);
        assert_eq!(root.as_deref(), Some("acme/gadgets"));
    }

    #[test]
    fn a_sibling_directory_with_a_shared_prefix_is_not_the_repo() {
        assert_eq!(slug("/src/widgets-old", None), None);
        assert_eq!(slug("/src", None), None);
    }

    #[test]
    fn a_checkout_elsewhere_resolves_through_its_origin() {
        let found = slug("/tmp/review/widgets", Some("Acme/Widgets"));
        assert_eq!(found.as_deref(), Some("acme/widgets"));
    }

    #[test]
    fn an_unregistered_origin_is_no_context() {
        assert_eq!(slug("/tmp/other", Some("acme/sprockets")), None);
    }

    #[test]
    fn the_focused_pane_in_the_bars_tab_is_the_target() {
        let mut focus = Focus::default();
        focus.observe(&view(json!("block:a"), &[]), BAR);
        assert_eq!(focus.window_id.as_deref(), Some("window:1"));
        assert_eq!(focus.target.as_deref(), Some("block:a"));
        assert!(!focus.bar_focused);
        focus.observe(&view(json!("block:b"), &[]), BAR);
        assert_eq!(focus.target.as_deref(), Some("block:b"));
    }

    #[test]
    fn focusing_the_bar_keeps_the_pane_to_return_to() {
        let mut focus = Focus::default();
        focus.observe(&view(json!("block:b"), &[]), BAR);
        focus.observe(&view(json!(BAR), &[]), BAR);
        assert!(focus.bar_focused);
        assert_eq!(focus.target.as_deref(), Some("block:b"));
        focus.observe(&view(json!("block:a"), &[]), BAR);
        assert!(!focus.bar_focused);
        assert_eq!(focus.target.as_deref(), Some("block:a"));
    }

    #[test]
    fn a_floating_window_does_not_become_the_target() {
        let mut focus = Focus::default();
        focus.observe(&view(json!("block:a"), &[]), BAR);
        focus.observe(&view(json!("block:popup"), &["block:popup"]), BAR);
        assert!(!focus.bar_focused);
        assert_eq!(focus.target.as_deref(), Some("block:a"));
    }

    #[test]
    fn a_closed_target_is_forgotten() {
        let mut focus = Focus::default();
        focus.observe(&view(json!("block:gone"), &[]), BAR);
        assert_eq!(focus.target, None);
        focus.target = Some("block:gone".to_string());
        focus.observe(&view(json!(BAR), &[]), BAR);
        assert_eq!(focus.target, None);
        focus.observe(&view(Value::Null, &[]), BAR);
        assert_eq!(focus.target, None);
        assert!(!focus.bar_focused);
    }

    #[test]
    fn a_bar_in_a_background_tab_is_hidden() {
        let mut focus = Focus::default();
        let mut view = view(json!("block:a"), &[]);
        focus.observe(&view, BAR);
        assert!(!focus.hidden);
        view.active_window_id = Some("window:0".to_string());
        focus.observe(&view, BAR);
        assert!(focus.hidden);
        assert_eq!(focus.target.as_deref(), Some("block:a"));
        view.active_window_id = None;
        focus.observe(&view, BAR);
        assert!(!focus.hidden);
    }

    #[test]
    fn a_view_without_the_bar_changes_nothing() {
        let mut focus = Focus::default();
        focus.observe(&view(json!("block:a"), &[]), BAR);
        let before = focus.clone();
        focus.observe(&view(json!("block:b"), &[]), "block:missing");
        assert_eq!(focus, before);
    }
}
