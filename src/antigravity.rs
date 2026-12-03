//! Local Google Antigravity sessions, read from
//! `~/.gemini/antigravity/conversation_summaries.db`.
//!
//! Antigravity keeps a SQLite summary table of every conversation (and its
//! nested subagent conversations) with workspace URIs, title, status, and
//! timestamps. Reading it read-only through `/usr/bin/sqlite3` (the same way
//! `host/warp.rs` reads Warp's database) needs no network call or credentials
//! and stays completely non-intrusive.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::model::{Phase, SessionInfo, SubagentInfo};
use crate::sources::SUBAGENT_LINGER;
use crate::usage;

/// How often to re-query the local SQLite database.
const TTL: Duration = Duration::from_secs(2);
const SQLITE_TIMEOUT: Duration = Duration::from_secs(3);

/// Idle conversations stay on the board for this long after their last update,
/// matching `cloud.rs`. Active conversations are always shown.
const RECENT: Duration = Duration::from_secs(12 * 60 * 60);

const QUERY: &str = "\
PRAGMA query_only = ON; \
SELECT \
  c.conversation_id, \
  COALESCE(c.title, '') AS title, \
  COALESCE(c.preview, '') AS preview, \
  COALESCE(c.workspace_uris, '') AS workspace_uris, \
  COALESCE(c.status, '') AS status, \
  COALESCE(c.not_fully_idle, 0) AS not_fully_idle, \
  COALESCE(c.killed, 0) AS killed, \
  COALESCE(c.nesting_depth, 0) AS nesting_depth, \
  COALESCE(c.parent_conversation_id, '') AS parent_conversation_id, \
  COALESCE(c.agent_name, '') AS agent_name, \
  COALESCE(c.last_modified_time, '') AS last_modified_time, \
  COALESCE(c.last_user_input_time, '') AS last_user_input_time, \
  COALESCE((SELECT MAX(f.archived) FROM conversations_fts f WHERE f.conversation_id = c.conversation_id), 0) AS archived \
FROM conversation_summaries c \
WHERE c.killed = 0 \
ORDER BY c.last_modified_time DESC \
LIMIT 120;";

#[derive(Debug, Deserialize)]
struct RawRow {
    conversation_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    preview: String,
    #[serde(default)]
    workspace_uris: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    not_fully_idle: i64,
    #[serde(default)]
    killed: i64,
    #[serde(default)]
    nesting_depth: i64,
    #[serde(default)]
    parent_conversation_id: String,
    #[serde(default)]
    agent_name: String,
    #[serde(default)]
    last_modified_time: String,
    #[serde(default)]
    last_user_input_time: String,
    #[serde(default)]
    archived: i64,
}

#[derive(Default)]
struct Cache {
    fetched: Option<Instant>,
    sessions: Vec<SessionInfo>,
}

/// Polls Antigravity's local `conversation_summaries.db` on a short TTL.
#[derive(Default)]
pub struct Tracker {
    cache: Mutex<Cache>,
}

impl Tracker {
    pub fn sessions(&self) -> Vec<SessionInfo> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.fetched.is_some_and(|t| t.elapsed() < TTL) {
            return cache.sessions.clone();
        }
        cache.fetched = Some(Instant::now());
        match read_db() {
            DbRead::Ok(list) => cache.sessions = list,
            DbRead::Missing => cache.sessions.clear(),
            DbRead::Busy => {}
        }
        cache.sessions.clone()
    }
}

enum DbRead {
    Ok(Vec<SessionInfo>),
    Missing,
    Busy,
}

pub fn data_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("ANTIGRAVITY_DATA_DIR") {
        return Some(PathBuf::from(dir));
    }
    dirs::home_dir().map(|h| h.join(".gemini").join("antigravity"))
}

fn db_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("conversation_summaries.db"))
}

fn read_db() -> DbRead {
    let Some(path) = db_path() else { return DbRead::Missing };
    if !path.is_file() {
        return DbRead::Missing;
    }
    let Some(json) = query_sqlite(&path) else { return DbRead::Busy };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    DbRead::Ok(parse(&json, now))
}

fn query_sqlite(path: &Path) -> Option<String> {
    let mut cmd = Command::new("/usr/bin/sqlite3");
    // Avoid `-readonly`: WAL-mode SQLite databases reject `-readonly` with
    // SQLITE_CANTOPEN (14) when `-shm` is absent or being checkpointed.
    // `PRAGMA query_only = ON` enforces read-only access while allowing WAL.
    cmd.args(["-batch", "-json", "-cmd", ".timeout 1000", path.to_str()?, QUERY]);
    crate::host::run_with_timeout(cmd, SQLITE_TIMEOUT)
}

/// Parses a timestamp from SQLite (`YYYY-MM-DD HH:MM:SS.fff+00:00` or RFC 3339)
/// into unix seconds.
fn parse_time(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // SQLite datetimes often separate date and time with a space instead of `T`.
    if trimmed.len() >= 11 && trimmed.as_bytes()[10] == b' ' {
        let mut normalized = trimmed.to_string();
        normalized.replace_range(10..11, "T");
        usage::parse_iso8601(&normalized)
    } else {
        usage::parse_iso8601(trimmed)
    }
}

/// Extracts the first workspace filesystem path from a JSON array of URIs,
/// e.g. `["file:///Users/ben/git/personal/claudmagi"]`.
fn workspace_path(uris_json: &str) -> Option<String> {
    let uris: Vec<String> = serde_json::from_str(uris_json).ok()?;
    let uri = uris.into_iter().find(|u| !u.trim().is_empty())?;
    let stripped = uri.strip_prefix("file://").unwrap_or(&uri);
    Some(percent_decode(stripped))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn phase_of(row: &RawRow, has_running_subagent: bool) -> Phase {
    let status = row.status.trim();
    if status.contains("WAITING") {
        return Phase::NeedsUser;
    }
    if status == "CASCADE_RUN_STATUS_RUNNING" || row.not_fully_idle != 0 || has_running_subagent {
        return Phase::Working;
    }
    Phase::Idle
}

fn label_of(row: &RawRow, cwd: &str) -> String {
    let title = row.title.trim();
    if !title.is_empty() {
        return title.to_string();
    }
    let preview = row.preview.trim();
    if !preview.is_empty() {
        let short: String = preview.chars().take(48).collect();
        return short;
    }
    Path::new(cwd)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| row.conversation_id.chars().take(8).collect())
}

/// Converts the JSON array returned by `sqlite3 -json` into `SessionInfo`s.
/// `now` is unix seconds, so the recency filter can be tested deterministically.
pub fn parse(json: &str, now: u64) -> Vec<SessionInfo> {
    let trimmed = json.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(rows) = serde_json::from_str::<Vec<RawRow>>(trimmed) else { return Vec::new() };

    let mut children: HashMap<String, Vec<SubagentInfo>> = HashMap::new();
    for row in &rows {
        if row.killed != 0 {
            continue;
        }
        if row.nesting_depth <= 0 && row.parent_conversation_id.trim().is_empty() {
            continue;
        }
        let parent = row.parent_conversation_id.trim();
        if parent.is_empty() {
            continue;
        }
        let running = row.status.trim() == "CASCADE_RUN_STATUS_RUNNING";
        let updated_s = parse_time(&row.last_modified_time).unwrap_or(0);
        let started_s = parse_time(&row.last_user_input_time).unwrap_or(updated_s);
        if !running && now.saturating_sub(updated_s) > SUBAGENT_LINGER.as_secs() {
            continue;
        }
        let agent_type = if row.agent_name.trim().is_empty() {
            "agent".to_string()
        } else {
            row.agent_name.trim().to_string()
        };
        let description = if !row.title.trim().is_empty() {
            row.title.trim().to_string()
        } else {
            row.preview.trim().to_string()
        };
        children.entry(parent.to_string()).or_default().push(SubagentInfo {
            agent_id: row.conversation_id.clone(),
            agent_type,
            description,
            running,
            started_at: started_s * 1000,
            updated_at: updated_s * 1000,
        });
    }
    for subs in children.values_mut() {
        subs.sort_by_key(|s| (s.started_at, s.agent_id.clone()));
    }

    let mut out = Vec::new();
    for row in &rows {
        if row.killed != 0 || row.archived != 0 {
            continue;
        }
        if row.nesting_depth > 0 || !row.parent_conversation_id.trim().is_empty() {
            continue;
        }
        let subs = children.remove(&row.conversation_id).unwrap_or_default();
        let has_running_sub = subs.iter().any(|s| s.running);
        let phase = phase_of(row, has_running_sub);

        let last_s = parse_time(&row.last_modified_time).unwrap_or(0);
        if phase == Phase::Idle && now.saturating_sub(last_s) > RECENT.as_secs() {
            continue;
        }
        let started_s = parse_time(&row.last_user_input_time).unwrap_or(last_s);
        let cwd = workspace_path(&row.workspace_uris).unwrap_or_else(|| "antigravity".into());
        let seat = crate::host::Seat {
            host: "antigravity",
            handle: row.conversation_id.clone(),
            window: None,
            focus_url: None,
        };
        let group = crate::host::group_key(&seat);
        let mut info = SessionInfo {
            pid: 0,
            session_id: row.conversation_id.clone(),
            cwd: cwd.clone(),
            name: label_of(row, &cwd),
            name_chosen: true,
            status: "idle".into(),
            waiting_for: None,
            state: None,
            tempo: None,
            started_at: started_s * 1000,
            tty: None,
            seat: Some(seat),
            synthetic: false,
            subagents: subs,
            group,
            prs: Vec::new(),
            ticket: None,
            prs_unanswered: Vec::new(),
            artifacts: Vec::new(),
            context_since: 0,
            job: None,
            parked_job: None,
        };
        info.set_phase(phase);
        out.push(info);
    }
    out.sort_by_key(|s| (s.started_at, s.session_id.clone()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_top_level_and_subagent_conversations() {
        let now = usage::parse_iso8601("2026-12-03T16:00:00Z").unwrap();
        let json = r#"[
            {
                "conversation_id": "parent-1",
                "title": "NSH And NSH-Metro Migration",
                "preview": "",
                "workspace_uris": "[\"file:///Users/ben/git/personal/claudmagi\"]",
                "status": "CASCADE_RUN_STATUS_RUNNING",
                "not_fully_idle": 1,
                "killed": 0,
                "nesting_depth": 0,
                "parent_conversation_id": "",
                "agent_name": "",
                "last_modified_time": "2026-12-03 15:59:30.123+00:00",
                "last_user_input_time": "2026-12-03 15:18:48+00:00",
                "archived": 0
            },
            {
                "conversation_id": "child-1",
                "title": "",
                "preview": "Running QA",
                "workspace_uris": "[\"file:///Users/ben/git/personal/claudmagi\"]",
                "status": "CASCADE_RUN_STATUS_RUNNING",
                "not_fully_idle": 1,
                "killed": 0,
                "nesting_depth": 1,
                "parent_conversation_id": "parent-1",
                "agent_name": "playtest-qa",
                "last_modified_time": "2026-12-03 15:59:45+00:00",
                "last_user_input_time": "2026-12-03 15:55:00+00:00",
                "archived": 0
            },
            {
                "conversation_id": "archived-1",
                "title": "Old archived",
                "preview": "",
                "workspace_uris": "[\"file:///Users/ben/git/personal/old\"]",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "not_fully_idle": 0,
                "killed": 0,
                "nesting_depth": 0,
                "parent_conversation_id": "",
                "agent_name": "",
                "last_modified_time": "2026-12-03 15:50:00+00:00",
                "last_user_input_time": "2026-12-03 15:50:00+00:00",
                "archived": 1
            },
            {
                "conversation_id": "stale-1",
                "title": "Too old",
                "preview": "",
                "workspace_uris": "[\"file:///Users/ben/git/personal/stale\"]",
                "status": "CASCADE_RUN_STATUS_IDLE",
                "not_fully_idle": 0,
                "killed": 0,
                "nesting_depth": 0,
                "parent_conversation_id": "",
                "agent_name": "",
                "last_modified_time": "2026-12-01 00:00:00+00:00",
                "last_user_input_time": "2026-12-01 00:00:00+00:00",
                "archived": 0
            }
        ]"#;

        let list = parse(json, now);
        assert_eq!(list.len(), 1);
        let s = &list[0];
        assert_eq!(s.session_id, "parent-1");
        assert_eq!(s.cwd, "/Users/ben/git/personal/claudmagi");
        assert_eq!(s.name, "NSH And NSH-Metro Migration");
        assert_eq!(s.phase(), Phase::Working);
        assert_eq!(s.seat.as_ref().map(|seat| seat.host), Some("antigravity"));
        assert_eq!(s.subagents.len(), 1);
        assert_eq!(s.subagents[0].agent_type, "playtest-qa");
        assert!(s.subagents[0].running);
    }

    #[test]
    fn decodes_percent_encoded_workspace_uris() {
        let p = workspace_path(r#"["file:///Users/ben/My%20Projects/app"]"#);
        assert_eq!(p.as_deref(), Some("/Users/ben/My Projects/app"));
    }
}
