//! Where session facts come from. `ClaudeSource` reads the real registry
//! that Claude Code maintains (plus each session's subagent transcripts);
//! `FakeSource` is an in-memory list the test tools edit. The board only
//! ever sees `SessionSource::snapshot()`.
//!
//! The registry is Claude Code's own and says nothing about terminals: a
//! session writes one wherever it runs, the desktop app included. Which
//! window a session sits in, and how to get back to it, is the `host` layer's
//! job (#118).

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::model::{Phase, SessionInfo, SubagentInfo};
use crate::pr;
use crate::ticket;

pub trait SessionSource: Send + Sync {
    fn name(&self) -> &'static str;
    /// Current sessions, oldest first. May block on IO; call off the UI thread.
    fn snapshot(&self) -> Vec<SessionInfo>;
    /// Something about the last snapshot the board should say out loud —
    /// today, only that Warp's tabs are unreadable (#67, #118).
    fn note(&self) -> Option<&'static str> {
        None
    }
}


fn millis(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Real sessions: ~/.claude/sessions/<pid>.json
// ---------------------------------------------------------------------------

/// Finished subagents stay on the board this long after their last write.
pub const SUBAGENT_LINGER: Duration = Duration::from_secs(45);
/// A transcript untouched for this long is treated as finished no matter what.
const SUBAGENT_STALE: Duration = Duration::from_secs(30 * 60);
const TAIL_BYTES: u64 = 64 * 1024;

#[derive(Clone)]
struct SubCache {
    mtime: SystemTime,
    size: u64,
    info: SubagentInfo,
}

pub struct ClaudeSource {
    subs: Mutex<HashMap<PathBuf, SubCache>>,
    dirs: Mutex<HashMap<String, Option<PathBuf>>>,
    transcripts: Mutex<HashMap<String, Option<PathBuf>>>,
    prs: pr::Tracker,
    tickets: ticket::Tracker,
    /// The pages each session published, read out of the same transcript
    /// (#137).
    artifacts: crate::artifact::Tracker,
    /// Every host, asked in order for each session's seat (#118).
    hosts: Vec<Box<dyn crate::host::Host>>,
    /// Sessions running in Anthropic's own containers, which leave nothing on
    /// this machine to read (#120).
    cloud: crate::cloud::Tracker,
    /// Local Google Antigravity conversations, read from
    /// `~/.gemini/antigravity/conversation_summaries.db`.
    antigravity: crate::antigravity::Tracker,
}

impl Default for ClaudeSource {
    fn default() -> Self {
        Self {
            subs: Mutex::default(),
            dirs: Mutex::default(),
            transcripts: Mutex::default(),
            prs: pr::Tracker::default(),
            tickets: ticket::Tracker::default(),
            artifacts: crate::artifact::Tracker::default(),
            hosts: crate::host::all(),
            cloud: crate::cloud::Tracker::default(),
            antigravity: crate::antigravity::Tracker::default(),
        }
    }
}

impl SessionSource for ClaudeSource {
    fn name(&self) -> &'static str {
        "live"
    }

    fn snapshot(&self) -> Vec<SessionInfo> {
        let mut list = read_sessions(&self.hosts);
        // A host that has to go and ask which window a seat is in is asked
        // once for all of them, rather than once per session.
        let now_ms = millis(SystemTime::now());
        for host in &self.hosts {
            let seats: Vec<crate::host::Seated> = list
                .iter()
                .filter(|s| s.seat.as_ref().is_some_and(|seat| seat.host == host.id() && seat.window.is_none()))
                .map(|s| crate::host::Seated {
                    handle: s.seat.as_ref().map(|seat| seat.handle.as_str()).unwrap_or_default(),
                    // How long the session has been running, which is what
                    // says whether its seat can still be too new to have been
                    // written down (#192).
                    running_for: std::time::Duration::from_millis(now_ms.saturating_sub(s.started_at)),
                })
                .collect();
            if seats.is_empty() {
                continue;
            }
            let handles: Vec<&str> = seats.iter().map(|s| s.handle).collect();
            let windows = host.windows(&handles);
            // And which of them the host no longer has a seat for: a pane
            // whose tab was closed leaves its session running, and the board
            // was drawing it under a window nobody can open (#186).
            let gone = host.gone(&seats);
            for s in &mut list {
                let Some(seat) = s.seat.as_mut() else { continue };
                if seat.host != host.id() || seat.window.is_some() {
                    continue;
                }
                if let Some(w) = windows.get(seat.handle.as_str()) {
                    seat.window = Some(w.clone());
                    s.group = crate::host::group_key(seat);
                }
            }
            if !gone.is_empty() {
                list.retain(|s| match s.seat.as_ref() {
                    Some(seat) if seat.host == host.id() => !gone.contains(&seat.handle),
                    _ => true,
                });
            }
        }
        for s in &mut list {
            s.subagents = self.subagents_for(s);
        }
        // Antigravity conversations carry their own subagents and titles,
        // and join before `attach_links` so Linear keys in their titles resolve.
        list.extend(self.antigravity.sessions());
        let mut want_prs = self.attach_links(&mut list);
        fold_parked_jobs(&mut list);
        // Cloud sessions come last and whole: they carry their own state and
        // have no transcript here for `attach_links` to read, so nothing
        // above applies to them (#120).
        let (cloud, cloud_prs) = self.resolve_cloud();
        list.extend(cloud);
        // The whole board, in one word, as the last thing the snapshot does:
        // the pool watches all of it until the next poll (#270).
        want_prs.extend(cloud_prs);
        self.prs.want(want_prs);
        list
    }

    fn note(&self) -> Option<&'static str> {
        self.hosts.iter().find_map(|h| h.note())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSession {
    pid: i32,
    session_id: String,
    cwd: String,
    #[serde(default)]
    name: Option<String>,
    /// How the session came by that name: `user` and `hook` are somebody's
    /// choice, `derived` and `auto` are Claude Code's own fallback (#222).
    #[serde(default)]
    name_source: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    waiting_for: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    tempo: Option<String>,
    #[serde(default)]
    started_at: Option<u64>,
    /// Unix millis at which the current `name` took effect. Later than
    /// `started_at` only when the session was renamed mid-life (#74).
    #[serde(default)]
    name_since: Option<u64>,
    /// `interactive` for a session at a prompt, `bg` for a parked job.
    #[serde(default)]
    kind: Option<String>,
    /// Set on a `bg` session: the job handle it runs under.
    #[serde(default)]
    job_id: Option<String>,
    /// Set on the session that parked that job.
    #[serde(default)]
    parked_job_id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RawMeta {
    #[serde(default)]
    agent_type: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

pub fn config_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    dirs::home_dir().map(|h| h.join(".claude"))
}

pub fn sessions_dir() -> Option<PathBuf> {
    config_dir().map(|d| d.join("sessions"))
}

/// Claude Code names project directories after the cwd with every
/// non-alphanumeric character replaced by `-`.
pub fn project_slug(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    let r = unsafe { libc::kill(pid, 0) };
    if r == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Reads the environment of another process of the same user via
/// `sysctl(KERN_PROCARGS2)`.
fn proc_env(pid: i32) -> Option<HashMap<String, String>> {
    const KERN_PROCARGS2: libc::c_int = 49;
    let mut mib = [libc::CTL_KERN, KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    unsafe {
        if libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) != 0 {
            return None;
        }
    }
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size];
    unsafe {
        if libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
    }
    buf.truncate(size);
    if buf.len() < 4 {
        return None;
    }
    let argc = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let mut i = 4;
    while i < buf.len() && buf[i] != 0 {
        i += 1;
    }
    while i < buf.len() && buf[i] == 0 {
        i += 1;
    }
    let mut skipped = 0;
    while skipped < argc && i < buf.len() {
        while i < buf.len() && buf[i] != 0 {
            i += 1;
        }
        i += 1;
        skipped += 1;
    }
    let mut out = HashMap::new();
    while i < buf.len() {
        let start = i;
        while i < buf.len() && buf[i] != 0 {
            i += 1;
        }
        if start == i {
            break;
        }
        let s = String::from_utf8_lossy(&buf[start..i]);
        if let Some((k, v)) = s.split_once('=') {
            out.insert(k.to_string(), v.to_string());
        }
        i += 1;
    }
    Some(out)
}

fn ttys_for(pids: &[i32]) -> HashMap<i32, String> {
    let mut map = HashMap::new();
    if pids.is_empty() {
        return map;
    }
    let list = pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",");
    if let Ok(out) = std::process::Command::new("ps").args(["-o", "pid=,tty=", "-p", &list]).output() {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut it = line.split_whitespace();
            if let (Some(pid), Some(tty)) = (it.next(), it.next()) {
                if let Ok(pid) = pid.parse::<i32>() {
                    if tty != "??" {
                        map.insert(pid, tty.to_string());
                    }
                }
            }
        }
    }
    map
}

/// Snapshot of every live session, oldest first (without subagents).
pub fn read_sessions(hosts: &[Box<dyn crate::host::Host>]) -> Vec<SessionInfo> {
    let Some(dir) = sessions_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };

    let mut raws = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(raw) = serde_json::from_str::<RawSession>(&text) else { continue };
        if !pid_alive(raw.pid) {
            continue;
        }
        raws.push(raw);
    }

    let pids: Vec<i32> = raws.iter().map(|r| r.pid).collect();
    let ttys = ttys_for(&pids);

    let mut out: Vec<SessionInfo> = raws
        .into_iter()
        .map(|r| {
            let env = proc_env(r.pid).unwrap_or_default();
            let seat = crate::host::seat_for(hosts, &env);
            let parked = r.kind.as_deref() == Some("bg");
            let started = r.started_at.unwrap_or(0);
            SessionInfo {
                pid: r.pid,
                session_id: r.session_id,
                cwd: r.cwd,
                name: r.name.unwrap_or_default(),
                name_chosen: matches!(r.name_source.as_deref(), Some("user") | Some("hook")),
                status: r.status.unwrap_or_else(|| "idle".into()),
                waiting_for: r.waiting_for,
                state: r.state,
                tempo: r.tempo,
                started_at: started,
                context_since: r.name_since.filter(|t| *t > started).unwrap_or(0),
                tty: ttys.get(&r.pid).cloned(),
                group: seat.as_ref().map(crate::host::group_key).unwrap_or_else(|| "desktop".into()),
                seat,
                synthetic: false,
                subagents: Vec::new(),
                prs: Vec::new(),
                ticket: None,
                prs_unanswered: Vec::new(),
                artifacts: Vec::new(),
                job: if parked { r.job_id } else { None },
                parked_job: r.parked_job_id,
            }
        })
        .collect();
    out.sort_by_key(|s| (s.started_at, s.pid));
    out
}

/// A parked job is a `claude` process the parent session spawned, so it
/// inherits the parent's Warp environment: left on its own it draws a second
/// chip claiming the pane its parent already holds (#68). Hang it off the
/// parent's trace the way a subagent hangs, and let the parent's lane carry
/// whatever links the job's own transcript turned up. A job whose parent is
/// gone keeps its chip: nothing else on the board points at that pane.
fn fold_parked_jobs(list: &mut Vec<SessionInfo>) {
    let parents: HashMap<String, usize> =
        list.iter().enumerate().filter_map(|(i, s)| Some((s.parked_job.clone()?, i))).collect();
    if parents.is_empty() {
        return;
    }
    let mut kept: Vec<SessionInfo> = Vec::with_capacity(list.len());
    // Where each session of the old list landed, so a job can find its parent
    // after the jobs have been taken out.
    let mut at: HashMap<usize, usize> = HashMap::new();
    let mut jobs: Vec<(usize, SessionInfo)> = Vec::new();
    for (i, s) in std::mem::take(list).into_iter().enumerate() {
        match s.job.as_deref().and_then(|j| parents.get(j)) {
            Some(&parent) if parent != i => jobs.push((parent, s)),
            _ => {
                at.insert(i, kept.len());
                kept.push(s);
            }
        }
    }
    for (parent, job) in jobs {
        let Some(&k) = at.get(&parent) else {
            kept.push(job);
            continue;
        };
        let chip = job_chip(&job);
        let parent = &mut kept[k];
        for pr in job.prs {
            if !parent.prs.iter().any(|p| p.id == pr.id) {
                parent.prs.push(pr);
            }
        }
        parent.ticket = parent.ticket.take().or(job.ticket);
        parent.subagents.push(chip);
        parent.subagents.extend(job.subagents);
        parent.subagents.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.agent_id.cmp(&b.agent_id)));
    }
    kept.sort_by_key(|s| (s.started_at, s.pid));
    *list = kept;
}

/// How a parked job rides its parent's trace: a chip carrying the handle
/// `/jobs` knows it by, plugged in only while the job is actually working.
fn job_chip(job: &SessionInfo) -> SubagentInfo {
    let handle = job.job.clone().unwrap_or_else(|| job.session_id.clone());
    SubagentInfo {
        agent_id: handle.clone(),
        agent_type: handle,
        description: format!("background job in {}", job.short_cwd()),
        running: job.phase() == Phase::Working,
        started_at: job.started_at,
        updated_at: job.started_at,
    }
}

impl ClaudeSource {
    /// `~/.claude/projects/<slug>/<session>/subagents`, resolved once per
    /// session (with a scan fallback in case the slug rule differs).
    fn subagents_dir(&self, session: &SessionInfo) -> Option<PathBuf> {
        let mut dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(d) = dirs.get(&session.session_id) {
            if d.as_ref().is_some_and(|p| p.is_dir()) {
                return d.clone();
            }
            // Not found last time: retry only occasionally by falling through.
        }
        let projects = config_dir()?.join("projects");
        let direct = projects.join(project_slug(&session.cwd)).join(&session.session_id).join("subagents");
        let found = if direct.is_dir() {
            Some(direct)
        } else {
            std::fs::read_dir(&projects).ok().and_then(|rd| {
                rd.flatten()
                    .map(|e| e.path().join(&session.session_id).join("subagents"))
                    .find(|p| p.is_dir())
            })
        };
        dirs.insert(session.session_id.clone(), found.clone());
        found
    }

    /// Fetches every PR in one snapshot instead of rationing them, for the
    /// `--prs` diagnostic. The board never wants this: it would stall the poll.
    pub fn eager() -> Self {
        let mut s = Self::default();
        s.prs.eager = true;
        s.tickets.eager = true;
        s
    }

    /// `~/.claude/projects/<slug>/<session>.jsonl`, the session's own
    /// transcript — the file the PR and Linear links are read out of (#56,
    /// #57). It is resolved on its own rather than through `subagents_dir`:
    /// that directory only exists once a session has spawned a subagent, so
    /// hanging the transcript off it left every subagent-less session with no
    /// PR and no ticket (#65).
    fn transcript(&self, session: &SessionInfo) -> Option<PathBuf> {
        let mut cache = self.transcripts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&session.session_id) {
            if hit.as_ref().is_some_and(|p| p.is_file()) {
                return hit.clone();
            }
            // Not found last time: fall through and look again, since a
            // transcript appears as soon as the session writes its first turn.
        }
        let projects = config_dir()?.join("projects");
        let name = format!("{}.jsonl", session.session_id);
        let direct = projects.join(project_slug(&session.cwd)).join(&name);
        let found = if direct.is_file() {
            Some(direct)
        } else {
            std::fs::read_dir(&projects)
                .ok()
                .and_then(|rd| rd.flatten().map(|e| e.path().join(&name)).find(|p| p.is_file()))
        };
        cache.insert(session.session_id.clone(), found.clone());
        found
    }

    /// Attaches each session's pull request and Linear issue, sharing one `gh`
    /// budget across the snapshot so a board full of PRs never stalls the poll
    /// (#56). The ticket is resolved after the PR because a PR title's tag is
    /// one of the things that corroborates it (#57).
    /// Cloud sessions, with the pull request their summary named looked up.
    ///
    /// `cloud.rs` can read a number out of a sentence but cannot say what
    /// state GitHub has it in; `gh` can, and the repository is one the person
    /// works in. Anything the tracker still cannot answer for stays in
    /// `prs_unanswered`, where the board says so rather than pretending the
    /// PR is absent (#112, #120).
    fn resolve_cloud(&self) -> (Vec<SessionInfo>, Vec<pr::PrRef>) {
        let mut list = self.cloud.sessions();
        let named: Vec<pr::PrRef> = list.iter().flat_map(|s| s.prs_unanswered.clone()).collect();
        if named.is_empty() {
            return (list, named);
        }
        self.prs.ensure(&named);
        for s in &mut list {
            let refs = std::mem::take(&mut s.prs_unanswered);
            s.prs = refs.iter().filter_map(|id| self.prs.cached(id)).collect();
            s.prs_unanswered = refs.into_iter().filter(|id| self.prs.unanswered(id)).collect();
        }
        (list, named)
    }

    fn attach_links(&self, list: &mut [SessionInfo]) -> Vec<pr::PrRef> {
        let paths: Vec<Option<PathBuf>> = list.iter().map(|s| self.transcript(s)).collect();
        let mut want_prs = Vec::new();
        for (s, transcript) in list.iter_mut().zip(&paths) {
            let refs = self.prs.resolve(&s.session_id, &s.cwd, transcript.as_deref(), s.context_since);
            s.prs = refs.iter().filter_map(|id| self.prs.cached(id)).collect();
            want_prs.extend(refs);
            // Pool every transcript's Linear links before judging any of them,
            // so the team prefixes are all known by the time we pick (#57).
            self.tickets.scan(&s.session_id, transcript.as_deref(), s.context_since);
            // The pages this session published. Nothing to pool and nobody to
            // ask: the transcript is the whole answer (#137).
            s.artifacts = self.artifacts.resolve(&s.session_id, transcript.as_deref(), s.context_since);
        }
        // Naming what the board shows before reading it back means an eager
        // tracker has already fetched everything by the time we look (#64).
        // Only the eager one: the board's own poll says what it is watching
        // once, at the end of the snapshot (#270).
        self.prs.ensure(&want_prs);
        for (s, transcript) in list.iter_mut().zip(&paths) {
            let refs = self.prs.resolve(&s.session_id, &s.cwd, transcript.as_deref(), s.context_since);
            s.prs = refs.iter().filter_map(|id| self.prs.cached(id)).collect();
            s.prs_unanswered = refs.iter().filter(|id| self.prs.unanswered(id)).cloned().collect();
        }

        // A session nobody named goes by the title Claude Code shows for it
        // rather than by the folder the registry fell back to (#222).
        for (s, transcript) in list.iter_mut().zip(&paths) {
            if s.name_chosen {
                continue;
            }
            if let Some(title) = transcript.as_deref().and_then(ai_title) {
                s.name = title;
            }
        }

        let titles: Vec<Vec<String>> = list.iter().map(|s| s.prs.iter().map(|p| p.title.clone()).collect()).collect();
        let want_keys: Vec<String> = list
            .iter()
            .zip(&titles)
            .filter_map(|(s, t)| self.tickets.key_for(&s.session_id, &s.label(), t))
            .collect();
        self.tickets.want(want_keys);
        for (s, t) in list.iter_mut().zip(&titles) {
            let name = s.label();
            s.ticket = self.tickets.pick(&s.session_id, &name, t);
        }
        want_prs
    }

    fn subagents_for(&self, session: &SessionInfo) -> Vec<SubagentInfo> {
        let Some(dir) = self.subagents_dir(session) else { return Vec::new() };
        let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
        let now = SystemTime::now();
        let mut out = Vec::new();
        let mut cache = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            let size = meta.len();
            let info = match cache.get(&path) {
                Some(c) if c.mtime == mtime && c.size == size => c.info.clone(),
                _ => {
                    let info = read_subagent(&path, &meta, now);
                    cache.insert(path.clone(), SubCache { mtime, size, info: info.clone() });
                    info
                }
            };
            let recent = now.duration_since(mtime).map(|d| d < SUBAGENT_LINGER).unwrap_or(true);
            if info.running || recent {
                out.push(info);
            }
        }
        out.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.agent_id.cmp(&b.agent_id)));
        out
    }
}

fn read_subagent(path: &Path, meta: &std::fs::Metadata, now: SystemTime) -> SubagentInfo {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("agent-unknown");
    let agent_id = stem.strip_prefix("agent-").unwrap_or(stem).to_string();
    let raw_meta: RawMeta = std::fs::read_to_string(path.with_extension("meta.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
    let stale = now.duration_since(mtime).map(|d| d > SUBAGENT_STALE).unwrap_or(false);
    let running = !stale && transcript_running(path).unwrap_or(false);
    SubagentInfo {
        agent_id,
        agent_type: raw_meta.agent_type.unwrap_or_else(|| "agent".into()),
        description: raw_meta.description.unwrap_or_default(),
        running,
        started_at: millis(meta.created().unwrap_or(mtime)),
        updated_at: millis(mtime),
    }
}

/// Reads the tail of a subagent transcript and decides whether the agent is
/// still going: a trailing `SubagentStop` hook record or a final assistant
/// message without tool calls means done; anything else means running.
fn transcript_running(path: &Path) -> std::io::Result<bool> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 {
        lines.remove(0); // partial line
    }
    Ok(tail_running(lines.iter().rev().copied()))
}

/// The title Claude Code shows for a session nobody named: the newest
/// `ai-title` record in its transcript (#222).
///
/// Claude Code names a session after its folder when it starts and writes a
/// title of its own as the conversation finds a topic. The registry keeps
/// the first — `nameSource: derived` — and the app shows the second, so a
/// board reading the registry alone calls a session `yoshi-fc` while Claude
/// calls it `PR 11101`. The titles are small records written over and over,
/// so the tail holds the newest one.
fn ai_title(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // partial line
    }
    newest_title(lines.iter().rev().copied())
}

/// The newest title among transcript records given newest first: what the
/// person set if it is there, and Claude Code's own title otherwise.
pub fn newest_title<'a>(lines: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut ai = None;
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let field = |k: &str| v.get(k).and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty());
        match v.get("type").and_then(|t| t.as_str()) {
            Some("custom-title") => {
                if let Some(t) = field("customTitle") {
                    return Some(t.to_string());
                }
            }
            Some("ai-title") if ai.is_none() => ai = field("aiTitle").map(str::to_string),
            _ => {}
        }
    }
    ai
}

/// `lines` are transcript records newest first.
pub fn tail_running<'a>(lines: impl Iterator<Item = &'a str>) -> bool {
    for line in lines {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v.get("attachment").and_then(|a| a.get("hookEvent")).and_then(|h| h.as_str()) == Some("SubagentStop") {
            return false;
        }
        match v.get("type").and_then(|t| t.as_str()) {
            Some("assistant") => {
                let has_tool_use = v
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                    .is_some_and(|blocks| {
                        blocks.iter().any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
                    });
                return has_tool_use;
            }
            Some("user") => return true,
            _ => continue,
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Sandbox sessions, edited from the test panel
// ---------------------------------------------------------------------------

const NAMES: [&str; 12] = [
    "PLAI", "PMBI", "SANI", "SAUI", "SMRI", "TOLI", "YOGI", "GENI", "FAKI", "MNAI", "LUWI", "BKBI",
];
const AGENT_TYPES: [(&str, &str); 5] = [
    ("Explore", "Find the relevant files"),
    ("oh-my-claudecode:executor", "Implement the change"),
    ("Plan", "Design the approach"),
    ("oh-my-claudecode:architect", "Review the architecture"),
    ("general-purpose", "Research the docs"),
];

pub const CHURN_INTERVAL: Duration = Duration::from_millis(1400);
/// How much faster or slower than that the sandbox is running (#106). The
/// churn is how the board's animations get exercised, and what wants
/// watching decides the pace: a lane sliding into place wants it slow, a
/// crowd of chips arriving wants it fast.
pub const CHURN_RATES: [f32; 6] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0];
/// How many churns one tick may make up at once (#249).
///
/// The sandbox is churned where the board is laid down — once a second —
/// and the fast rates ask for more than that: at 8× one is due every 175ms.
/// A tick that only ever made one would make 2×, 4× and 8× the same button
/// with three different names, so a tick makes up the ones that came due.
/// The ceiling is here so a board that was asleep, or a machine that was,
/// does not come back to a hundred of them at once.
const CHURN_CATCH_UP: usize = 8;

struct FakeState {
    sessions: Vec<SessionInfo>,
    seq: u32,
    agent_seq: u32,
    auto: bool,
    /// Multiplier on the churn's pace; 1.0 is `CHURN_INTERVAL` (#106).
    rate: f32,
    last_churn: Option<Instant>,
    rng: u64,
}

impl FakeState {
    fn next_rand(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 8
    }

    fn push_session(&mut self, phase: Phase, group: Option<&str>) -> String {
        self.seq += 1;
        let seq = self.seq;
        let name = format!("{}-{:02}", NAMES[(seq as usize - 1) % NAMES.len()], seq);
        let mut info = SessionInfo::synthetic(seq, &name, phase);
        if let Some(g) = group {
            info.group = g.to_string();
        }
        let label = info.label();
        self.sessions.push(info);
        label
    }

    fn push_sub(&mut self, session_id: &str, running: bool) -> Option<String> {
        self.agent_seq += 1;
        let seq = self.agent_seq;
        let (ty, desc) = AGENT_TYPES[(seq as usize - 1) % AGENT_TYPES.len()];
        let s = self.sessions.iter_mut().find(|s| s.session_id == session_id)?;
        let info = SubagentInfo::synthetic(seq, ty, desc, running);
        let id = info.agent_id.clone();
        s.subagents.push(info);
        Some(id)
    }
}

/// A stable, distinct PR number per sandbox session, so connectors do not all
/// read the same (#56). Synthetic pids are `90_000 + seq`.
fn fake_pr_number(pid: i32) -> u32 {
    8700 + (pid - 90_000).max(0) as u32
}

/// Where a sandbox pull request pretends to live.
const SANDBOX_REPO: &str = "sandbox/demo";

/// The next number to chain onto a session, or `None` once it holds as many
/// as a real one ever would. Answered and unanswered share the count and the
/// numbering: they are one set of numbers a transcript named, split by
/// whether GitHub spoke for them (#112, #134).
fn next_pr_number(s: &SessionInfo) -> Option<u32> {
    if s.prs.len() + s.prs_unanswered.len() >= pr::MAX_PER_SESSION {
        return None;
    }
    let highest = s
        .prs
        .iter()
        .map(|p| p.id.number)
        .chain(s.prs_unanswered.iter().map(|r| r.number))
        .max();
    Some(highest.map_or_else(|| fake_pr_number(s.pid), |n| n + 1))
}

/// In-memory sessions you can create, retarget and destroy at will.
pub struct FakeSource {
    inner: Mutex<FakeState>,
}

impl Default for FakeSource {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeSource {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(FakeState {
                sessions: Vec::new(),
                seq: 0,
                agent_seq: 0,
                auto: false,
                rate: 1.0,
                last_churn: None,
                rng: 0x9E37_79B9_7F4A_7C15,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a session in `phase`; returns its label.
    pub fn add(&self, phase: Phase) -> String {
        self.lock().push_session(phase, None)
    }

    /// Adds a session to a group that is already on the board, so a cluster
    /// can be grown a pane at a time (#107). The sandbox otherwise starts a
    /// new group every third session, which never exercises what a tab full
    /// of panes looks like.
    pub fn add_to_group(&self, group: &str, phase: Phase) -> String {
        self.lock().push_session(phase, Some(group))
    }

    /// The groups on the board with how many sessions each holds, in the
    /// order they first appeared.
    pub fn groups(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for s in &self.lock().sessions {
            match out.iter_mut().find(|(g, _)| *g == s.group) {
                Some((_, n)) => *n += 1,
                None => out.push((s.group.clone(), 1)),
            }
        }
        out
    }

    pub fn fill(&self, n: usize) {
        for i in 0..n {
            self.add(Phase::ALL[i % 3]);
        }
    }

    pub fn remove(&self, session_id: &str) {
        self.lock().sessions.retain(|s| s.session_id != session_id);
    }

    pub fn clear(&self) {
        self.lock().sessions.clear();
    }

    pub fn set_phase(&self, session_id: &str, phase: Phase) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            s.set_phase(phase);
        }
    }

    /// Sets the newest sandbox PR's state, or clears the whole chain.
    ///
    /// The newest one rather than the chain (#134). Replacing the chain meant
    /// anything built with `+` collapsed to a single PR the moment a state
    /// was picked for it, so the sandbox could show a session with several
    /// pull requests or a session with a state, never both. The newest is the
    /// one a cell draws, which is what the letters are for. Review and CI
    /// ride along: they are orthogonal to the state (#116, #62), so changing
    /// the state is not a reason to drop them.
    pub fn set_pr(&self, session_id: &str, look: Option<pr::Look>) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            let Some(look) = look else {
                s.prs.clear();
                s.prs_unanswered.clear();
                return;
            };
            let last = s.prs.last();
            let n = last.map(|p| p.id.number).unwrap_or_else(|| fake_pr_number(s.pid));
            let (approved, pending) = (last.is_some_and(|p| p.approved), last.map_or(0, |p| p.pending));
            let mut next = pr::Pr::synthetic(n, look);
            next.approved = approved;
            next.pending = pending;
            match s.prs.last_mut() {
                Some(end) => *end = next,
                None => s.prs.push(next),
            }
        }
    }

    /// Chains another synthetic PR onto the session, to exercise the case of
    /// one ticket with several (#63).
    pub fn add_pr(&self, session_id: &str, look: pr::Look) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            let Some(n) = next_pr_number(s) else { return };
            s.prs.push(pr::Pr::synthetic(n, look));
        }
    }

    /// Chains a number GitHub would not answer for (#112), which is the other
    /// half of what a cell's pull request list holds (#134). Nothing else in
    /// the sandbox can make one, and it is the row that reads differently:
    /// a number with no state behind it.
    pub fn add_unanswered(&self, session_id: &str) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            let Some(n) = next_pr_number(s) else { return };
            s.prs_unanswered.push(pr::PrRef { repo: SANDBOX_REPO.into(), number: n });
        }
    }

    /// Hangs another made-up page on a sandbox session (#137). A real one
    /// comes out of a transcript, which the sandbox has none of, and the
    /// output row and the list it drops are both worth being able to see
    /// without waiting for a session to publish something.
    pub fn add_artifact(&self, session_id: &str) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            if s.artifacts.len() >= crate::artifact::MAX_PER_SESSION {
                return;
            }
            let n = s.artifacts.len() as u32 + 1;
            s.artifacts.push(crate::artifact::Artifact {
                id: format!("sandbox{}{n:02}", s.pid),
                title: format!("{} report {n}", s.name),
                // Published more than once, which is the usual shape of one.
                version: Some(n + 1),
            });
        }
    }

    /// Takes them all away again, the way `−` takes the pull request away.
    pub fn clear_artifacts(&self, session_id: &str) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            s.artifacts.clear();
        }
    }

    /// Toggles a synthetic Linear issue on a sandbox session (#57).
    /// Sets a sandbox session's Linear node, or removes it (#58).
    pub fn set_ticket(&self, session_id: &str, status: Option<Option<ticket::Status>>) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            let seq = (s.pid - 90_000).max(0) as u32;
            s.ticket = status.map(|st| ticket::Ticket::synthetic(seq, st));
        }
    }

    /// Seats a sandbox session in a host, or takes the seat away (#122).
    /// Only the origin mark reads this; the sandbox keeps its own grouping.
    pub fn set_host(&self, session_id: &str, host: Option<&'static str>) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            s.seat = host.map(|host| crate::host::Seat {
                host,
                handle: format!("sandbox-{}", s.pid),
                window: None,
                focus_url: None,
            });
        }
    }

    /// Signs off on a sandbox session's pull requests, or takes it back
    /// (#116). Its own switch, beside the CI one, because that is what
    /// approval is: a thing laid on top of whatever state the PR is in.
    pub fn set_pr_approved(&self, session_id: &str, on: bool) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            // The newest, like the state letters: a chain whose nodes all say
            // the same thing is one node drawn several times (#134).
            if let Some(p) = s.prs.last_mut() {
                p.approved = on;
            }
        }
    }

    /// Puts a sandbox PR's CI in flight, or stops it (#62).
    pub fn set_pr_running(&self, session_id: &str, on: bool) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            if let Some(p) = s.prs.last_mut() {
                p.pending = if on { 2 } else { 0 };
            }
        }
    }

    pub fn cycle_ticket(&self, session_id: &str) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            s.ticket = match &s.ticket {
                None => Some(ticket::Ticket::synthetic((s.pid - 90_000).max(0) as u32, Some(ticket::Status::Started))),
                Some(_) => None,
            };
        }
    }

    pub fn cycle(&self, session_id: &str) {
        if let Some(s) = self.lock().sessions.iter_mut().find(|s| s.session_id == session_id) {
            let next = s.phase().next();
            s.set_phase(next);
        }
    }

    /// Spawns a synthetic subagent under `session_id`; returns its id.
    pub fn add_sub(&self, session_id: &str, running: bool) -> Option<String> {
        self.lock().push_sub(session_id, running)
    }

    pub fn remove_sub(&self, agent_id: &str) {
        for s in &mut self.lock().sessions {
            s.subagents.retain(|a| a.agent_id != agent_id);
        }
    }

    pub fn set_sub_running(&self, agent_id: &str, running: bool) {
        for s in &mut self.lock().sessions {
            if let Some(a) = s.subagents.iter_mut().find(|a| a.agent_id == agent_id) {
                a.running = running;
            }
        }
    }

    pub fn auto(&self) -> bool {
        self.lock().auto
    }

    pub fn set_auto(&self, on: bool) {
        let mut st = self.lock();
        st.auto = on;
        st.last_churn = None;
    }

    pub fn rate(&self) -> f32 {
        self.lock().rate
    }

    /// Sets the pace. The wait already running is measured against the new
    /// interval rather than restarted, so turning the dial up shortens what
    /// is left instead of firing a tick on the spot.
    pub fn set_rate(&self, rate: f32) {
        self.lock().rate = rate.clamp(0.05, 20.0);
    }

    pub fn len(&self) -> usize {
        self.lock().sessions.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// When auto mode is on, every `CHURN_INTERVAL` divided by the rate one
    /// random thing happens:
    /// a subagent is spawned, finished or removed, a session is added or
    /// removed, or a session changes phase. Returns true if something changed.
    /// Moves the sandbox on, as many steps as have come due, and says how
    /// many it made (#106, #249).
    pub fn churn(&self, now: Instant) -> usize {
        let mut st = self.lock();
        if !st.auto {
            return 0;
        }
        let wait = CHURN_INTERVAL.div_f32(st.rate.max(0.05));
        let due = match st.last_churn {
            // The first tick is one, whatever the pace.
            None => 1,
            Some(then) => (now.duration_since(then).as_secs_f32() / wait.as_secs_f32()) as usize,
        };
        if due == 0 {
            return 0;
        }
        let due = due.min(CHURN_CATCH_UP);
        st.last_churn = Some(now);
        for _ in 0..due {
            step(&mut st);
        }
        due
    }
}

/// One step of the churn: the sandbox does one thing to itself.
fn step(st: &mut FakeState) {
    let roll = st.next_rand() % 100;
    let n = st.sessions.len();
    let pick = |st: &mut FakeState| (st.next_rand() % st.sessions.len().max(1) as u64) as usize;
    match roll {
        // 30%: spawn a subagent under a session that has room.
        0..=29 if n > 0 => {
            let idx = pick(st);
            if st.sessions[idx].subagents.len() < 3 {
                let id = st.sessions[idx].session_id.clone();
                st.push_sub(&id, true);
            } else {
                // Full: finish one instead so the chain keeps moving.
                if let Some(a) = st.sessions[idx].subagents.iter_mut().find(|a| a.running) {
                    a.running = false;
                }
            }
        }
        // 20%: a running subagent finishes (unplugs).
        30..=49 if n > 0 => {
            let idx = pick(st);
            if let Some(a) = st.sessions[idx].subagents.iter_mut().find(|a| a.running) {
                a.running = false;
            } else if !st.sessions[idx].subagents.is_empty() {
                st.sessions[idx].subagents.remove(0);
            }
        }
        // 15%: a finished subagent disappears (oldest first).
        50..=64 if n > 0 => {
            let idx = pick(st);
            let subs = &mut st.sessions[idx].subagents;
            if let Some(pos) = subs.iter().position(|a| !a.running) {
                subs.remove(pos);
            } else if !subs.is_empty() {
                subs[0].running = false;
            }
        }
        // 8%: a new session arrives.
        65..=72 if n < 14 => {
            let phase = Phase::ALL[(st.next_rand() % 3) as usize];
            st.push_session(phase, None);
        }
        // 7%: a session goes away.
        73..=79 if n > 2 => {
            let idx = pick(st);
            st.sessions.remove(idx);
        }
        // Rest: a session changes phase.
        _ if n > 0 => {
            let idx = pick(st);
            let next = st.sessions[idx].phase().next();
            st.sessions[idx].set_phase(next);
        }
        _ => {
            st.push_session(Phase::Working, None);
        }
    }
}

impl SessionSource for FakeSource {
    fn name(&self) -> &'static str {
        "sandbox"
    }

    fn snapshot(&self) -> Vec<SessionInfo> {
        self.lock().sessions.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_source_creates_retargets_and_destroys() {
        let src = FakeSource::new();
        let label = src.add(Phase::Working);
        assert_eq!(label, "PLAI-01");
        src.fill(2);
        assert_eq!(src.len(), 3);
        let snap = src.snapshot();
        assert_eq!(snap[0].phase(), Phase::Working);
        src.set_phase(&snap[0].session_id, Phase::Idle);
        assert_eq!(src.snapshot()[0].phase(), Phase::Idle);
        src.cycle(&snap[0].session_id);
        assert_eq!(src.snapshot()[0].phase(), Phase::Working);
        src.remove(&snap[1].session_id);
        assert_eq!(src.len(), 2);
        src.clear();
        assert!(src.is_empty());
    }

    /// A parked job inherits its parent's Warp pane, so folding it in is what
    /// keeps one chip per pane (#68).
    #[test]
    fn a_parked_job_hangs_off_the_session_that_parked_it() {
        let mut parent = SessionInfo::synthetic(1, "PJM-1980", Phase::Idle);
        parent.parked_job = Some("ffc501a5".into());
        let mut job = SessionInfo::synthetic(2, "PJM-1980", Phase::Working);
        job.job = Some("ffc501a5".into());
        job.group = parent.group.clone();
        job.seat = Some(crate::host::Seat {
            host: "warp",
            handle: "143e3f3a".into(),
            window: None,
            focus_url: Some("warp://session/143e3f3a".into()),
        });
        job.prs = vec![pr::Pr::synthetic(42, pr::Look::Open)];
        let mut list = vec![parent, job];
        fold_parked_jobs(&mut list);
        assert_eq!(list.len(), 1, "the job no longer claims its parent's pane");
        assert_eq!(list[0].subagents.len(), 1);
        assert_eq!(list[0].subagents[0].label(), "FFC501A5");
        assert!(list[0].subagents[0].running, "a working job stays plugged in");
        assert_eq!(list[0].prs.len(), 1, "the job's pull request rides the parent's lane");
    }

    #[test]
    fn a_parked_job_whose_parent_is_gone_keeps_its_own_chip() {
        let mut other = SessionInfo::synthetic(1, "PJM-1202", Phase::Idle);
        other.parked_job = Some("deadbeef".into());
        let mut job = SessionInfo::synthetic(2, "PJM-1980", Phase::Working);
        job.job = Some("ffc501a5".into());
        let mut list = vec![other, job];
        fold_parked_jobs(&mut list);
        assert_eq!(list.len(), 2, "nothing else on the board points at that pane");
        assert!(list.iter().all(|s| s.subagents.is_empty()));
    }

    /// A cluster can be grown a pane at a time, which is the only way a tab
    /// full of panes turns up in the sandbox (#107).
    #[test]
    fn a_cluster_grows_a_pane_at_a_time() {
        let src = FakeSource::new();
        src.fill(4);
        let groups = src.groups();
        assert!(groups.len() > 1, "the sandbox starts a new group every third session");
        let (first, n) = groups[0].clone();

        src.add_to_group(&first, Phase::Working);
        src.add_to_group(&first, Phase::Idle);
        let after = src.groups();
        assert_eq!(after[0].1, n + 2, "both landed in the group they were sent to");
        assert_eq!(after.len(), groups.len(), "and no new group appeared");
        assert_eq!(
            src.snapshot().iter().filter(|s| s.group == first).count(),
            n + 2,
            "the board sees them in that group"
        );
    }

    #[test]
    fn fake_subagents_attach_to_their_session() {
        let src = FakeSource::new();
        src.add(Phase::Working);
        let sid = src.snapshot()[0].session_id.clone();
        let a = src.add_sub(&sid, true).unwrap();
        let b = src.add_sub(&sid, true).unwrap();
        assert_eq!(src.snapshot()[0].subagents.len(), 2);
        src.set_sub_running(&a, false);
        assert!(!src.snapshot()[0].subagents[0].running);
        src.remove_sub(&b);
        assert_eq!(src.snapshot()[0].subagents.len(), 1);
        assert!(src.add_sub("nope", true).is_none());
    }

    /// The pace is a dial, and turning it is felt on the next tick rather
    /// than after the wait that was already running (#106).
    #[test]
    fn the_churn_runs_at_whatever_pace_it_is_set_to() {
        let src = FakeSource::new();
        src.fill(3);
        src.set_auto(true);
        let tick = Duration::from_millis(1);
        let mut last = Instant::now();
        assert_eq!(src.churn(last), 1);

        src.set_rate(4.0);
        let quick = CHURN_INTERVAL.div_f32(4.0);
        assert_eq!(src.churn(last + quick / 2), 0, "not yet, even at four times");
        assert_eq!(src.churn(last + quick + tick), 1, "a quarter of the wait is enough");
        last += quick + tick;

        src.set_rate(0.25);
        let slow = CHURN_INTERVAL.mul_f32(4.0);
        assert_eq!(src.churn(last + CHURN_INTERVAL + tick), 0, "the slow dial waits four times as long");
        assert_eq!(src.churn(last + slow + tick), 1);
        assert_eq!(src.rate(), 0.25, "and says what it is set to");
    }

    /// The sandbox can build a chain of pull requests and then shape it
    /// (#134). Picking a state used to replace the chain, so a synthetic
    /// session could have several pull requests or a state, never both.
    #[test]
    fn a_sandbox_chain_survives_being_shaped() {
        let src = FakeSource::new();
        src.fill(1);
        let id = src.snapshot()[0].session_id.clone();
        src.add_pr(&id, pr::Look::Open);
        src.add_pr(&id, pr::Look::Draft);
        src.add_unanswered(&id);
        let snap = src.snapshot();
        let (prs, silent) = (&snap[0].prs, &snap[0].prs_unanswered);
        let first = prs[0].id.number;
        assert_eq!(prs.len(), 2);
        assert_eq!(
            (prs[1].id.number, silent[0].number),
            (first + 1, first + 2),
            "answered and unanswered share one run of numbers"
        );

        // Shaping the newest leaves the rest of the chain standing.
        src.set_pr(&id, Some(pr::Look::Failing));
        src.set_pr_approved(&id, true);
        let snap = src.snapshot();
        let prs = &snap[0].prs;
        assert_eq!(prs.len(), 2, "picking a state collapsed the chain");
        assert_eq!((prs[0].look(), prs[1].look()), (pr::Look::Open, pr::Look::Failing));
        assert!(!prs[0].approved && prs[1].approved, "the tick went onto the whole chain");

        // Review outlives a change of state: the two are orthogonal (#116).
        src.set_pr(&id, Some(pr::Look::Merged));
        assert!(src.snapshot()[0].prs[1].approved);

        // The cap counts both halves, and one button empties both.
        for _ in 0..5 {
            src.add_pr(&id, pr::Look::Open);
        }
        let snap = src.snapshot();
        assert_eq!(snap[0].prs.len() + snap[0].prs_unanswered.len(), pr::MAX_PER_SESSION);
        src.set_pr(&id, None);
        let snap = src.snapshot();
        assert!(snap[0].prs.is_empty() && snap[0].prs_unanswered.is_empty());
    }

    #[test]
    fn churn_only_runs_in_auto_mode_and_rate_limits() {
        let src = FakeSource::new();
        src.fill(3);
        let t0 = Instant::now();
        assert_eq!(src.churn(t0), 0);
        src.set_auto(true);
        assert_eq!(src.churn(t0), 1);
        assert_eq!(src.churn(t0 + Duration::from_millis(100)), 0);
        assert_eq!(src.churn(t0 + CHURN_INTERVAL + Duration::from_millis(1)), 1);
        assert!(src.snapshot().iter().all(|s| s.synthetic));
    }

    /// The pace can ask for more than the tick can give (#249). The sandbox
    /// is churned where the board is laid down — once a second — and at 8×
    /// a churn is due every 175ms, so a tick makes up the ones that came
    /// due; otherwise 2×, 4× and 8× are one button with three names. The
    /// catching up has a ceiling, so a board that was asleep comes back to
    /// a sandbox that moved on, not one that exploded.
    #[test]
    fn a_fast_sandbox_makes_up_the_churns_that_came_due() {
        let src = FakeSource::new();
        src.fill(3);
        src.set_auto(true);
        let t0 = Instant::now();
        assert_eq!(src.churn(t0), 1, "the first one is one, whatever the pace");

        src.set_rate(8.0);
        let a_poll = Duration::from_millis(1000);
        assert_eq!(src.churn(t0 + a_poll), 5, "1000ms of 175ms churns");
        assert!(CHURN_RATES.contains(&8.0), "and 8x is a rate you can pick");

        src.set_rate(1.0);
        assert_eq!(src.churn(t0 + a_poll * 2), 0, "a second is not a churn at 1x");

        src.set_rate(8.0);
        assert_eq!(src.churn(t0 + Duration::from_secs(60)), CHURN_CATCH_UP, "a minute away is not a minute's worth");
    }

    #[test]
    fn churn_spawns_finishes_and_removes_subagents() {
        let src = FakeSource::new();
        src.fill(3);
        src.set_auto(true);
        let mut t = Instant::now();
        let (mut spawned, mut finished, mut removed) = (0, 0, 0);
        let mut prev = src.snapshot();
        for _ in 0..300 {
            t += CHURN_INTERVAL + Duration::from_millis(1);
            assert_eq!(src.churn(t), 1);
            let cur = src.snapshot();
            for s in &cur {
                if let Some(p) = prev.iter().find(|p| p.session_id == s.session_id) {
                    spawned += s.subagents.len().saturating_sub(p.subagents.len());
                    removed += p.subagents.len().saturating_sub(s.subagents.len());
                    finished += s
                        .subagents
                        .iter()
                        .filter(|a| !a.running && p.subagents.iter().any(|b| b.agent_id == a.agent_id && b.running))
                        .count();
                }
            }
            prev = cur;
        }
        assert!(spawned >= 20, "spawned {spawned}");
        assert!(finished >= 10, "finished {finished}");
        assert!(removed >= 10, "removed {removed}");
        assert!(src.snapshot().iter().all(|s| s.subagents.len() <= 3));
    }

    #[test]
    fn transcript_tail_classifies_running_and_done() {
        let done = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"all done"}]}}"#;
        let tool = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#;
        let user = r#"{"type":"user","message":{"content":[{"type":"tool_result"}]}}"#;
        let stop = r#"{"type":"attachment","attachment":{"hookEvent":"SubagentStop"}}"#;
        let junk = r#"{"type":"system","subtype":"turn_duration"}"#;
        assert!(!tail_running([done].into_iter()));
        assert!(tail_running([tool].into_iter()));
        assert!(tail_running([user].into_iter()));
        assert!(tail_running([junk, user].into_iter()));
        assert!(!tail_running([stop, tool].into_iter()), "stop hook after a tool call means finished");
        assert!(tail_running([user, done].into_iter()), "a new prompt after the final answer resumes it");
    }

    /// The board calls a session what Claude Code calls it (#222): the title
    /// the person set if there is one, else Claude Code's own, and nothing
    /// at all when the transcript says neither — the registry's name stands.
    #[test]
    fn a_transcript_gives_up_the_title_claude_shows() {
        let ai = |t: &str| format!(r#"{{"type":"ai-title","aiTitle":"{t}"}}"#);
        let custom = |t: &str| format!(r#"{{"type":"custom-title","customTitle":"{t}"}}"#);
        let junk = r#"{"type":"assistant","message":{"content":[]}}"#.to_string();
        let newest = |lines: Vec<String>| newest_title(lines.iter().map(String::as_str));

        assert_eq!(newest(vec![ai("PR 11101")]).as_deref(), Some("PR 11101"));
        // Newest first: the first title of each kind is the one that counts.
        assert_eq!(newest(vec![ai("now"), junk.clone(), ai("before")]).as_deref(), Some("now"));
        // What the person set outranks what Claude Code worked out, however
        // long ago it was written.
        assert_eq!(newest(vec![ai("now"), custom("magi"), ai("before")]).as_deref(), Some("magi"));
        assert_eq!(newest(vec![junk.clone()]), None, "no title: the registry's name stands");
        assert_eq!(newest(vec![r#"{"type":"ai-title","aiTitle":"  "}"#.to_string()]), None, "blank is no title");
        assert_eq!(newest(vec!["not json".to_string(), ai("PR 1")]).as_deref(), Some("PR 1"));
    }

    #[test]
    fn project_slug_matches_claude_code_naming() {
        assert_eq!(project_slug("/Users/ben/git/personal"), "-Users-ben-git-personal");
        assert_eq!(project_slug("/Users/ben/.claude/x"), "-Users-ben--claude-x");
    }
}

