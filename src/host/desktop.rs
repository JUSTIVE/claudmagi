//! Everything that is not a terminal with a seat (#118).
//!
//! Two kinds of session land here. One is a plain terminal — iTerm, Terminal,
//! whatever `TERM_PROGRAM` says — which has a window but no way to name or
//! reach it. The other is the Claude desktop app, which leaves nothing in the
//! environment at all.
//!
//! The desktop app needs no reading of ours: the registry those sessions
//! write is the same one every session writes, and the app is a reader of it
//! just as this board is. So they already arrive. What they have never had is
//! a seat, which put them all in one bucket called `desktop` and sent a click
//! to Warp. Now they group by the app they are in and a click opens it.
//!
//! A session the app hosts carries the app's own name for it in
//! `CLAUDE_CODE_HOST_SESSION_ID` (`local_<uuid>`), and the app opens that
//! session on `claude://code/continue?session=<it>`: the handler takes a
//! `local_` id there and focuses the session it already has, where
//! `claude://resume` would import a CLI session as a new one. So a click goes
//! to the session, and only a session without that id gets the app alone.

use std::collections::HashMap;
use std::process::Command;

use anyhow::{Context, Result};

use super::{Host, Outcome, Seat};

pub struct Desktop;

/// The app that hosts a session with no terminal of its own.
const APP: &str = "Claude";

/// The link that opens an app session by the id the app gave it. The app
/// takes only `local_` followed by up to 64 letters, digits and dashes there,
/// so anything else is not worth a link.
fn session_url(id: &str) -> Option<String> {
    let rest = id.strip_prefix("local_")?;
    let fits = !rest.is_empty() && rest.len() <= 64 && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    fits.then(|| format!("claude://code/continue?session={id}"))
}

impl Host for Desktop {
    fn id(&self) -> &'static str {
        "desktop"
    }

    /// Claims whatever the other hosts passed on, which is why it is asked
    /// last. A terminal names itself and gets its own group; anything else is
    /// the desktop app.
    fn seat(&self, env: &HashMap<String, String>) -> Option<Seat> {
        Some(match env.get("TERM_PROGRAM") {
            Some(prog) => Seat { host: "term", handle: prog.clone(), window: None, focus_url: None },
            // The handle stays empty: the app's sessions share one group, and
            // the id is only needed on the way back.
            None => Seat {
                host: "desktop",
                handle: String::new(),
                window: None,
                focus_url: env.get("CLAUDE_CODE_HOST_SESSION_ID").and_then(|id| session_url(id)),
            },
        })
    }

    fn focus(&self, seat: &Seat) -> Result<Outcome> {
        if seat.host == "desktop" {
            if let Some(url) = seat.focus_url.as_deref() {
                if Command::new("open").arg(url).status().is_ok_and(|s| s.success()) {
                    return Ok(Outcome::Focused(url.to_string()));
                }
            }
        }
        // A terminal we cannot address is still a terminal: bring up the one
        // the session named rather than the desktop app.
        let app = if seat.host == "term" && !seat.handle.is_empty() { seat.handle.as_str() } else { APP };
        Command::new("open").args(["-a", app]).status().with_context(|| format!("activating {app}"))?;
        Ok(Outcome::ActivatedApp(app.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// A click on an app session has to land on that session, not on
    /// whichever one the app last showed.
    #[test]
    fn an_app_session_is_reached_by_the_id_the_app_gave_it() {
        let seat = Desktop
            .seat(&env(&[("CLAUDE_CODE_HOST_SESSION_ID", "local_b12acb79-000f-459d-a813-489192a9878f")]))
            .unwrap();
        assert_eq!(seat.host, "desktop");
        assert!(seat.handle.is_empty(), "app sessions still share one group");
        assert_eq!(
            seat.focus_url.as_deref(),
            Some("claude://code/continue?session=local_b12acb79-000f-459d-a813-489192a9878f")
        );

        assert_eq!(Desktop.seat(&env(&[])).unwrap().focus_url, None, "no id, no link: the app alone");
        for bad in ["", "local_", "cse_1", "local_a&b=c", &format!("local_{}", "a".repeat(65))] {
            assert_eq!(session_url(bad), None, "{bad:?} is not an id the app takes");
        }
    }
}
