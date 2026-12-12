use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};

pub struct Home {
    root: PathBuf,
}

impl Home {
    pub fn resolve(explicit: Option<PathBuf>) -> Result<Self> {
        let root = match explicit {
            Some(path) => path,
            None => dirs::home_dir()
                .context("finding the home directory")?
                .join(".git_tools"),
        };
        Ok(Self { root })
    }

    pub fn ensure(&self) -> Result<()> {
        for dir in [self.prompts_dir(), self.presence_dir()] {
            fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    pub fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }

    pub fn queue_path(&self) -> PathBuf {
        self.root.join("queue.json")
    }

    pub fn agents_path(&self) -> PathBuf {
        self.root.join("agents.json")
    }

    pub fn heartbeat_path(&self) -> PathBuf {
        self.root.join("heartbeat")
    }

    pub fn refresh_path(&self) -> PathBuf {
        self.root.join("refresh")
    }

    pub fn polling_path(&self) -> PathBuf {
        self.root.join("polling")
    }

    pub fn presence_dir(&self) -> PathBuf {
        self.root.join("presence")
    }

    pub fn prompts_dir(&self) -> PathBuf {
        self.root.join("prompts")
    }

    pub fn lock_path(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}.lock"))
    }

    pub fn log_path(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}.log"))
    }

    pub fn touch(&self, path: &Path) -> Result<()> {
        fs::write(path, b"").with_context(|| format!("touching {}", path.display()))
    }

    pub fn modified(&self, path: &Path) -> Option<SystemTime> {
        fs::metadata(path).and_then(|meta| meta.modified()).ok()
    }
}
