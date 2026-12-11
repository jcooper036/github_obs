use anyhow::{Result, bail};

use crate::action::{Action, ActionCtx};
use crate::cli::Popup;
use crate::home::Home;

pub fn run(_ctx: &ActionCtx, _action: &Action) -> Result<()> {
    bail!("actions not built yet")
}

pub fn popup(_home: &Home, _popup: Popup) -> Result<()> {
    bail!("popups not built yet")
}
