//! The Linear issue a session is working on (#57).
//!
//! Sessions here are named after their ticket (`PJM-1953`), which is the
//! strongest signal there is — the user typed it. It is not sufficient on its
//! own, though: `YOSHI-60` has the shape of an issue key without being one. So
//! a name-derived key is only believed when something else repeats it, either
//! a `linear.app` link in the transcript or the ticket tag GitHub PR titles
//! carry. Sessions named something else fall back to those two sources.
//!
//! Status is fetched on a worker thread, like the PR side and for the same
//! reason (#64): it must not sit inside the session poll.
//!
//! Status comes from `orca linear issue <KEY> --json`, which works whenever
//! the Orca app is running — unlike `warpctrl` in #43, this one has a
//! documented way to turn it on. With Orca closed the CLI answers
//! `runtime_unavailable` and the node falls back to showing just the key, so
//! the board degrades instead of breaking. Failures are cached for longer than
//! hits so a closed Orca is not re-asked every second. (#58)

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::pr::tail;

/// How much of a transcript's tail is searched, matching the PR scan.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;
/// How long a fetched issue stays fresh.
pub const TTL: Duration = Duration::from_secs(60);
/// How long a failure sticks. Orca is usually closed rather than briefly
/// unhappy, and retrying every minute per ticket would be pure noise.
pub const MISS_TTL: Duration = Duration::from_secs(5 * 60);
/// How long the worker idles when everything is fresh.
const IDLE: Duration = Duration::from_millis(500);

/// Linear's canonical workflow state types, which every custom status maps on
/// to. Names and colours are per team; the type is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// `triage` and `backlog`: not picked up.
    Backlog,
    /// `unstarted`: ready for someone.
    Todo,
    /// `started`: in progress.
    Started,
    /// `completed`.
    Done,
    /// `canceled` and `duplicate`.
    Cancelled,
}

impl Status {
    pub const ALL: [Status; 5] = [Status::Backlog, Status::Todo, Status::Started, Status::Done, Status::Cancelled];

    pub fn from_type(t: &str) -> Option<Status> {
        Some(match t {
            "triage" | "backlog" => Status::Backlog,
            "unstarted" => Status::Todo,
            "started" => Status::Started,
            "completed" => Status::Done,
            "canceled" | "duplicate" => Status::Cancelled,
            _ => return None,
        })
    }

    /// Whether the work has not begun. `triage` and `backlog` are both
    /// [`Status::Backlog`] here and `unstarted` is [`Status::Todo`], so this
    /// is Linear's whole "before someone picks it up" in one word (#264).
    pub fn not_started(self) -> bool {
        matches!(self, Status::Backlog | Status::Todo)
    }

    pub fn short(self) -> &'static str {
        match self {
            Status::Backlog => "BACKLOG",
            Status::Todo => "TODO",
            Status::Started => "DOING",
            Status::Done => "DONE",
            Status::Cancelled => "CANCELLED",
        }
    }

    /// Single letter for the test panel's state row.
    pub fn letter(self) -> &'static str {
        match self {
            Status::Backlog => "B",
            Status::Todo => "T",
            Status::Started => "S",
            Status::Done => "D",
            Status::Cancelled => "C",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    /// `PJM-1953`.
    pub key: String,
    /// The Linear workspace slug, when one has been seen in a link.
    pub workspace: Option<String>,
    /// Filled in once Orca answers; `None` while it is closed.
    pub status: Option<Status>,
    /// The team's own name for the status, e.g. `🔨진행 중`.
    pub state_name: String,
    pub title: String,
    /// Linear's own URL for the issue, which beats one built from a slug.
    pub canonical_url: Option<String>,
}

impl Ticket {
    pub fn label(&self) -> String {
        self.key.clone()
    }

    /// The web URL: Linear's own when known, else one built from a slug seen
    /// in the transcript.
    pub fn url(&self) -> Option<String> {
        self.canonical_url
            .clone()
            .or_else(|| self.workspace.as_ref().map(|w| format!("https://linear.app/{w}/issue/{}", self.key)))
    }

    /// The workspace slug, preferring the one inside Linear's own URL.
    fn slug(&self) -> Option<String> {
        let from_url = self
            .canonical_url
            .as_deref()
            .and_then(|u| u.strip_prefix("https://linear.app/"))
            .and_then(|rest| rest.split('/').next())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        from_url.or_else(|| self.workspace.clone())
    }

    /// Deep link into the desktop app. macOS routes the `linear` scheme to
    /// Linear.app, which registers it at runtime rather than in its
    /// Info.plist. The canonical URL's trailing title slug is dropped: the
    /// key alone resolves, and the slug carries non-ASCII (#60).
    pub fn app_url(&self) -> Option<String> {
        Some(format!("linear://{}/issue/{}", self.slug()?, self.key))
    }

    pub fn new(key: String, workspace: Option<String>) -> Self {
        Self { key, workspace, status: None, state_name: String::new(), title: String::new(), canonical_url: None }
    }

    pub fn synthetic(seq: u32, status: Option<Status>) -> Self {
        let key = format!("PJM-{}", 1900 + seq);
        Self {
            state_name: status.map(|s| s.short().to_string()).unwrap_or_default(),
            title: format!("synthetic issue {key}"),
            status,
            canonical_url: None,
            workspace: None,
            key,
        }
    }
}

/// How many keys go in one Linear request. The board shows a dozen or so
/// tickets; this is the ceiling, not the expectation, and what will not fit
/// is asked for on the next turn of the worker.
const MAX_BATCH: usize = 40;

/// The issues for `keys`, in the order asked, each `None` where nothing
/// could be found (#271).
///
/// **Linear first, when the board has a key of its own** (#241): the ticket
/// is Linear's to say and asking it does not depend on whether the Orca app
/// happens to be open. Orca is what is left when there is no key, and what
/// is fallen back to when the request fails — a board that says nothing
/// about a ticket is worse than one asking a second time (#58).
pub fn fetch_many(keys: &[String]) -> Vec<(String, Option<Ticket>)> {
    if crate::inbox::read_key().is_some() {
        if let Some(found) = from_linear(keys) {
            return found;
        }
    }
    keys.iter().map(|k| (k.clone(), fetch(k))).collect()
}

/// The one request: every key's **number**, narrowed to the teams they
/// name. `None` when Linear could not be asked or would not answer.
///
/// Not one aliased `issue(id:)` per key, which is the obvious shape and the
/// wrong one: the board asks about things that only look like keys
/// (`key_shaped` is loose on purpose, and `YOSHI-60` is the example the
/// code keeps), and one alias answering `Entity not found` takes the whole
/// query down with it — `data` comes back null and **every** ticket on the
/// board empties. A filter simply does not return what is not there.
fn from_linear(keys: &[String]) -> Option<Vec<(String, Option<Ticket>)>> {
    let asked: Vec<&String> = keys.iter().take(MAX_BATCH).collect();
    let body = linear_query(&asked)?;
    let answer = crate::inbox::ask(&body).ok()?;
    let found = parse_linear(&answer)?;
    Some(match_back(keys, &found))
}

/// Puts the answers back against the keys that were asked for, in that
/// order. A key nothing came back for is `None` — **not** whichever issue
/// shares its number: the filter asks by number across the teams named, so
/// `COOKI-60` and `DATA-60` come back when the board asked about
/// `YOSHI-60`, and the key is the only thing that tells them apart.
fn match_back(keys: &[String], found: &[Ticket]) -> Vec<(String, Option<Ticket>)> {
    keys.iter().map(|k| (k.clone(), found.iter().find(|t| t.key == *k).cloned())).collect()
}

/// The GraphQL body for `keys`, or `None` when none of them is shaped like
/// an issue key at all.
fn linear_query(keys: &[&String]) -> Option<String> {
    let mut numbers: Vec<u64> = Vec::new();
    let mut teams: Vec<&str> = Vec::new();
    for key in keys {
        let Some((team, number)) = key.split_once('-') else { continue };
        let Ok(number) = number.parse::<u64>() else { continue };
        if !numbers.contains(&number) {
            numbers.push(number);
        }
        if !teams.contains(&team) {
            teams.push(team);
        }
    }
    if numbers.is_empty() {
        return None;
    }
    let numbers = numbers.iter().map(u64::to_string).collect::<Vec<_>>().join(", ");
    let teams = teams.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ");
    let query = format!(
        "query {{ issues(first: 250, filter: {{ number: {{ in: [{numbers}] }}, team: {{ key: {{ in: [{teams}] }} }} }}) \
{{ nodes {{ identifier title url state {{ name type }} }} }} }}"
    );
    Some(serde_json::json!({ "query": query }).to_string())
}

/// The tickets in a Linear answer. `None` when the body is not one — a
/// GraphQL error arrives with HTTP 200, so the body is the only thing that
/// says whether the answer is any good (#241).
fn parse_linear(body: &str) -> Option<Vec<Ticket>> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if v.get("errors").is_some_and(|e| !e.as_array().is_none_or(|a| a.is_empty())) {
        return None;
    }
    let nodes = v.get("data")?.get("issues")?.get("nodes")?.as_array()?;
    Some(
        nodes
            .iter()
            .filter_map(|n| {
                let text = |v: Option<&serde_json::Value>, k: &str| {
                    v.and_then(|v| v.get(k)).and_then(|s| s.as_str()).unwrap_or_default().to_string()
                };
                let key = text(Some(n), "identifier");
                if key.is_empty() {
                    return None;
                }
                let state = n.get("state");
                Some(Ticket {
                    key,
                    workspace: None,
                    status: state.and_then(|s| s.get("type")).and_then(|t| t.as_str()).and_then(Status::from_type),
                    state_name: text(state, "name"),
                    title: text(Some(n), "title"),
                    canonical_url: n.get("url").and_then(|u| u.as_str()).map(|s| s.to_string()),
                })
            })
            .collect(),
    )
}

/// Asks Orca for one issue. `None` when Orca is closed, the CLI is missing, or
/// the key does not resolve — all of which just mean "no status on the node".
pub fn fetch(key: &str) -> Option<Ticket> {
    let out = Command::new("orca").args(["linear", "issue", key, "--json"]).output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    if v.get("ok").and_then(|o| o.as_bool()) != Some(true) {
        return None;
    }
    let issue = v.get("result")?.get("issue")?;
    let state = issue.get("state");
    let text = |v: Option<&serde_json::Value>, k: &str| {
        v.and_then(|v| v.get(k)).and_then(|s| s.as_str()).unwrap_or_default().to_string()
    };
    Some(Ticket {
        key: text(Some(issue), "identifier"),
        workspace: None,
        status: state.and_then(|s| s.get("type")).and_then(|t| t.as_str()).and_then(Status::from_type),
        state_name: text(state, "name"),
        title: text(Some(issue), "title"),
        canonical_url: issue.get("url").and_then(|u| u.as_str()).map(|s| s.to_string()),
    })
}

/// `ABC-123` shape, uppercased. Deliberately loose: it says the string could
/// be an issue key, not that it is one.
pub fn key_shaped(name: &str) -> Option<String> {
    let up = name.trim().to_ascii_uppercase();
    let (team, number) = up.split_once('-')?;
    let team_ok = (2..=10).contains(&team.len())
        && team.starts_with(|c: char| c.is_ascii_alphabetic())
        && team.chars().all(|c| c.is_ascii_alphanumeric());
    let number_ok = !number.is_empty() && number.chars().all(|c| c.is_ascii_digit());
    (team_ok && number_ok).then_some(up)
}

/// Issue keys tagged in a PR title, e.g. `💄 [YO] [PJM-1953] 드롭다운`. This is
/// shape only, so it also returns things like `UTF-8`; `choose` is what
/// decides which of them is a real ticket.
pub fn keys_in(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == '-' {
            let dash = i;
            i += 1;
            let digits = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i > digits {
                let word: String = bytes[start..i].iter().collect();
                // A key never runs straight into more letters (`utf-8mode`).
                let clean = i >= bytes.len() || !bytes[i].is_ascii_alphanumeric();
                if clean {
                    if let Some(k) = key_shaped(&word) {
                        out.push(k);
                    }
                }
                continue;
            }
            i = dash + 1;
        }
    }
    out
}

/// Every `linear.app/<workspace>/issue/<KEY>` in the transcript's tail, newest
/// last, with the workspace slugs they came from.
pub fn scan_transcript(path: &Path, since: u64) -> (Vec<String>, Vec<String>) {
    let Some(text) = tail(path, TAIL_BYTES) else { return (Vec::new(), Vec::new()) };
    const NEEDLE: &str = "linear.app/";
    let (mut keys, mut spaces) = (Vec::new(), Vec::new());
    // Line by line, so each link can be dated: an issue the tab worked on
    // before it turned to something new is not this work's (#74).
    for line in text.lines() {
        if !line.contains(NEEDLE) || !crate::pr::in_context(line, since) {
            continue;
        }
        // And said by the session rather than handed to it: the instructions
        // a repo loads into every session, and the blob of the request they
        // were loaded in, are not this session's work (#152).
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if !crate::pr::spoken(&v) {
            continue;
        }
        let mut from = 0;
        while let Some(i) = line[from..].find(NEEDLE) {
            let at = from + i + NEEDLE.len();
            from = at;
            let rest = &line[at..];
            let Some((workspace, tail_of)) = rest.split_once("/issue/") else { continue };
            if workspace.is_empty() || workspace.contains('/') || workspace.len() > 60 {
                continue;
            }
            let word: String = tail_of.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
            if let Some(k) = key_shaped(&word) {
                keys.push(k);
                spaces.push(workspace.to_string());
            }
        }
    }
    (keys, spaces)
}

/// Picks the issue for a session. The name wins when it is believable — the
/// transcript or the PR title repeats it, or its team prefix is one the board
/// has seen in a real Linear link. Otherwise the tag in a PR title. `teams` is
/// what keeps `YOSHI-60` from passing for a ticket while `PJM-1924` goes
/// through untouched.
///
/// The key may be **inside** the name rather than the whole of it (#234): a
/// session nobody named goes by the title Claude shows for it (#222), which
/// is a sentence — `DEV-6328 하위 티켓 DRAFT PR`. Reading only a whole-key
/// name threw that away and left the board showing whatever ticket the
/// session's pull request happened to be tagged with, which is the work it
/// did rather than the work it is on.
///
/// A key the transcript merely linked is never enough on its own (#65).
/// Reading about a ticket is not working on it: a session that printed a list
/// of other people's issues would otherwise adopt the last one it saw.
/// `linked` only ever corroborates a name.
pub fn choose(name: &str, pr_titles: &[String], linked: &[String], teams: &HashSet<String>) -> Option<String> {
    let from_title: Vec<String> = pr_titles.iter().flat_map(|t| keys_in(t)).collect();
    let known = |key: &str| key.split_once('-').is_some_and(|(team, _)| teams.contains(team));
    // The whole name first, then the keys it carries, in the order it says
    // them: a name that is a key is the plainest claim there is.
    for named in key_shaped(name).into_iter().chain(keys_in(name)) {
        if linked.contains(&named) || from_title.contains(&named) || known(&named) {
            return Some(named);
        }
    }
    from_title.iter().find(|k| teams.is_empty() || known(k)).cloned()
}

/// The team half of an issue key.
fn team_of(key: &str) -> Option<String> {
    key.split_once('-').map(|(t, _)| t.to_string())
}

/// The shared half of the tracker, so a worker thread can fill it (#64).
#[derive(Default)]
struct Shared {
    wanted: Mutex<Vec<String>>,
    seen: Mutex<HashMap<String, (Option<Ticket>, Instant)>>,
}

impl Shared {
    /// Every key that wants asking, never-answered first. One worker only
    /// here, so nothing else can take them while it holds them — and since
    /// Linear answers for a whole batch in one request (#271), taking them
    /// one at a time would be a request each.
    fn due(&self) -> Vec<String> {
        let (Ok(wanted), Ok(seen)) = (self.wanted.lock(), self.seen.lock()) else { return Vec::new() };
        let now = Instant::now();
        let stale = |key: &String| {
            seen.get(key).is_some_and(|(hit, at)| {
                let ttl = if hit.is_some() { TTL } else { MISS_TTL };
                now.duration_since(*at) >= ttl
            })
        };
        let unasked = wanted.iter().filter(|k| !seen.contains_key(*k));
        let aged = wanted.iter().filter(|k| stale(k));
        let mut out: Vec<String> = Vec::new();
        for key in unasked.chain(aged) {
            if !out.contains(key) {
                out.push(key.clone());
            }
        }
        out
    }

    fn store(&self, key: String, issue: Option<Ticket>) {
        if let Ok(mut seen) = self.seen.lock() {
            seen.insert(key, (issue, Instant::now()));
        }
    }
}

/// Per-session issue resolution, rescanned only when a transcript grows.
#[derive(Default)]
pub struct Tracker {
    /// session id → (transcript size when scanned, keys, workspace).
    seen: Mutex<HashMap<String, (u64, u64, Vec<String>, Option<String>)>>,
    /// The workspace slug seen most often, shared by every session.
    workspace: Mutex<HashMap<String, usize>>,
    /// Team prefixes that have appeared in a real `linear.app` link, pooled
    /// across sessions — the board's answer to "is this a Linear team?".
    teams: Mutex<HashSet<String>>,
    shared: Arc<Shared>,
    /// Fetch inline instead of on the worker, for the one-shot diagnostics.
    pub eager: bool,
    started: Mutex<bool>,
}

impl Tracker {
    /// Reads a transcript once, pooling its workspace slugs and team prefixes.
    /// Every session is scanned before any is judged, so the answer does not
    /// depend on which session the snapshot happened to reach first.
    pub fn scan(&self, session_id: &str, transcript: Option<&Path>, since: u64) {
        let Some(path) = transcript else { return };
        let size = std::fs::metadata(path).ok().map(|m| m.len()).unwrap_or(0);
        // A rename is a new answer even when the file has not grown (#74).
        let fresh = self
            .seen
            .lock()
            .is_ok_and(|m| m.get(session_id).is_some_and(|(seen, from, ..)| *seen == size && *from == since));
        if fresh {
            return;
        }
        let (keys, spaces) = scan_transcript(path, since);
        if let Ok(mut tally) = self.workspace.lock() {
            for w in &spaces {
                *tally.entry(w.clone()).or_insert(0) += 1;
            }
        }
        if let Ok(mut teams) = self.teams.lock() {
            teams.extend(keys.iter().filter_map(|k| team_of(k)));
        }
        if let Ok(mut m) = self.seen.lock() {
            m.insert(session_id.to_string(), (size, since, keys, spaces.last().cloned()));
        }
    }

    /// The issue key for a session, from what `scan` has pooled so far.
    pub fn key_for(&self, session_id: &str, name: &str, pr_titles: &[String]) -> Option<String> {
        let linked = self
            .seen
            .lock()
            .ok()
            .and_then(|m| m.get(session_id).map(|(_, _, keys, _)| keys.clone()))
            .unwrap_or_default();
        let teams = self.teams.lock().map(|t| t.clone()).unwrap_or_default();
        choose(name, pr_titles, &linked, &teams)
    }

    /// The issue with whatever status the worker has managed to fetch.
    pub fn pick(&self, session_id: &str, name: &str, pr_titles: &[String]) -> Option<Ticket> {
        let key = self.key_for(session_id, name, pr_titles)?;
        let workspace = self.workspace();
        let cached = self.shared.seen.lock().ok().and_then(|m| m.get(&key).and_then(|(hit, _)| hit.clone()));
        Some(match cached {
            Some(mut issue) => {
                issue.workspace = workspace;
                issue
            }
            None => Ticket::new(key, workspace),
        })
    }

    /// Declares the issue keys the board is showing (#64).
    pub fn want(&self, keys: Vec<String>) {
        if let Ok(mut wanted) = self.shared.wanted.lock() {
            *wanted = keys;
        }
        if self.eager {
            loop {
                let due = self.shared.due();
                if due.is_empty() {
                    return;
                }
                for (key, got) in fetch_many(&due) {
                    self.shared.store(key, got);
                }
            }
        }
        self.start_worker();
    }

    fn start_worker(&self) {
        let Ok(mut started) = self.started.lock() else { return };
        if *started {
            return;
        }
        *started = true;
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            loop {
                let due = shared.due();
                if due.is_empty() {
                    std::thread::sleep(IDLE);
                    continue;
                }
                for (key, got) in fetch_many(&due) {
                    shared.store(key, got);
                }
            }
        });
    }

    /// The most-seen workspace slug. Example text in skills and docs mentions
    /// other workspaces, so the popular one wins rather than the first.
    pub fn workspace(&self) -> Option<String> {
        let tally = self.workspace.lock().ok()?;
        tally.iter().max_by_key(|(_, n)| **n).map(|(w, _)| w.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|k| k.to_string()).collect()
    }

    fn answer(rows: &str) -> String {
        format!("{{\"data\":{{\"issues\":{{\"nodes\":[{rows}]}}}}}}")
    }

    fn row(key: &str, state: &str, kind: &str, title: &str) -> String {
        format!(
            "{{\"identifier\":\"{key}\",\"title\":\"{title}\",\
\"url\":\"https://linear.app/cookieplace/issue/{key}/t\",\
\"state\":{{\"name\":\"{state}\",\"type\":\"{kind}\"}}}}"
        )
    }

    /// One request for the whole board, asked by **number and team** (#271).
    ///
    /// Never one aliased `issue(id:)` per key: the board asks about things
    /// that only look like keys, and one alias answering `Entity not found`
    /// empties every ticket on the board. A filter leaves out what is not
    /// there.
    #[test]
    fn the_whole_board_s_tickets_are_asked_for_at_once() {
        let asked = keys(&["DEV-6508", "PJM-3341", "DEV-6519", "YOSHI-60"]);
        let body = linear_query(&asked.iter().collect::<Vec<_>>()).expect("a query");
        for wanted in ["issues(", "number:", "6508", "3341", "6519", "60", "identifier", "title"] {
            assert!(body.contains(wanted), "{wanted} missing from {body}");
        }
        // The teams stand inside the team clause, which is what keeps the
        // answer down to the ones the board asked about.
        assert!(
            body.contains(r#"team: { key: { in: [\"DEV\", \"PJM\", \"YOSHI\"] } }"#),
            "the teams are not narrowing anything: {body}"
        );
        assert!(!body.contains("issue(id:"), "an alias per key is the shape that breaks: {body}");
        assert_eq!(body.matches("6508").count(), 1, "a number is asked for once");
        assert!(linear_query(&[]).is_none(), "nothing to ask about");
        assert!(linear_query(&[&"NOTAKEY".to_string()]).is_none(), "and nothing key-shaped either");
    }

    /// The answer goes back against the key that was asked for. A number
    /// another team also uses is **not** that key's ticket.
    #[test]
    fn an_answer_belongs_to_the_key_that_asked_for_it() {
        let found = parse_linear(&answer(&[
            row("DEV-6508", "In Progress", "started", "the real one"),
            row("COOKI-60", "Backlog", "backlog", "somebody else's sixty"),
            row("DATA-60", "Todo", "unstarted", "and another"),
        ]
        .join(",")))
        .expect("a good answer");
        let got = match_back(&keys(&["DEV-6508", "YOSHI-60"]), &found);
        assert_eq!(got[0].0, "DEV-6508");
        let ticket = got[0].1.as_ref().expect("the one that was asked about");
        assert_eq!(ticket.title, "the real one");
        assert_eq!(ticket.status, Some(Status::Started));
        assert_eq!(ticket.state_name, "In Progress");
        assert_eq!(ticket.app_url().as_deref(), Some("linear://cookieplace/issue/DEV-6508"));
        assert_eq!(got[1], ("YOSHI-60".into(), None), "two issues share its number and neither is it");
    }

    /// The worker takes **every** key that wants asking, not one (#271):
    /// Linear answers for a whole batch in one request, so taking them one
    /// at a time would be a request each. Never-answered first — a ticket
    /// the board has nothing at all for is one it is quietly lying about —
    /// and no key twice, however often the board named it.
    #[test]
    fn the_worker_takes_every_key_that_wants_asking() {
        let shared = Shared::default();
        *shared.wanted.lock().unwrap() = keys(&["DEV-1", "PJM-2", "DEV-1", "DEV-3"]);
        assert_eq!(shared.due(), keys(&["DEV-1", "PJM-2", "DEV-3"]), "each one once");

        shared.store("PJM-2".into(), None);
        shared.store("DEV-3".into(), Some(Ticket::new("DEV-3".into(), None)));
        assert_eq!(shared.due(), keys(&["DEV-1"]), "what has an answer is left alone until it ages");

        shared.store("DEV-1".into(), Some(Ticket::new("DEV-1".into(), None)));
        assert!(shared.due().is_empty(), "nothing to ask about");
    }

    /// A GraphQL error arrives with HTTP 200, and an unreadable answer must
    /// not pass for an empty board: `None` is what sends the caller to Orca
    /// (#58) instead of emptying every tile.
    #[test]
    fn a_broken_answer_is_not_an_empty_one() {
        assert!(parse_linear("{\"data\":null,\"errors\":[{\"message\":\"Entity not found: Issue\"}]}").is_none());
        // Linear answers partly, and says so. Half a board is not an
        // answer: Orca gets asked instead (#58).
        let partial = format!("{{\"data\":{{\"issues\":{{\"nodes\":[{}]}}}},\"errors\":[{{\"message\":\"nope\"}}]}}", row("DEV-1", "Todo", "unstarted", "t"));
        assert!(parse_linear(&partial).is_none(), "an answer with errors in it is not one");
        assert!(parse_linear("not json").is_none());
        assert!(parse_linear("{\"data\":{}}").is_none());
        assert_eq!(parse_linear(&answer("")).map(|t| t.len()), Some(0), "an empty list is an answer");
    }

    /// The same rule as the pull request side (#152): what a repo loads into
    /// every session is not that session's work. A memory index linking an
    /// issue would otherwise corroborate that key for every session in the
    /// repo.
    #[test]
    fn an_issue_linked_in_the_instructions_is_not_the_session_s() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let line = |kind: &str, key: &str| {
            let text =
                serde_json::to_string(&format!("see https://linear.app/cookieplace/issue/{key}/some-slug")).unwrap();
            format!(r#"{{"type":"{kind}","message":{{"role":"user","content":[{{"type":"text","text":{text}}}]}}}}"#)
        };
        let dir = std::env::temp_dir().join(format!("claudmagi-ticket-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}.jsonl", NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&path, [line("api-request-blob", "PJM-1544"), line("assistant", "PJM-2654")].join("\n"))
            .unwrap();
        let (keys, spaces) = scan_transcript(&path, 0);
        let _ = std::fs::remove_file(&path);
        assert_eq!(keys, ["PJM-2654"], "the request blob handed the session somebody else's issue");
        assert_eq!(spaces, ["cookieplace"]);
    }

    #[test]
    fn the_app_link_drops_the_title_slug() {
        let mut t = Ticket::new("PJM-1953".into(), Some("fallback".into()));
        t.canonical_url = Some("https://linear.app/cookieplace/issue/PJM-1953/combobox-list".into());
        assert_eq!(t.app_url().as_deref(), Some("linear://cookieplace/issue/PJM-1953"));
        assert_eq!(t.url().as_deref(), Some("https://linear.app/cookieplace/issue/PJM-1953/combobox-list"));

        // Orca closed: the slug seen in the transcript still builds a link.
        let bare = Ticket::new("PJM-1953".into(), Some("cookieplace".into()));
        assert_eq!(bare.app_url().as_deref(), Some("linear://cookieplace/issue/PJM-1953"));
        assert_eq!(Ticket::new("PJM-1".into(), None).app_url(), None, "no workspace, no link");
    }

    #[test]
    fn issue_keys_need_a_team_and_a_number() {
        assert_eq!(key_shaped("PJM-1953").as_deref(), Some("PJM-1953"));
        assert_eq!(key_shaped("pjm-1953").as_deref(), Some("PJM-1953"), "session names arrive lowercased");
        assert_eq!(key_shaped("YOSHI-60").as_deref(), Some("YOSHI-60"), "shape alone cannot rule this out");
        assert_eq!(key_shaped("YOSHI-DARK"), None);
        assert_eq!(key_shaped("claudmagi-f6"), None);
        assert_eq!(key_shaped("A-1"), None, "one-letter teams are not a thing");
        assert_eq!(key_shaped("PJM1953"), None);
    }

    #[test]
    fn titles_give_up_their_tags() {
        assert_eq!(keys_in("💄 [YO] [PJM-1953] 공통 드롭다운"), vec!["PJM-1953"]);
        assert_eq!(keys_in("🐛 [YO][NATIVE] [PJM-1974] 웹뷰"), vec!["PJM-1974"]);
        assert!(keys_in("nothing to see").is_empty());
        assert_eq!(keys_in("utf-8 and x-1"), vec!["UTF-8"], "shape only: one-letter teams are out, UTF is not");
    }

    #[test]
    fn a_named_session_needs_corroboration() {
        let none = HashSet::new();
        let known: HashSet<String> = ["PJM".to_string(), "DEV".to_string()].into_iter().collect();
        // The name is right and the PR title repeats it.
        assert_eq!(choose("PJM-1974", &["🐛 [YO] [PJM-1974] 웹뷰".into()], &[], &none).as_deref(), Some("PJM-1974"));
        // The name is right and the transcript linked it.
        assert_eq!(choose("pjm-1953", &[], &["PJM-1953".into()], &none).as_deref(), Some("PJM-1953"));
        // Neither, but PJM is a team the board has seen: believe the name
        // rather than some other ticket the session merely read about.
        assert_eq!(
            choose("PJM-1924", &[], &["DEV-5066".into()], &known).as_deref(),
            Some("PJM-1924"),
            "a known team vouches for the name"
        );
        // Key-shaped, unknown team, nothing backs it up.
        assert_eq!(choose("YOSHI-60", &["🐛 [YO] 비-GraphQL 분리".into()], &[], &known), None);
        // Not key-shaped at all: fall back to the PR's tag.
        assert_eq!(choose("yoshi-f2", &["✨ [YO] [PJM-1991] 실물 확인".into()], &[], &known).as_deref(), Some("PJM-1991"));
        // A title tag whose team is unknown is not preferred over nothing.
        assert_eq!(choose("scratch", &["bump utf-8 handling".into()], &[], &known), None);
        // Nothing anywhere.
        assert_eq!(choose("claudmagi-f6", &[], &[], &known), None);
        // Read about, not worked on: a session that merely linked other
        // people's tickets adopts none of them (#65).
        assert_eq!(choose("scratch", &[], &["PJM-1284".into(), "DEV-5108".into()], &known), None);

        // The name carries the key inside a sentence, which is what a name
        // looks like once a session goes by Claude's own title (#222, #234).
        // It beats the tag on a pull request the session has already landed.
        assert_eq!(
            choose("DEV-6328 하위 티켓 DRAFT PR", &["♻️ [YO] [DEV-6172] 포인트 충전".into()], &[], &known).as_deref(),
            Some("DEV-6328"),
            "what the session says it is on beats what it has shipped"
        );
        // The first key the name says is the one it is on.
        assert_eq!(
            choose("PJM-3262 와 PJM-3263 묶기", &[], &[], &known).as_deref(),
            Some("PJM-3262"),
            "the name's own order decides"
        );
        // A sentence with nothing key-shaped in it still falls through to
        // the pull request's tag.
        assert_eq!(
            choose("연말결산 워크트리 브랜치", &["✨ [YO] [PJM-1991] 실물 확인".into()], &[], &known).as_deref(),
            Some("PJM-1991")
        );
        // And a key-shaped word inside a sentence is no more believable than
        // one standing alone: an unknown team with nothing behind it is out.
        assert_eq!(choose("rebuilt the utf-8 path in yoshi-60", &[], &[], &known), None);
    }
}
