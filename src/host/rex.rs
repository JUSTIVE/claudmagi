//! Rex: a terminal multiplexer whose server owns the blocks (#277).
//!
//! Rex runs every shell as a *block* on its server, and the app lays blocks
//! out in windows — what the app shows as a tab — inside sessions. Claude
//! Code started in a block writes the registry record it writes anywhere
//! (#118), so a Rex session was already on the board — as `term:rex`, since
//! `TERM_PROGRAM` is all a plain terminal leaves behind: every Rex session in
//! one lump, and a click that could only open the app.
//!
//! What Rex leaves in the environment is `REX_BLOCK` — `block:<uuid>`, the
//! block's full id, which the `rex` CLI takes anywhere it takes a target. The
//! window belongs to the layout rather than to the block, so it is asked for
//! the way Herdr's tab is (#189): over the server's own socket, one
//! `rex block ls` per Rex session, milliseconds and nothing to grant.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::{Host, Outcome, Seat, run_with_timeout};

/// What Rex calls the block a program runs in. `REX_SERVER` is beside it, but
/// it names the server, not this block.
const BLOCK: &str = "REX_BLOCK";

/// How long one answer about windows is kept.
const WINDOWS_TTL: Duration = Duration::from_secs(3);
/// How soon to ask again after a miss (#59): a server that was busy for a
/// moment must not pass for "no windows" for a whole TTL.
const WINDOWS_RETRY: Duration = Duration::from_millis(400);
/// A local socket answers in milliseconds; this is only here so a wedged
/// server cannot hold up a snapshot.
const ASK_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Default)]
pub struct Rex {
    windows: Mutex<Option<Windows>>,
}

struct Windows {
    map: HashMap<String, String>,
    fetched: Instant,
    /// Whether this came from an answer that actually listed blocks.
    good: bool,
}

impl Host for Rex {
    fn id(&self) -> &'static str {
        "rex"
    }

    fn seat(&self, env: &HashMap<String, String>) -> Option<Seat> {
        let block = env.get(BLOCK).map(|s| bare(s)).filter(|s| !s.is_empty())?;
        Some(Seat {
            host: "rex",
            handle: block.to_string(),
            // The layout knows which window this block is in; the block does
            // not. `windows` goes and asks.
            window: None,
            focus_url: None,
        })
    }

    fn windows(&self, handles: &[&str]) -> HashMap<String, String> {
        if handles.is_empty() {
            return HashMap::new();
        }
        let windows = self.windows();
        handles.iter().filter_map(|h| windows.get(*h).map(|w| ((*h).to_string(), w.clone()))).collect()
    }

    // `gone` (#186) stays the default silence, as Herdr's does: a block owns
    // its shell, so a session that is still running still has a block.

    fn focus(&self, seat: &Seat) -> Result<Outcome> {
        if !seat.handle.is_empty() && self.show(&seat.handle) {
            // The server now has the block focused and its window active, but
            // the app keeps its own tab and does not follow: only an action
            // sent to the app moves it, and the app takes actions only with
            // Remote Control on (#279). macOS still has to be told to bring
            // the app to the front either way.
            let switched = select_tab(&seat.handle);
            let _ = Command::new("open").args(["-a", "Rex"]).status();
            return Ok(Outcome::Focused(if switched {
                format!("rex block {}", seat.handle)
            } else {
                format!("rex block {}, tab not switched: turn on Remote Control in Rex Settings › General", seat.handle)
            }));
        }
        Command::new("open").args(["-a", "Rex"]).status().context("activating Rex")?;
        Ok(Outcome::ActivatedApp("Rex".into()))
    }
}

impl Rex {
    /// Cached block → window map; empty when there is no server to ask.
    fn windows(&self) -> HashMap<String, String> {
        let mut guard = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        let ttl = match guard.as_ref() {
            Some(w) if w.good => WINDOWS_TTL,
            _ => WINDOWS_RETRY,
        };
        if guard.as_ref().is_none_or(|w| w.fetched.elapsed() > ttl) {
            match ask_windows() {
                Some(map) if !map.is_empty() => {
                    *guard = Some(Windows { map, fetched: Instant::now(), good: true })
                }
                // A server that is down or busy is not the same as one with no
                // blocks in it: keep the last good answer (#59).
                _ => match guard.as_mut() {
                    Some(w) => w.fetched = Instant::now(),
                    None => *guard = Some(Windows { map: HashMap::new(), fetched: Instant::now(), good: false }),
                },
            }
        }
        guard.as_ref().map(|w| w.map.clone()).unwrap_or_default()
    }

    /// Asks the server to focus this block. False when there is no `rex`, no
    /// server, or the block is not there.
    fn show(&self, block: &str) -> bool {
        let Some(mut cmd) = rex() else { return false };
        cmd.args(["block", "focus", &format!("block:{block}")]);
        run_with_timeout(cmd, ASK_TIMEOUT).is_some()
    }
}

/// Tells the Rex app on this Mac to show the block's tab, with its
/// `session.select` action. False when the block, its session or an app
/// cannot be found, or the app refuses (Remote Control off).
///
/// Not simply the block's owner: one server can have apps on other machines
/// (a Mac mini over Tailscale), and a block opened there is owned there. Told
/// to the owner, the action switches that machine's tab and says it worked,
/// while the Rex this Mac brings to the front stays where it was (#284).
fn select_tab(block: &str) -> bool {
    let Some(mut cmd) = rex() else { return false };
    cmd.args(["block", "inspect", &format!("block:{block}"), "--json"]);
    let Some(place) = run_with_timeout(cmd, ASK_TIMEOUT).and_then(|t| parse_place(&t)) else { return false };
    let Some(mut cmd) = rex() else { return false };
    cmd.args(["client", "ls", "--json"]);
    let listed = run_with_timeout(cmd, ASK_TIMEOUT);
    let Some(client) = listed.and_then(|t| app_for(&t, &place)).or(place.owner.clone()) else { return false };
    let Some(mut cmd) = rex() else { return false };
    cmd.args(["-C", &client, "do", "session.select"]);
    cmd.arg(format!("session_id={}", place.session));
    cmd.arg(format!("window_id={}", place.window));
    run_with_timeout(cmd, ASK_TIMEOUT).is_some()
}

/// Where a block sits, from `rex block inspect --json`.
#[derive(Debug, PartialEq)]
struct Place {
    session: String,
    window: String,
    /// The client that placed it: the app whose tab it is.
    owner: Option<String>,
}

fn parse_place(text: &str) -> Option<Place> {
    let doc = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let block = doc.get("block")?;
    Some(Place {
        session: doc.get("session_id")?.as_str()?.to_string(),
        window: block.get("window_id")?.as_str()?.to_string(),
        owner: block.get("owner").and_then(|o| o.as_str()).map(str::to_string),
    })
}

/// From `rex client ls --json`, the app to tell: one on this Mac (it came in
/// over the unix socket, not Tailscale) with the block's session open, the
/// owner first if it is one of them; else any app with the session.
fn app_for(text: &str, place: &Place) -> Option<String> {
    let doc = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let apps: Vec<(&str, bool)> = doc
        .get("clients")?
        .as_array()?
        .iter()
        .filter(|c| c.pointer("/info/kind").and_then(|k| k.as_str()) == Some("app"))
        .filter(|c| c.get("connection_state").and_then(|s| s.as_str()).is_none_or(|s| s == "connected"))
        .filter(|c| {
            c.get("session_ids")
                .and_then(|s| s.as_array())
                .is_some_and(|s| s.iter().any(|s| s.as_str() == Some(place.session.as_str())))
        })
        .filter_map(|c| {
            let local = c.pointer("/principal/transport").and_then(|t| t.as_str()) == Some("unix");
            Some((c.get("client_id")?.as_str()?, local))
        })
        .collect();
    let owned = |id: &str| place.owner.as_deref() == Some(id);
    let pick = apps
        .iter()
        .find(|(id, local)| *local && owned(id))
        .or_else(|| apps.iter().find(|(_, local)| *local))
        .or_else(|| apps.iter().find(|(id, _)| owned(id)))
        .or_else(|| apps.first());
    pick.map(|(id, _)| id.to_string())
}

/// `rex` with the one flag every call here needs: the board looks at a
/// server, it never starts one.
///
/// Nor does it ask from inside any one session. A board launched from a
/// shell in a Rex block (`open` passes the shell's environment on) carries
/// that block's `REX_BLOCK`, and the CLI then looks blocks up only in that
/// block's session: every other session's block is "not found", so its tab
/// never opens (#289).
fn rex() -> Option<Command> {
    let mut cmd = Command::new(bin()?);
    cmd.arg("--autostart=false");
    for var in SCOPING {
        cmd.env_remove(var);
    }
    Some(cmd)
}

/// What a shell in a Rex block is given that narrows the CLI to one session.
const SCOPING: [&str; 2] = ["REX_BLOCK", "REX_SESSION"];

/// Every Rex session's blocks, as a block → window map. `None` when there is
/// nothing to ask or the ask failed, which is not the same as no blocks.
///
/// `block ls --json` will not take `--all`, so it is one call per session;
/// a person has a handful, and each is a local socket round trip.
fn ask_windows() -> Option<HashMap<String, String>> {
    let mut cmd = rex()?;
    cmd.args(["ls", "--json"]);
    let sessions = parse_sessions(&run_with_timeout(cmd, ASK_TIMEOUT)?);
    let mut out = HashMap::new();
    for session in sessions {
        let Some(mut cmd) = rex() else { break };
        cmd.args(["block", "ls", "-s", &session, "--json", "--short=false"]);
        if let Some(text) = run_with_timeout(cmd, ASK_TIMEOUT) {
            out.extend(parse_blocks(&text));
        }
    }
    Some(out)
}

/// Where the `rex` command lives. The app keeps it inside its own support
/// folder and puts nothing on the PATH an app bundle is launched with (a
/// shell in a block gets `REX_BIN_DIR`; the board does not), so the path is
/// worked out rather than looked up.
fn bin() -> Option<PathBuf> {
    let mut tries = Vec::new();
    if let Some(home) = dirs::home_dir() {
        tries.push(home.join(
            "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex",
        ));
    }
    tries.push(PathBuf::from("/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex"));
    tries.push(PathBuf::from("/opt/homebrew/bin/rex"));
    tries.push(PathBuf::from("/usr/local/bin/rex"));
    tries.into_iter().find(|p| p.is_file())
}

/// `rex ls --json`, as session ids.
fn parse_sessions(text: &str) -> Vec<String> {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    doc.get("sessions")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("session_id").and_then(|i| i.as_str()).map(str::to_string))
        .collect()
}

/// `rex block ls --json`, as `block → window`.
///
/// A block the app has not placed in a window (`window_id` missing) keeps a
/// group of its own rather than joining one it is not in.
fn parse_blocks(text: &str) -> HashMap<String, String> {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(text) else { return HashMap::new() };
    doc.get("blocks")
        .and_then(|b| b.as_array())
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let block = b.get("block_id")?.as_str()?;
            let window = b.get("window_id")?.as_str()?;
            Some((bare(block).to_string(), short_window(window)))
        })
        .collect()
}

/// A block id without its `block:` kind, which is how a seat holds it: the
/// group key is `host:handle` split at the first colon, so a handle that
/// carried its own would read as a pane called `block`.
fn bare(id: &str) -> &str {
    id.strip_prefix("block:").unwrap_or(id)
}

/// The tail of a window id, which is what Rex itself names a window by
/// ("Window dc62adf2"). Not the head: the ids are UUIDv7, whose head is the
/// clock, so two windows opened a minute apart share their first eight
/// digits.
fn short_window(id: &str) -> String {
    let body = id.strip_prefix("window:").unwrap_or(id);
    let hex: Vec<char> = body.chars().filter(|c| *c != '-').collect();
    hex[hex.len().saturating_sub(8)..].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// The board asks across every session, even when it was launched from
    /// a shell inside one (#289).
    #[test]
    fn the_board_asks_rex_from_no_session_of_its_own() {
        let Some(cmd) = rex() else { return };
        let removed: Vec<&str> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .filter_map(|(k, _)| k.to_str())
            .collect();
        for var in SCOPING {
            assert!(removed.contains(&var), "{var} must not reach the CLI");
        }
    }

    /// Rex's own mark in the environment is the block id; `TERM_PROGRAM=rex`
    /// alone is what used to lump every Rex session into `term:rex` (#277).
    #[test]
    fn a_rex_session_is_claimed_by_its_block() {
        let host = Rex::default();
        let seat = host
            .seat(&env(&[
                ("REX_BLOCK", "block:01a26316-39a5-76ed-a623-2482469cba3e"),
                ("REX_SERVER", "unix:///Users/x/Library/Application%20Support/rex/server.sock"),
                ("TERM_PROGRAM", "rex"),
            ]))
            .expect("Rex claims it");
        assert_eq!((seat.host, seat.handle.as_str()), ("rex", "01a26316-39a5-76ed-a623-2482469cba3e"));
        assert_eq!(seat.window, None, "the window belongs to the layout, and is asked for");

        assert!(host.seat(&env(&[("TERM_PROGRAM", "rex")])).is_none(), "TERM_PROGRAM alone is not a seat");
        assert!(host.seat(&env(&[("REX_BLOCK", "")])).is_none(), "an empty block seats nobody");
        assert!(host.seat(&env(&[("REX_BLOCK", "block:")])).is_none(), "nor does a bare kind");
    }

    /// One answer per session seats every block in it, blocks sharing a
    /// window share a key, and two windows opened close together do not
    /// (UUIDv7 heads are the clock).
    #[test]
    fn the_server_says_which_window_each_block_is_in() {
        let sessions = parse_sessions(
            r#"{"sessions":[{"session_id":"session:01a26315-799e-750c-8dec-50f89a3b7258","label":"Onboarding"}]}"#,
        );
        assert_eq!(sessions, vec!["session:01a26315-799e-750c-8dec-50f89a3b7258".to_string()]);

        let map = parse_blocks(
            r#"{"blocks":[
              {"block_id":"block:a","window_id":"window:01a26315-799e-77d3-b5ed-e72ddc62adf2","placement":"placed"},
              {"block_id":"block:b","window_id":"window:01a26315-799e-77d3-b5ed-e72ddc62adf2","placement":"placed"},
              {"block_id":"block:c","window_id":"window:01a26315-7a00-7000-8000-000011112222","placement":"placed"},
              {"block_id":"block:d","placement":"parked"}
            ]}"#,
        );
        assert_eq!(map.get("a").map(String::as_str), Some("dc62adf2"), "the name Rex gives the window");
        assert_eq!(map.get("a"), map.get("b"));
        assert_ne!(map.get("a"), map.get("c"), "same clock head, different windows");
        assert_eq!(map.get("d"), None, "a block in no window joins no window");

        let seated = Seat { host: "rex", handle: "a".into(), window: map.get("a").cloned(), focus_url: None };
        assert_eq!(super::super::group_key(&seated), "rex-tab:dc62adf2");
        let unplaced = Seat { host: "rex", handle: "01a26316-39a5".into(), window: None, focus_url: None };
        assert_eq!(super::super::group_key(&unplaced), "rex:01a26316-39a5", "no `block:` to split on");

        assert!(parse_blocks("not json").is_empty());
        assert!(parse_sessions("not json").is_empty());
    }

    /// The app keeps its own tab, so a click has to name the block's session,
    /// window and app to the app (#279).
    #[test]
    fn a_block_says_which_tab_to_show_and_in_which_app() {
        let place = parse_place(
            r#"{"session_id":"session:s1","block":{"block_id":"block:a","window_id":"window:w1","owner":"client:app"},"api":{}}"#,
        )
        .expect("a placed block");
        assert_eq!(
            place,
            Place { session: "session:s1".into(), window: "window:w1".into(), owner: Some("client:app".into()) }
        );
        assert_eq!(parse_place(r#"{"session_id":"session:s1","block":{"block_id":"block:d"}}"#), None, "parked");

        let clients = r#"{"clients":[
          {"client_id":"client:cli","info":{"kind":"cli"},"session_ids":["session:s1"]},
          {"client_id":"client:other","info":{"kind":"app"},"session_ids":["session:s2"]},
          {"client_id":"client:app","info":{"kind":"app"},"session_ids":["session:s1"]}
        ]}"#;
        let at = |session: &str, owner: Option<&str>| Place {
            session: session.into(),
            window: "window:w1".into(),
            owner: owner.map(str::to_string),
        };
        assert_eq!(app_for(clients, &at("session:s1", None)).as_deref(), Some("client:app"), "an app, with that session");
        assert_eq!(app_for(clients, &at("session:s3", None)), None);
    }

    /// One server, two Macs: a block opened on the Mac mini is owned by the
    /// app there, and telling that app switches the Mac mini's tab, not the
    /// one in front of the person clicking (#284).
    #[test]
    fn the_tab_switched_is_the_one_on_this_mac() {
        let clients = r#"{"clients":[
          {"client_id":"client:mini","info":{"kind":"app"},"principal":{"transport":"tailscale"},
           "connection_state":"connected","session_ids":["session:s1"]},
          {"client_id":"client:gone","info":{"kind":"app"},"principal":{"transport":"unix"},
           "connection_state":"lost","session_ids":["session:s1"]},
          {"client_id":"client:here","info":{"kind":"app"},"principal":{"transport":"unix"},
           "connection_state":"connected","session_ids":["session:s1"]}
        ]}"#;
        let at = |owner: Option<&str>| Place {
            session: "session:s1".into(),
            window: "window:w1".into(),
            owner: owner.map(str::to_string),
        };
        assert_eq!(app_for(clients, &at(Some("client:mini"))).as_deref(), Some("client:here"), "owned there, shown here");
        assert_eq!(app_for(clients, &at(None)).as_deref(), Some("client:here"), "no owner: still this Mac, not the first listed");
        assert_eq!(app_for(clients, &at(Some("client:here"))).as_deref(), Some("client:here"));

        let only_mini = r#"{"clients":[
          {"client_id":"client:mini","info":{"kind":"app"},"principal":{"transport":"tailscale"},"session_ids":["session:s1"]}
        ]}"#;
        assert_eq!(app_for(only_mini, &at(None)).as_deref(), Some("client:mini"), "no app here: the one there beats none");
    }
}
