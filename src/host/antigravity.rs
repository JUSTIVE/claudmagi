//! Google Antigravity desktop sessions.
//!
//! Antigravity runs its own conversations outside Claude Code's session
//! registry, so this host claims nothing from a process environment: its
//! seats are constructed by `crate::antigravity` when reading Antigravity's
//! local conversation database. Clicking a tile brings `Antigravity.app` to
//! the front.

use std::collections::HashMap;
use std::process::Command;

use anyhow::{Context, Result};

use super::{Host, Outcome, Seat};

pub struct Antigravity;

/// The macOS application hosting Antigravity conversations.
const APP: &str = "Antigravity";

impl Host for Antigravity {
    fn id(&self) -> &'static str {
        "antigravity"
    }

    fn seat(&self, _env: &HashMap<String, String>) -> Option<Seat> {
        None
    }

    fn focus(&self, _seat: &Seat) -> Result<Outcome> {
        Command::new("open").args(["-a", APP]).status().with_context(|| format!("activating {APP}"))?;
        Ok(Outcome::ActivatedApp(APP.to_string()))
    }
}
