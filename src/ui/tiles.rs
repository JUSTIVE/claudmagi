//! The board as a Metro start screen (#157), built from nsh-metro's own
//! `tile_grid` and live `tile` (#176, #195).
//!
//! The panels around the board speak Windows Phone Metro (#156); this is the
//! board in the same language, drawn by nsh-metro: the turnstile, the live
//! tiles' peek, the tilt under the pointer and the packing are all its own,
//! and all of it is the platform's animation, not frames the app draws.
//!
//! Tiles are grouped by the *work*, not by the window (#162): everything on
//! one Linear issue sits in that issue's group — failing an issue, one pull
//! request, and failing that, one directory — whichever Warp tab its
//! sessions run in. A group reads as the work does: the issue, the sessions
//! as live tiles (with their subagents as small tiles after them), and what
//! the work produced, a tile per pull request or page.

use std::rc::Rc;

use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;
use nsh_metro::theme::{LIGHT, SEMILIGHT, size};
use nsh_metro::{Tile, TileSize, label, palette as metro_palette, tile, tile_grid};

use crate::ink;
use crate::logos::Mark;
use crate::model::{BoardModel, ChipState, Phase, SessionInfo};
use crate::theme::{self, Palette, Rgba};
use crate::ui::state::{Board, DetachQuietly, MenuItem, STATUS_H, Tab, TileMenu, Ui};

/// A small tile's side and the gutter after it, in design px: a session is
/// a medium tile, two of them and the gutter a side.
const UNIT: f32 = 64.0;
const GAP: f32 = 8.0;
/// A group is one medium tile wide, or two when any group has more than
/// two tiles' worth in it (`columns`).
const NARROW: usize = 2;
const WIDE: usize = 4;
/// Kept clear around the screen, and under the traffic lights.
const MARGIN: f32 = 24.0;
const TOP: f32 = 22.0;
/// Between one row of groups and the next.
const ROW_GAP: f32 = 28.0;
/// A live tile's cycle, gpui-metro's own default.
const PERIOD: f32 = 12.0;
/// The mark in a tile's free corner (#187), in design px.
const MARK: f32 = 11.0;
/// A session's source mark, alone in the middle of a front with nothing
/// else on it: Metro's 64 px tile glyph, at this board's tile size.
const SOURCE: f32 = 40.0;

/// The side of the bang a tile wears when it is waiting on a person, in px.
const BANG: f32 = 17.0;

/// The side of the tick a signed-off pull request wears, in px.
const TICK: f32 = 15.0;
/// The side of the auto-merge mark, in px.
const AUTO: f32 = 13.0;
/// Between two marks sharing the corner.
const MARK_GAP: f32 = 6.0;

/// The most letters a group's title runs to before it is cut, per small
/// tile of the group's width: the title is set in one line over the group.
const TITLE_CHARS_PER_UNIT: usize = 6;

/// What a session is working on, as the group it goes under (#162): its
/// Linear issue, or failing that its pull request, or failing that the
/// directory it works in — and there, the seat it sits in (#191) and the
/// name it goes by (#237).
///
/// A ticket or a pull request is a session saying what it is on, and two
/// sessions saying the same thing belong together whatever window they run
/// in. A shared directory says nothing of the kind: one repository holds
/// every piece of work anybody does in it. So where that is all there is,
/// the place breaks the tie — another tab, or another app entirely, is its
/// own heading rather than another tile under a folder's name — and so does
/// the name. Two panes of one tab in one checkout are routinely two pieces
/// of work, and since a session goes by the title Claude keeps for it
/// (#222), the name is that session saying which one it is on.
pub fn work_unit(info: &SessionInfo) -> String {
    if let Some(t) = &info.ticket {
        return format!("issue:{}", t.key);
    }
    if let Some(p) = info.prs.last() {
        return format!("pr:{}", p.url());
    }
    if let Some(r) = info.prs_unanswered.last() {
        return format!("pr:{}", r.url());
    }
    format!("dir:{}@{}@{}", info.cwd, info.group, info.label())
}

/// A group's title: the names its Claude sessions go by (#165) — what
/// `/rename` set, as written, or the session's directory where it has none —
/// each once, in board order.
pub fn section_name<'a>(sessions: impl Iterator<Item = &'a SessionInfo>) -> String {
    let mut names: Vec<String> = Vec::new();
    for info in sessions {
        let name = info.name.trim();
        let name = if name.is_empty() { info.label().to_lowercase() } else { name.to_string() };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join("  ·  ")
}

/// One tile of the start screen, by what it shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// The Linear issue of the group, carried by this session.
    Issue(usize),
    /// A session, as a medium live tile.
    Session(usize),
    /// One of a session's subagents, as a small tile: the session and the
    /// subagent's place among its live ones. The fourth of more than four
    /// counts the rest.
    Agent(usize, usize),
    /// What a session produced: one of its pull requests.
    Pr(usize, usize),
    /// A pull request number GitHub would not answer for (#112).
    Unanswered(usize, usize),
    /// The newest page a session published, when it has no pull request.
    Page(usize),
}

/// The start screen's groups in board order, each with its title and its
/// tiles: the issue once, the sessions each followed by their subagents,
/// then everything they produced, each thing once.
///
/// `agents` is how many subagent tiles a session shows (the settings'
/// [`crate::settings::Settings::agents`]).
pub fn groups(model: &BoardModel, agents: usize) -> Vec<(String, Vec<Kind>)> {
    keyed_groups(model, agents).into_iter().map(|(_, title, tiles)| (title, tiles)).collect()
}

/// [`groups`], each with what it is known by from one poll to the next: its
/// first session's id. Not the work it is the group of (`work_unit`): that
/// changes as the work does — a session that opens a pull request or picks
/// up a Linear issue moves from its directory's group to the issue's — and
/// a group known by it would be dropped and built again each time, where
/// the same group should take the new tile in and push the rest along
/// (#200).
pub fn keyed_groups(model: &BoardModel, agents: usize) -> Vec<(String, String, Vec<Kind>)> {
    let mut units: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, c) in model.chips.iter().enumerate() {
        if c.anim.gone {
            continue;
        }
        let key = work_unit(&c.info);
        match units.iter_mut().find(|(k, _)| *k == key) {
            Some((_, members)) => members.push(i),
            None => units.push((key, vec![i])),
        }
    }
    units
        .into_iter()
        .map(|(_, members)| {
            let unit = model.chips[members[0]].info.session_id.clone();
            let title = section_name(members.iter().map(|&i| &model.chips[i].info));
            let mut tiles = Vec::new();
            if let Some(&i) = members.iter().find(|&&i| model.chips[i].info.ticket.is_some()) {
                tiles.push(Kind::Issue(i));
            }
            for &i in &members {
                tiles.push(Kind::Session(i));
                let live = model.chips[i].subs.iter().filter(|s| !s.anim.gone).count();
                tiles.extend((0..live.min(agents)).map(|k| Kind::Agent(i, k)));
            }
            let mut shown: Vec<String> = Vec::new();
            let mut once = |key: String| {
                let fresh = !shown.contains(&key);
                if fresh {
                    shown.push(key);
                }
                fresh
            };
            // Pull requests in the order they were opened, in three tiers:
            // the ones waiting on a person at the front (#263), then the
            // ones getting on with it, then the ones that have landed
            // (#262). A merged pull request is the only state the board
            // draws that nothing further can happen to — it cannot fail, it
            // cannot be asked for, it is the only one that can be put away
            // (#194) — and a batch of sub-tickets leaves most of its lane
            // merged while one or two still want something (#261). Sorting
            // rather than hiding: the work is still this session's, and
            // inside each tier the order it was opened in survives.
            for tier in 0..=2 {
                for &i in &members {
                    let info = &model.chips[i].info;
                    for (k, p) in info.prs.iter().enumerate() {
                        if pr_rank(p) == tier && once(p.url()) {
                            tiles.push(Kind::Pr(i, k));
                        }
                    }
                }
            }
            for &i in &members {
                let info = &model.chips[i].info;
                for (k, r) in info.prs_unanswered.iter().enumerate() {
                    if once(r.url()) {
                        tiles.push(Kind::Unanswered(i, k));
                    }
                }
                // A page the session published stands whether or not it
                // also opened a pull request (#255). The rule that hid it
                // came from the honeycomb, where a cell has three rows and
                // the output row has to be shared, so the page rides on the
                // pull request's label and only takes the row when there is
                // no pull request (#137). A start screen has no such limit:
                // here one tile is one thing worth opening, which is how
                // every pull request is drawn too — and a session that has
                // both is exactly the one with something to show.
                if let Some(a) = info.artifacts.last() {
                    if once(a.url()) {
                        tiles.push(Kind::Page(i));
                    }
                }
            }
            (unit, title, tiles)
        })
        .collect()
}

/// The queue's groups (#264): what Linear says is yours and has not begun,
/// nearest-to-begun first — what is queued up (`todo`) before what is
/// merely parked (`backlog`) — and inside each the order Linear gave,
/// newest first.
///
/// Grouped by the **canonical** status rather than the team's own name for
/// it: the teams here call one and the same state `Backlog`, `📂 할 일` and
/// `Todo`, and three headings for two states would say nothing. The team's
/// own word is still on each tile's foot, where it is the one thing the
/// heading does not already say.
pub fn todo_groups(todo: &[crate::ticket::Ticket], model: &BoardModel) -> Vec<(String, String, Vec<TileKey>)> {
    use crate::ticket::Status;
    const ORDER: [Status; 2] = [Status::Todo, Status::Backlog];
    ORDER
        .iter()
        .filter_map(|&status| {
            let keys: Vec<TileKey> = todo
                .iter()
                .filter(|t| t.status == Some(status))
                .filter(|t| !on_the_board(model, &t.key))
                .map(|t| TileKey::Todo(t.key.clone()))
                .collect();
            let title = status.short().to_lowercase();
            (!keys.is_empty()).then(|| (title.clone(), title, keys))
        })
        .collect()
}

/// Whether the board is already drawing this ticket, in which case it is
/// not waiting to be picked up whatever column Linear has it in (#264).
///
/// `DEV-6533` is why: Linear still called it `Backlog` while a session on
/// this machine had eight pull requests open against it. A running session
/// is the stronger word; a workflow state is only as current as the last
/// person to drag it.
fn on_the_board(model: &BoardModel, key: &str) -> bool {
    model.live().any(|c| c.info.ticket.as_ref().is_some_and(|t| t.key == key))
}

/// How many small tiles wide every group is: narrow — one medium tile, so
/// groups of one or two things stand close — unless some group holds more
/// than two medium tiles' worth, which would make it a tall column (#173),
/// or holds a wide tile (#216), which is two medium tiles across and has
/// nowhere to go in a group one tile wide (#230).
pub fn columns(model: &BoardModel, groups: &[(String, Vec<Kind>)]) -> usize {
    let worth = |kinds: &Vec<Kind>| {
        let small = kinds.iter().filter(|k| matches!(k, Kind::Agent(..))).count();
        kinds.len() - small + small.div_ceil(4)
    };
    let holds_wide = |kinds: &Vec<Kind>| {
        kinds.iter().filter_map(|k| TileKey::of(k, model)).any(|k| size_of(&k, model) == TileSize::Wide)
    };
    if groups.iter().any(|(_, k)| worth(k) > 2 || holds_wide(k)) { WIDE } else { NARROW }
}

/// A tile's size as the group can actually hold it: a wide tile needs two
/// medium tiles' room, and a group only one tile wide has none to give.
/// [`columns`] widens every group when one of them holds a wide tile, so
/// this is the guard rather than the rule — a tile drawn wider than its
/// group overruns the group beside it (#230).
fn fits(size: TileSize, columns: usize) -> TileSize {
    match size {
        TileSize::Wide if columns < WIDE => TileSize::Medium,
        size => size,
    }
}

/// Between one group and the next, and the height of a group's title row:
/// nsh-metro's own.
const GROUP_GAP: f32 = nsh_metro::tile::GROUP_GAP;
const GROUP_HEADER: f32 = nsh_metro::tile::GROUP_HEADER;

/// How many groups `columns` small tiles wide stand side by side in `room`
/// design px: as many as fit, never more than `most` — the settings'
/// ceiling (#178, #287) — and always one.
pub fn groups_per_row(room: f32, columns: usize, most: usize) -> usize {
    let (group, gap) = (group_width(columns), GROUP_GAP);
    (((room + gap) / (group + gap)).floor() as usize).clamp(1, most.max(1))
}

/// How many small tiles wide the queue's one group is: as many as the
/// window holds, in whole medium tiles, and never fewer than a wide tile's
/// two (#264). The board's groups are columns, one per piece of work
/// (#173); a queue is a single list, so its group is the row itself and the
/// tiles wrap inside it.
pub fn across(room: f32) -> usize {
    let whole = (((room + GAP) / (UNIT + GAP)).floor() as usize).max(WIDE);
    whole - whole % 2
}

/// One group's width in design px, `columns` small tiles across.
fn group_width(columns: usize) -> f32 {
    columns as f32 * UNIT + columns.saturating_sub(1) as f32 * GAP
}

/// How far in from the margin the start screen sits so its widest row is
/// centred in `room` (#179): `groups` in all, `per_row` to a row. Nothing
/// when the row fills the room.
pub fn centring(room: f32, columns: usize, groups: usize, per_row: usize) -> f32 {
    let k = per_row.min(groups).max(1) as f32;
    let row = k * group_width(columns) + (k - 1.0) * GROUP_GAP;
    ((room - row) / 2.0).max(0.0)
}

/// `text` cut to `n` characters, with an ellipsis if it was longer.
fn clip(text: &str, n: usize) -> String {
    if text.chars().count() <= n { text.to_string() } else { format!("{}…", text.chars().take(n - 1).collect::<String>()) }
}

/// Where in its cycle a session's tile starts, from its id: every tile
/// keeps its own clock, so a screen of them never turns in step.
fn phase_of(info: &SessionInfo) -> f32 {
    let mut h: u32 = 2_166_136_261;
    for b in info.session_id.bytes() {
        h = (h ^ b as u32).wrapping_mul(16_777_619);
    }
    (h % 1000) as f32 / 1000.0
}

/// How long ago `started` was, short: `40m`, `3h 05m`, `2d`. `started` is
/// whatever the session file said, seconds or milliseconds.
fn running_for(started: u64) -> Option<String> {
    let started = if started > 100_000_000_000 { started / 1000 } else { started };
    // Before 2001 is not a start time anybody wrote down; the sandbox's
    // sessions carry a placeholder.
    if started < 1_000_000_000 {
        return None;
    }
    let secs = crate::usage::now_secs().checked_sub(started)?;
    let (m, h, d) = (secs / 60, secs / 3600, secs / 86_400);
    Some(if d > 0 {
        format!("{d}d")
    } else if h > 0 {
        format!("{h}h {:02}m", m % 60)
    } else {
        format!("{m}m")
    })
}

/// The back of a session's tile: what it is up to, a line large and a few
/// small. Waiting, what for; working, what its subagents are on, or where
/// it works on its own; idle, where it is and how long it has been up.
fn back_lines(info: &SessionInfo, chip: &ChipState) -> (String, Vec<String>) {
    let place = info.short_cwd();
    match info.phase() {
        Phase::NeedsUser => {
            let mut small: Vec<String> = info.waiting_for.iter().map(|w| w.to_lowercase()).collect();
            small.push(place);
            ("needs you".into(), small)
        }
        Phase::Working => {
            let busy: Vec<String> = chip
                .subs
                .iter()
                .filter(|x| !x.anim.gone && x.info.running)
                .map(|x| {
                    let what = x.info.description.trim();
                    if what.is_empty() { x.info.label().to_lowercase() } else { what.to_lowercase() }
                })
                .collect();
            if busy.is_empty() {
                (place, vec!["on its own".into()])
            } else {
                (format!("{} at work", busy.len()), busy.into_iter().take(3).collect())
            }
        }
        Phase::Idle => (place, running_for(info.started_at).map(|up| vec![format!("up {up}")]).unwrap_or_default()),
    }
}

/// Whether a pull request can be put away (#194): only one that has landed.
///
/// Everything else is work in flight, and the board is for work in flight —
/// a draft, an open one, a red one and even a closed one can still change
/// what they say, so hiding them would be hiding the board from itself.
pub fn can_put_away(p: &crate::pr::Pr) -> bool {
    p.look() == crate::pr::Look::Merged
}

/// Takes the pull requests somebody put away out of a snapshot (#194), by
/// url: a number belongs to its repository, and two repositories have a #1.
pub fn without_dismissed(list: &mut [SessionInfo], dismissed: &[String]) {
    if dismissed.is_empty() {
        return;
    }
    for s in list.iter_mut() {
        s.prs.retain(|p| !dismissed.iter().any(|d| *d == p.url()));
    }
}

const WHITE: Rgba = Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

/// The colours of the board the tiles stand on.
#[derive(Clone, Copy)]
struct Inks {
    pal: Palette,
    accent: Rgba,
}

impl Inks {
    /// A tile's fill and the ink on it. A board that prints has one ink
    /// (#146): every tile is that ink, lettered in the paper.
    fn on(self, fill: Rgba) -> (Rgba, Rgba) {
        if self.pal.screened {
            return (self.pal.ink, self.pal.bg);
        }
        // White on the accent, which is what Metro sets on it whatever the
        // accent is; everything else is worked out against its own fill.
        let ink = if fill == self.accent { WHITE } else { ink::legible(WHITE, fill, self.pal) };
        (fill, ink)
    }

    /// Working tiles wear the board's chip colour; one waiting on you is the
    /// one in the accent; an idle one goes grey (#161).
    ///
    /// The accent is the session's own voice (#188). A pull request with red
    /// checks wants a person too, and the comb's cell had to say so — there
    /// the pull request is a row *inside* the cell, and the cell's colour is
    /// the only thing that carries across the board. On a start screen it is
    /// a tile of its own, already alarm-coloured and lettered `fail`, so the
    /// session saying it again only put the loudest colour on a tile whose
    /// own word is `idle`, while the status bar counted nobody waiting.
    fn session(self, info: &SessionInfo) -> Rgba {
        match info.phase() {
            Phase::NeedsUser => self.accent,
            Phase::Working => self.pal.chip,
            Phase::Idle => self.quiet(),
        }
    }

    fn quiet(self) -> Rgba {
        theme::lerp(self.pal.bg, self.pal.ink, 0.32)
    }
}

/// A tile by what it is of, rather than by where it sits in the board's
/// lists: a tile keeps its key from one poll to the next while the indices
/// under it shift, so its faces and its press look it up again each time.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TileKey {
    Issue(String),
    Session(String),
    Agent(String, usize),
    Pr(String),
    Unanswered(String),
    Page(String),
    /// A Linear ticket on the queue page, which no session is on (#264).
    Todo(String),
}

impl TileKey {
    fn of(kind: &Kind, model: &BoardModel) -> Option<TileKey> {
        let info = |i: usize| model.chips.get(i).map(|c| &c.info);
        Some(match *kind {
            Kind::Issue(i) => TileKey::Issue(info(i)?.ticket.as_ref()?.key.clone()),
            Kind::Session(i) => TileKey::Session(info(i)?.session_id.clone()),
            Kind::Agent(i, k) => TileKey::Agent(info(i)?.session_id.clone(), k),
            Kind::Pr(i, k) => TileKey::Pr(info(i)?.prs.get(k)?.url()),
            Kind::Unanswered(i, k) => TileKey::Unanswered(info(i)?.prs_unanswered.get(k)?.url()),
            Kind::Page(i) => TileKey::Page(info(i)?.artifacts.last()?.url()),
        })
    }

    fn id(&self) -> String {
        match self {
            TileKey::Issue(k) => format!("i-{k}"),
            TileKey::Session(s) => format!("s-{s}"),
            TileKey::Agent(s, k) => format!("a-{s}-{k}"),
            TileKey::Pr(u) => format!("p-{u}"),
            TileKey::Unanswered(u) => format!("u-{u}"),
            TileKey::Page(u) => format!("g-{u}"),
            TileKey::Todo(k) => format!("t-{k}"),
        }
    }

}

/// What a pull request's tile says at its foot. While it is open the word
/// is where its review stands rather than the word `open`, which said the
/// same thing on every one of them (#217): signed off, out for review, or
/// nobody asked yet — and that last one is the board asking *you* (#218).
fn pr_word(p: &crate::pr::Pr) -> String {
    use crate::pr::Look;
    match p.look() {
        Look::Open if p.approved => "approved".into(),
        Look::Open if p.asked => "in review".into(),
        // Quiet for a reason: it is waiting on the pull request underneath
        // it rather than on anybody here (#220).
        Look::Open if p.stacked => "stacked".into(),
        Look::Open => "no reviewer".into(),
        look => look.short().to_lowercase(),
    }
}

/// Whether a pull request wears the tick: review has signed it off and it
/// has not landed or been closed, where the sign-off is history rather than
/// something to act on (#116, #217).
fn signed_off(p: &crate::pr::Pr) -> bool {
    p.approved && !matches!(p.state, crate::pr::State::Merged | crate::pr::State::Closed)
}

/// The grid's name for a tile. A tile's faces are built when it first
/// appears, so one that changes size has to be a new tile to the grid: the
/// size rides in the name, and the wide one swings open where the square
/// one stood (#216).
fn tile_id(key: &TileKey, size: TileSize) -> String {
    if size == TileSize::Wide { format!("{}-wide", key.id()) } else { key.id() }
}

/// Whether a tile is waiting on a person: a session that needs an answer,
/// a pull request whose checks failed and have finished failing (#235), one
/// review has signed off and is only waiting to be let in (#226), and one
/// nobody has been asked to look at (#218). It is one question so that the
/// **three** ways the board says it — the sign in the corner (#219), the
/// wide tile (#216) and where the tile stands in its group (#263) — can
/// never disagree.
fn wants_me(key: &TileKey, model: &BoardModel) -> bool {
    match key {
        TileKey::Session(id) => model.live().any(|c| c.info.session_id == *id && c.info.phase() == Phase::NeedsUser),
        TileKey::Pr(_) => pr_of(model, key).is_some_and(pr_wants_me),
        _ => false,
    }
}

/// The pull request half of [`wants_me`], asked of the pull request itself
/// so that the group's order can ask it without a tile to look up (#263).
fn pr_wants_me(p: &crate::pr::Pr) -> bool {
    use crate::pr::Look;
    // Checks in flight: the answer is not in yet, so neither is your turn
    // (#235). The tile is already wearing the busy colour.
    if p.running() {
        return false;
    }
    match p.look() {
        // Red checks are nobody else's to fix.
        Look::Failing => true,
        // Signed off and open: nobody else is going to press the button
        // (#226) — unless it is stacked, where the button belongs to the
        // pull request underneath (#227), or auto-merge is on, where nobody
        // has to press it (#239).
        Look::Open => p.unasked() || (p.approved && !p.stacked && !p.auto),
        // Going in by itself (#231), already in, abandoned, or not asking
        // yet. A landed pull request can still be put away (#194), but that
        // is a right-click when it suits you rather than something the
        // board asks for (#232).
        Look::Merging | Look::Merged | Look::Closed | Look::Draft => false,
    }
}

/// Where a pull request stands among its group's: the ones wanting a person
/// first, then the ones getting on with it, then the ones that have landed
/// (#262, #263).
///
/// Three tiers rather than a sort, so that **inside** each tier the order a
/// lane was opened in survives — a stack reads bottom-up and shuffling it
/// by state would lose that.
fn pr_rank(p: &crate::pr::Pr) -> u8 {
    if pr_wants_me(p) {
        0
    } else if p.look() == crate::pr::Look::Merged {
        2
    } else {
        1
    }
}

/// The pull request a tile is of, if it is one and the board still has it.
fn pr_of<'a>(model: &'a BoardModel, key: &TileKey) -> Option<&'a crate::pr::Pr> {
    let TileKey::Pr(url) = key else { return None };
    model.live().flat_map(|c| c.info.prs.iter()).find(|p| p.url() == *url)
}

/// How much room a tile takes. What wants you is twice as wide — two
/// across, one down — so the work that is waiting on a person is shaped
/// unlike the work that is not (#216). A subagent's tile is small;
/// everything else is a square.
///
/// The sign and the width are the same question asked twice (`wants_me`),
/// and nothing is one without the other: a landed pull request used to be
/// the exception and now asks for neither (#229, #232).
fn size_of(key: &TileKey, model: &BoardModel) -> TileSize {
    match key {
        TileKey::Agent(..) => TileSize::Small,
        _ if wants_me(key, model) => TileSize::Wide,
        _ => TileSize::Medium,
    }
}

/// One face of a medium tile: a corner mark, a large line, small lines under
/// it, and the tile's title at the bottom-left where Metro keeps it.
#[derive(Clone, Debug, PartialEq, Default)]
struct Face {
    corner: Option<String>,
    /// A signed-off pull request's tick, drawn in the corner (#217, #221).
    tick: bool,
    /// Waiting on a person: the bang, drawn in the corner (#219, #223).
    bang: bool,
    /// Auto-merge is on: the mark that says it goes in by itself (#239).
    auto: bool,
    big: String,
    small: Vec<String>,
    title: String,
    foot: Option<String>,
}

/// Everything a tile shows, looked up from the board by its key.
#[derive(Clone, Debug, PartialEq)]
struct Shows {
    fill: Rgba,
    ink: Rgba,
    front: Face,
    /// A session's back face: it is live.
    back: Option<Face>,
    mark: Option<Mark>,
    /// A session's source — the app it runs in, or Claude where it sits in
    /// none — set large in the middle of a front with nothing else to say.
    source: Option<Mark>,
    /// A small tile: a subagent's name, or `+n` for the rest.
    agent: Option<(String, bool)>,
}

/// What a press on a tile does, once the grid has swung away.
enum Press {
    Session(String),
    Link { label: String, first: Option<String>, then: Option<String>, what: &'static str },
}

/// What a right-click on a tile offers, if anything (#194, #265, #268): a
/// landed pull request can be put away; a ticket nobody has started can be
/// started, and its number taken.
///
/// The heavier thing first — it is why the menu is there — and the one that
/// only moves a few letters after it.
fn menu_of(b: &Board, key: &TileKey) -> Option<(String, Vec<MenuItem>)> {
    match key {
        TileKey::Pr(url) => {
            let p = b.model.live().flat_map(|c| c.info.prs.iter()).find(|p| p.url() == *url).filter(|p| can_put_away(p))?;
            Some((p.label(), vec![MenuItem::PutAway(p.url())]))
        }
        TileKey::Todo(k) => {
            let t = b.todo.iter().find(|t| t.key == *k)?;
            Some((t.label(), vec![MenuItem::NewWork(t.key.clone()), MenuItem::Copy(t.key.clone())]))
        }
        _ => None,
    }
}

fn press_of(b: &Board, key: &TileKey) -> Option<Press> {
    let infos = || b.model.live().map(|c| &c.info);
    Some(match key {
        TileKey::Session(s) | TileKey::Agent(s, _) => Press::Session(s.clone()),
        TileKey::Issue(k) => {
            let t = infos().filter_map(|i| i.ticket.as_ref()).find(|t| t.key == *k)?;
            Press::Link { label: t.label(), first: t.app_url(), then: t.url(), what: "Linear issue" }
        }
        TileKey::Pr(u) => {
            let p = infos().flat_map(|i| i.prs.iter()).find(|p| p.url() == *u)?;
            Press::Link { label: p.label(), first: None, then: Some(p.url()), what: "pull request" }
        }
        TileKey::Unanswered(u) => {
            let r = infos().flat_map(|i| i.prs_unanswered.iter()).find(|r| r.url() == *u)?;
            Press::Link { label: format!("#{}", r.number), first: None, then: Some(r.url()), what: "pull request" }
        }
        TileKey::Page(u) => {
            let a = infos().flat_map(|i| i.artifacts.iter()).find(|a| a.url() == *u)?;
            Press::Link { label: a.label(), first: None, then: Some(a.url()), what: "page" }
        }
        // Where the board's issue tile goes: the app first, the web after
        // (#60).
        TileKey::Todo(k) => {
            let t = b.todo.iter().find(|t| t.key == *k)?;
            Press::Link { label: t.label(), first: t.app_url(), then: t.url(), what: "Linear issue" }
        }
    })
}

/// The inks the tiles are painted in now.
fn inks_of(b: &Board) -> Inks {
    let pal = b.palette();
    let accent = if b.settings.theme == crate::settings::BoardTheme::Orange {
        pal.ink
    } else {
        Rgba::from(untracked(metro_palette).accent)
    };
    Inks { pal, accent }
}

/// What the tile `key` shows, or `None` once it is no longer on the board.
fn shows(b: &Board, key: &TileKey) -> Option<Shows> {
    // The queue's tickets are nobody's session, so they are not in the
    // model at all — but they are drawn as the board's own issue tiles
    // are, out of the one function both ask (#264).
    if let TileKey::Todo(k) = key {
        return b.todo.iter().find(|t| t.key == *k).map(|t| ticket_shows(t, inks_of(b)));
    }
    shows_in(&b.model, inks_of(b), b.settings.agents(), key)
}

/// A Linear ticket as a tile: the key large, the title under it, and the
/// team's own name for the state at its foot.
///
/// One function for both pages, so a ticket reads the same whether a
/// session is on it or it is still waiting to be picked up (#264).
fn ticket_shows(t: &crate::ticket::Ticket, inks: Inks) -> Shows {
    let (fill, ink) = inks.on(ink::floor_color(ink::ticket_color(inks.pal), inks.pal));
    let state = if t.state_name.is_empty() {
        t.status.map(|st| st.short().to_lowercase()).unwrap_or_default()
    } else {
        t.state_name.to_lowercase()
    };
    let front = Face { big: t.label(), small: wrap_lines(&t.title), foot: Some(state), ..Face::default() };
    Shows { fill, ink, front, back: None, mark: Some(Mark::Linear), source: None, agent: None }
}

/// [`shows`], from the model and the inks themselves.
fn shows_in(model: &BoardModel, inks: Inks, cap: usize, key: &TileKey) -> Option<Shows> {
    let chip_of = |id: &str| model.chips.iter().find(|c| c.info.session_id == id && !c.anim.gone);
    let infos = || model.live().map(|c| &c.info);
    let plain = |fill: Rgba, ink: Rgba, front: Face, mark: Option<Mark>| Shows {
        fill,
        ink,
        front,
        back: None,
        mark,
        source: None,
        agent: None,
    };
    Some(match key {
        TileKey::Session(id) => {
            let chip = chip_of(id)?;
            let info = &chip.info;
            let (fill, ink) = inks.on(inks.session(info));
            let running = chip.subs.iter().filter(|x| !x.anim.gone && x.info.running).count();
            // The bang and the count want the same corner, and the bang is
            // the one with something to ask.
            let bang = info.phase() == Phase::NeedsUser;
            let corner = (!bang && running > 0).then(|| running.to_string());
            let name = info.label();
            let (big, small) = back_lines(info, chip);
            Shows {
                fill,
                ink,
                front: Face {
                    corner,
                    bang,
                    title: name.clone(),
                    foot: Some(info.phase().label().to_lowercase()),
                    ..Face::default()
                },
                back: Some(Face { big, small, title: name, ..Face::default() }),
                // Where it runs, in the same mark the cell wore (#123).
                mark: info.seat.as_ref().and_then(|s| Mark::host(s.host)),
                source: Some(info.seat.as_ref().and_then(|s| Mark::host(s.host)).unwrap_or(Mark::Claude)),
                agent: None,
            }
        }
        TileKey::Agent(id, k) => {
            let chip = chip_of(id)?;
            let agents: Vec<_> = chip.subs.iter().filter(|x| !x.anim.gone).collect();
            let n = agents.len();
            let agent = agents.get(*k)?;
            let over = *k + 1 == cap && n > cap;
            let base = if inks.pal.screened { inks.pal.ink } else { inks.pal.chip };
            // A finished one is the colour given back to the board.
            let fill = if over || agent.info.running { base } else { theme::lerp(inks.pal.bg, base, 0.45) };
            let ink = if inks.pal.screened { inks.pal.bg } else { ink::legible(WHITE, fill, inks.pal) };
            let text = if over { format!("+{}", n - (cap - 1)) } else { agent.info.label().to_lowercase() };
            Shows { agent: Some((text, over)), ..plain(fill, ink, Face::default(), None) }
        }
        TileKey::Issue(k) => {
            let t = infos().filter_map(|i| i.ticket.as_ref()).find(|t| t.key == *k)?;
            ticket_shows(t, inks)
        }
        // The queue's tickets are not in the model; `shows` answers for
        // them before it ever gets here (#264).
        TileKey::Todo(_) => return None,
        TileKey::Pr(u) => {
            let p = infos().flat_map(|i| i.prs.iter()).find(|p| p.url() == *u)?;
            let (fill, ink) = inks.on(ink::pr_fill(p, inks.pal));
            let front = Face {
                // The bang a session waiting on you wears, worn by a pull
                // request waiting on you too (#219); a tick where there is
                // nothing to do but the sign-off to show.
                bang: wants_me(key, model),
                tick: signed_off(p),
                // Nothing to promise once it is in or abandoned.
                auto: p.auto && !matches!(p.state, crate::pr::State::Merged | crate::pr::State::Closed),
                big: p.label(),
                small: wrap_lines(&p.title),
                foot: Some(pr_word(p)),
                ..Face::default()
            };
            plain(fill, ink, front, Some(Mark::GitHub))
        }
        TileKey::Unanswered(u) => {
            let r = infos().flat_map(|i| i.prs_unanswered.iter()).find(|r| r.url() == *u)?;
            let (fill, ink) = inks.on(inks.quiet());
            let front = Face { big: format!("#{}", r.number), foot: Some("github did not answer".into()), ..Face::default() };
            plain(fill, ink, front, Some(Mark::GitHub))
        }
        TileKey::Page(u) => {
            let a = infos().flat_map(|i| i.artifacts.iter()).find(|a| a.url() == *u)?;
            let (fill, ink) = inks.on(ink::floor_color(ink::artifact_color(inks.pal), inks.pal));
            let front = Face { big: a.label(), small: wrap_lines(&a.title), foot: Some("published".into()), ..Face::default() };
            plain(fill, ink, front, Some(Mark::Artifact))
        }
    })
}

/// How the start screen is set out: how wide a group is, how many stand in
/// a row and where the screen stands. All of it moves with the board — a
/// group outgrowing one tile's width widens every group (#173) — and what
/// moves slides there; only the zoom builds the screen again.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    columns: usize,
    per_row: usize,
    inset: f32,
}

fn frame_of(b: &Board) -> Frame {
    let zoom = b.layout.zoom;
    // A window is not a screen: the groups that fit across it make a row,
    // and the rest go on in rows below (#177).
    let room = b.window.0 / zoom.max(0.1) - 2.0 * MARGIN;
    let groups = groups(&b.model, b.settings.agents());
    let columns = columns(&b.model, &groups);
    frame_in(b.tab, room, columns, groups.len(), b.settings.per_row())
}

/// [`frame_of`] from the measurements themselves: the window's `room` in
/// design px, how many small tiles wide a board group is, how many groups
/// the board has and the most a row may hold.
fn frame_in(tab: Tab, room: f32, columns: usize, groups: usize, most: usize) -> Frame {
    let per_row = groups_per_row(room, columns, most);
    if tab == Tab::Todo {
        // The queue stands **where the board stands** (#264): the same left
        // edge and the same width, so the pivot title does not move when
        // the tab does and a tile on one tab lines up with a tile on the
        // other. It is measured against a **full** row rather than the row
        // the board happens to have, because how wide the queue is drawn is
        // not the board's business — an empty board would otherwise squeeze
        // it into a column two tiles across.
        let inset = centring(room, columns, per_row, per_row);
        return Frame { columns: across(room - 2.0 * inset), per_row: 1, inset };
    }
    // On a wide window the screen stands in the middle (#179).
    let inset = centring(room, columns, groups, per_row);
    Frame { columns, per_row, inset }
}

/// One group as the screen shows it: its title and its tiles' keys.
#[derive(Clone, Debug, PartialEq)]
struct Group {
    title: String,
    /// Each tile and the room it takes: the size is part of what the group
    /// shows, so a session that starts waiting re-packs its group (#216).
    tiles: Vec<(TileKey, TileSize)>,
}

fn group_of(b: &Board, unit: &str, columns: usize) -> Option<Group> {
    let (title, keys) = match b.tab {
        Tab::Start => {
            let (_, title, kinds) = keyed_groups(&b.model, b.settings.agents()).into_iter().find(|(u, ..)| u == unit)?;
            (title, kinds.iter().filter_map(|k| TileKey::of(k, &b.model)).collect::<Vec<_>>())
        }
        Tab::Todo => {
            let (_, title, keys) = todo_groups(&b.todo, &b.model).into_iter().find(|(u, ..)| u == unit)?;
            (title, keys)
        }
    };
    Some(Group {
        // One short of the room: the last group of a row wraps instead.
        title: clip(&title, columns * TITLE_CHARS_PER_UNIT - 1),
        tiles: keys
            .into_iter()
            .map(|k| {
                let size = fits(size_of(&k, &b.model), columns);
                (k, size)
            })
            .collect(),
    })
}

/// Puts a tab up (#264). The screen turns back in as it does after a tile's
/// press (#176), so the other tab's tiles arrive rather than appear.
pub fn show_tab(b: &mut Board, tab: Tab) {
    if b.tab != tab {
        b.tab = tab;
        b.tiles_replay += 1;
    }
}

/// What the screen says when the tab it is on has nothing on it.
fn nothing_here(b: &Board) -> &'static str {
    match b.tab {
        Tab::Start => "no claude code sessions",
        // Two different silences, and nowhere else to tell them apart
        // (#244): an empty queue and a board that was never given a key.
        Tab::Todo if b.todo_error == Some(crate::inbox::Error::NoKey) => "no linear api key",
        Tab::Todo => "nothing waiting to be picked up",
    }
}

/// The tiles view: a page header and the start screen under it, scrolling
/// in the space above the status bar.
pub fn start_screen(ui: Ui) -> AnyElement {
    let zoom = ui.memo(|b| (b.layout.zoom * 1000.0).round() as i32);
    // Bumped after a tile's press, so the screen turns back in (#176).
    let replay = signal(0usize);
    {
        let r = ui.memo(|b| b.tiles_replay);
        effect(move || {
            let r = r.get();
            untracked(|| replay.set(r));
        });
    }
    let bg = ui.clone();
    scroll()
        .flex_1()
        // No fading edge here (#282): the bottom row fading into the status
        // bar read as the bar itself turning into a gradient.
        .bg(move || bg.read(|b| theme::hsla(b.palette().bg)))
        // A press on the bare screen moves the window, as on gpui (#166);
        // the tiles keep their own presses.
        .window_drag(true)
        .child(view().window_drag(true).child(dynamic(move || screen(ui.clone(), zoom.get() as f32 / 1000.0, replay))))
        .into_element()
}

fn screen(ui: Ui, z: f32, replay: Signal<usize>) -> AnyElement {
    let frame = ui.memo(frame_of);
    let (tile_unit, gap) = (UNIT * z, GAP * z);
    let group_w = move || group_width(frame.get().columns) * z;
    let row_w = move || {
        let f = frame.get();
        f.per_row as f32 * group_w() + (f.per_row as f32 - 1.0) * GROUP_GAP * z
    };
    // The two tabs as Metro pivot titles (#264): the one that is up in
    // ink, the other in the subtle grey, both the same size — a pivot says
    // where you are by weight of colour, not by a box round it. A press
    // turns the screen over to the other, as `1` and `2` do.
    let header = {
        let ui = ui.clone();
        view().flex_row().items_end().gap(px(18. * z)).children(Tab::ALL.map(move |(tab, title)| {
            let (pick, on) = (ui.clone(), ui.clone());
            view()
                .flex_shrink_0()
                .cursor_pointer()
                .on_press(move || pick.update(|b| show_tab(b, tab)))
                .child(
                    label(title)
                        .text_size(px(size::HUGE * z))
                        .font_weight(LIGHT)
                        .line_height(nsh_core::LineHeight::Points(px((size::HUGE + 8.) * z)))
                        .text_color(move || {
                            let metro = metro_palette();
                            if on.read(|b| b.tab) == tab { metro.foreground } else { metro.subtle }
                        }),
                )
        }))
    };
    let units = ui.memo(|b| match b.tab {
        Tab::Start => keyed_groups(&b.model, b.settings.agents()).into_iter().map(|(unit, ..)| unit).collect::<Vec<_>>(),
        Tab::Todo => todo_groups(&b.todo, &b.model).into_iter().map(|(unit, ..)| unit).collect::<Vec<_>>(),
    });
    // The group whose tile was just pressed: it swings away on its own, the
    // tapped tile last, and every other group swings away with it, as the
    // start screen did when it was one grid (#176).
    let tapped: Signal<Option<String>> = signal(None);
    {
        // The screen comes back in after the press has landed — and only
        // then: a memo, since a poll changes the board without a press.
        let landed = ui.memo(|b| b.tiles_replay);
        effect(move || {
            landed.get();
            untracked(|| tapped.set(None));
        });
    }
    let groups = {
        let ui = ui.clone();
        each(
            move || units.get(),
            |unit: &String| unit.clone(),
            move |unit, at| {
                let unit = untracked(|| unit.get());
                let at = untracked(|| at.get());
                // Where the turnstile's hinge stands for this group: taken as
                // the screen is when the group is built.
                let f = untracked(|| frame.get());
                let hinge = (MARGIN + f.inset) * z + (at % f.per_row) as f32 * (untracked(group_w) + GROUP_GAP * z);
                let columns = ui.memo(|b| frame_of(b).columns);
                group(ui.clone(), unit, columns, (tile_unit, gap), z, hinge, replay, tapped)
            },
        )
    };
    let empty = units;
    view()
        .pt(px(TOP * z))
        .pb(px(MARGIN * z))
        .pr(px(MARGIN * z))
        .pl(move || px(frame.get().inset * z))
        .child(view().pt(px(12. * z)).pb(px(20. * z)).px(px(MARGIN * z)).child(view().ml(px(-3. * z)).child(header)))
        .child(when(move || empty.get().is_empty(), {
            let ui = ui.clone();
            move || {
                let words = ui.clone();
                view().pl(px(MARGIN * z)).child(
                    label(move || SharedString::from(words.read(nothing_here)))
                        .text_size(px(size::NORMAL * z))
                        .text_color(move || metro_palette().subtle),
                )
            }
        }))
        // The groups wrap at `per_row` to a line, as the rows of grids did
        // (#177); a group that comes or goes moves the ones after it along,
        // and the rest stay where they are.
        .child(view().pl(px(MARGIN * z)).child(
            view().flex_row().flex_wrap().items_start().w(move || px(row_w())).gap_x(px(GROUP_GAP * z)).gap_y(px(ROW_GAP * z)).child(groups),
        ))
        .into_element()
}

/// One group: its title over its tiles. A grid of its own, so a tile that
/// comes or goes reflows its group as nsh-metro does it — the new one swings
/// open in place, the rest slide over — and the screen is not built again.
#[allow(clippy::too_many_arguments)]
fn group(
    ui: Ui,
    unit: String,
    columns: Memo<usize>,
    metrics: (f32, f32),
    z: f32,
    hinge: f32,
    replay: Signal<usize>,
    tapped: Signal<Option<String>>,
) -> View {
    let (unit_px, gap) = metrics;
    let shown = {
        let unit = unit.clone();
        ui.memo(move |b| group_of(b, &unit, frame_of(b).columns))
    };
    // Every other group swings away while a tile of this one is pressed.
    let leave = signal(false);
    {
        let unit = unit.clone();
        effect(move || {
            let away = tapped.get().is_some_and(|t| t != unit);
            untracked(|| leave.set(away));
        });
    }
    let grid = tile_grid()
        .live_columns(move || columns.get())
        .metrics(unit_px, gap)
        .turnstile(true)
        .replay(replay.read_only())
        .leave(leave.read_only())
        // The moment a tile of this group is tapped, the others start to
        // swing away with it.
        .on_tap({
            let unit = unit.clone();
            move || tapped.set(Some(unit.clone()))
        })
        .hinge(hinge)
        .source({
            let memos = TileMemos::new();
            move || {
                let tiles = shown.get().map(|g| g.tiles).unwrap_or_default();
                let keys: Vec<TileKey> = tiles.iter().map(|(k, _)| k.clone()).collect();
                memos.keep(&keys);
                tiles
                    .into_iter()
                    .map(|(k, size)| tile_for(ui.clone(), k.clone(), size, memos.of(&ui, &k), unit_px, gap, z))
                    .collect()
            }
        });
    // A group that the layout moves — one came in ahead of it, or the group
    // above grew a row — slides to its new place the way a tile slides
    // inside a grid, instead of jumping there (#199).
    let (dx, dy) = (animated_value(0.), animated_value(0.));
    let seen: Rc<std::cell::Cell<Option<(f32, f32)>>> = Rc::default();
    view()
        .flex_shrink_0()
        .bind_translate_x(&dx)
        .bind_translate_y(&dy)
        .on_layout(move |r: &Bounds<Points>| {
            let at = (f32::from(r.origin.x), f32::from(r.origin.y));
            let Some(was) = seen.replace(Some(at)) else { return };
            let (ox, oy) = (was.0 - at.0, was.1 - at.1);
            if ox.abs() < 0.5 && oy.abs() < 0.5 {
                return;
            }
            dx.set(ox);
            dy.set(oy);
            if nsh_metro::theme::reduced_motion() {
                dx.set(0.);
                dy.set(0.);
            } else {
                let _ = dx.timing(0., nsh_metro::tile::REFLOW, nsh_metro::motion::EXP6_OUT);
                let _ = dy.timing(0., nsh_metro::tile::REFLOW, nsh_metro::motion::EXP6_OUT);
            }
        })
        // The title runs on over the gap to the next group, as nsh-metro's
        // own group headers do; `clip` has already kept it short of the
        // next one's.
        .child(
            view().relative().h(px(GROUP_HEADER * z)).child(
                label(move || SharedString::from(shown.get().map(|g| g.title.to_lowercase()).unwrap_or_default()))
                    .absolute()
                    .left_0()
                    .top_0()
                    .number_of_lines(1u32)
                    .text_size(px(size::MEDIUM_LARGE * z))
                    .font_weight(SEMILIGHT)
                    .text_color(move || metro_palette().foreground),
            ),
        )
        .child(grid)
}

/// The tile for one of the start screen's things, pressing as what it
/// shows: a session (or its subagent) jumps to its terminal, an issue
/// opens in Linear, a pull request or a page in the browser. The grid
/// swings away first and the press lands after.
fn tile_for(ui: Ui, key: TileKey, size: TileSize, data: Memo<Option<Shows>>, unit: f32, gap: f32, z: f32) -> Tile {
    let initial = ui.peek(|b| shows(b, &key));
    let live = initial.as_ref().is_some_and(|s| s.back.is_some());
    let phase = match &key {
        TileKey::Session(id) => ui.peek(|b| b.model.chips.iter().find(|c| c.info.session_id == *id).map(|c| phase_of(&c.info))),
        _ => None,
    };
    let press = {
        let (ui, key) = (ui.clone(), key.clone());
        move || {
            match ui.peek(|b| press_of(b, &key)) {
                Some(Press::Session(id)) => ui.activate_session(&id),
                Some(Press::Link { label, first, then, what }) => ui.open_link(label, first, then, what),
                None => {}
            }
            ui.update(|b| b.tiles_replay += 1);
        }
    };
    let menu = {
        let (ui, key) = (ui.clone(), key.clone());
        move |at: (f32, f32)| {
            // A merged pull request is work that has landed, and a queued
            // ticket is work that has not begun: both have something a
            // right-click can do (#194, #265).
            if let Some((label, items)) = ui.peek(|b| menu_of(b, &key)) {
                ui.update(|b| b.tile_menu = Some(TileMenu { at, label, items }));
            }
        }
    };
    let mut t = tile(tile_id(&key, size), size).metrics(unit, gap).color(theme::hsla(initial.as_ref().map_or(WHITE, |s| s.fill)));
    if pressable(&key) {
        t = t.on_click(press);
    }
    let front = {
        let menu = menu.clone();
        move |_: TileSize| face(data, false, z, menu.clone())
    };
    t = t.front(front);
    if live {
        t = t.back(move |_: TileSize| face(data, true, z, menu.clone())).period(PERIOD);
        if let Some(p) = phase {
            t = t.phase(p);
        }
    }
    t
}

/// A tile's face, bound to what the tile shows: its fill, its ink and its
/// words follow the board without the tile being built again.
fn face(data: Memo<Option<Shows>>, back: bool, z: f32, menu: impl Fn((f32, f32)) + Clone + 'static) -> View {
    let get = move || data.get();
    let fill = move || get().map_or(Hsla::transparent_black(), |s| theme::hsla(s.fill));
    let ink = move || get().map_or(Hsla::transparent_black(), |s| theme::hsla(s.ink));
    let soft = move || ink().opacity(0.72);
    let side = move || get().map(|s| if back { s.back.unwrap_or_default() } else { s.front }).unwrap_or_default();
    let small_tile = untracked(get).is_some_and(|s| s.agent.is_some());
    let base = view()
        .size_full()
        .relative()
        .bg(fill)
        .on_context_menu(move |e: &ContextMenuEvent| menu((f32::from(e.page_position.x), f32::from(e.page_position.y))));
    if small_tile {
        let text = move || SharedString::from(get().and_then(|s| s.agent).map(|a| a.0).unwrap_or_default());
        let over = untracked(get).and_then(|s| s.agent).is_some_and(|a| a.1);
        return if over {
            base.child(label(text).absolute().left(px(7. * z)).top(px(18. * z)).text_size(px(20. * z)).text_color(ink))
        } else {
            base.child(
                label(text)
                    .absolute()
                    .left(px(6. * z))
                    .right(px(4. * z))
                    .bottom(px(5. * z))
                    .text_size(px(9. * z))
                    .truncate()
                    .text_color(ink),
            )
        };
    }
    // The marks are bound like everything else on the face: the host a
    // session sits in can change under it (#205).
    let has_mark = untracked(get).is_some_and(|s| s.mark.is_some() || s.source.is_some());
    let mark_now = move || get().and_then(|s| s.mark);
    let source_now = move || get().and_then(|s| s.source).filter(|_| !back);
    // A front with nothing on it but the name: no `!`, no count of
    // subagents at work. It shows where the session runs, large in the
    // middle as a Metro tile shows its glyph, and the corner mark makes way.
    let plain = move || !back && get().is_some_and(|s| plain_front(&s));
    base.p(px(9. * z))
        .gap(px(3. * z))
        .child(
            label(move || SharedString::from(side().corner.unwrap_or_default()))
                .absolute()
                .top(px(6. * z))
                .right(px(9. * z))
                .text_size(px(20. * z))
                .text_color(ink),
        )
        .child(
            svg(|| ImageSrc::svg_markup(crate::ui::metro::TICK_SVG))
                .absolute()
                .top(px(9. * z))
                // The corner is a row, right to left: the sign, then the
                // tick, then auto-merge. Each stands aside for the one
                // outside it (#239).
                .right({
                    let side = side.clone();
                    move || px((9. + if side().bang { BANG + MARK_GAP } else { 0. }) * z)
                })
                .size(px(TICK * z))
                .text_color(ink)
                .opacity(move || if side().tick { 1.0_f32 } else { 0.0 }),
        )
        .child(
            svg(|| ImageSrc::svg_markup(crate::ui::metro::AUTO_SVG))
                .absolute()
                .top(px(10. * z))
                .right({
                    let side = side.clone();
                    move || {
                        let s = side();
                        let before = if s.bang { BANG + MARK_GAP } else { 0. } + if s.tick { TICK + MARK_GAP } else { 0. };
                        px((9. + before) * z)
                    }
                })
                .size(px(AUTO * z))
                .text_color(ink)
                .opacity(move || if side().auto { 1.0_f32 } else { 0.0 }),
        )
        .child(
            svg(|| ImageSrc::svg_markup(crate::ui::metro::BANG_SVG))
                .absolute()
                .top(px(7. * z))
                .right(px(8. * z))
                .size(px(BANG * z))
                .text_color(ink)
                .opacity(move || if side().bang { 1.0_f32 } else { 0.0 }),
        )
        .child(label(move || SharedString::from(side().big)).text_size(px(15. * z)).truncate().text_color(ink))
        .child(dynamic(move || {
            side()
                .small
                .into_iter()
                .map(|line| label(line).text_size(px(10. * z)).truncate().text_color(soft).into_element())
                .collect::<Vec<_>>()
        }))
        .child(
            view()
                .absolute()
                .left(px(9. * z))
                .right(px((MARK + 12.) * z))
                .bottom(px(7. * z))
                .child(label(move || SharedString::from(side().title)).text_size(px(13. * z)).truncate().text_color(ink))
                .child(label(move || SharedString::from(side().foot.unwrap_or_default())).text_size(px(10. * z)).text_color(soft)),
        )
        // What the tile is a tile *of*, in the one corner nothing else uses
        // (#187), in the ink the state line is drawn in.
        .children(has_mark.then(|| {
            svg(move || ImageSrc::svg_markup(crate::logos::markup(mark_now().unwrap_or(Mark::Claude))))
                .absolute()
                .right(px(8. * z))
                .bottom(px(7. * z))
                .size(px(MARK * z))
                .text_color(soft)
                .opacity(move || if plain() || mark_now().is_none() { 0.0_f32 } else { 1.0 })
        }))
        .children((has_mark && !back).then(|| {
            view()
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .opacity(move || if plain() { 1.0_f32 } else { 0.0 })
                .child(
                    svg(move || ImageSrc::svg_markup(crate::logos::markup(source_now().unwrap_or(Mark::Claude))))
                        .size(px(SOURCE * z))
                        .text_color(ink),
                )
        }))
}

/// What each tile of a group shows, one memo per tile, made under the group
/// rather than in the grid's `source` closure: the grid runs that closure
/// again whenever the group's tiles change, and what a run makes is dropped
/// at the next. A tile is built once, from the first run's memo, so a dropped
/// one left it showing the colours and words it had then — a theme change
/// missed it (#211).
struct TileMemos {
    owner: Owner,
    memos: std::cell::RefCell<std::collections::HashMap<TileKey, Memo<Option<Shows>>>>,
}

impl TileMemos {
    /// Made under the current owner, which the memos then belong to.
    fn new() -> Self {
        Self { owner: Owner::current(), memos: Default::default() }
    }

    /// The tile `key`'s memo, the same one every time it is asked for.
    fn of(&self, ui: &Ui, key: &TileKey) -> Memo<Option<Shows>> {
        *self.memos.borrow_mut().entry(key.clone()).or_insert_with(|| {
            let (ui, key) = (ui.clone(), key.clone());
            self.owner.run(|| computed(move || ui.read(|b| shows(b, &key))))
        })
    }

    /// Forgets the tiles that are no longer in the group.
    fn keep(&self, keys: &[TileKey]) {
        self.memos.borrow_mut().retain(|k, _| keys.contains(k));
    }
}

/// A front with nothing on it but the name: no `!`, no count of subagents
/// at work. It shows where the session runs, large in the middle (#196).
fn plain_front(s: &Shows) -> bool {
    s.source.is_some() && s.front.corner.is_none() && !s.front.bang && s.front.big.is_empty()
}

/// Whether a tile takes a press. A subagent's tile says what its session
/// has at work; it is not a way anywhere, so it takes none — no tilt, no
/// turnstile (#204).
fn pressable(key: &TileKey) -> bool {
    !matches!(key, TileKey::Agent(..))
}

/// Puts a merged pull request away: written down first, so a board that is
/// killed in the next second comes back without it, then taken off the
/// board in hand rather than at the next poll (#194).
fn put_pr_away(b: &mut Board, url: String) {
    if !b.settings.dismissed.contains(&url) {
        b.settings.dismissed.push(url.clone());
        b.settings.save();
    }
    for c in b.model.chips.iter_mut() {
        c.info.prs.retain(|p| p.url() != url);
    }
    b.tile_menu = None;
    crate::ui::palette::refresh(b);
}

/// Brings every put-away pull request back (#194). They land on the board
/// again at the next poll, which is where they come from.
pub fn restore_dismissed(b: &mut Board) {
    b.settings.dismissed.clear();
    b.settings.save();
}

/// The tile menu's width, and how close to the window's edges it may come.
const MENU_W: f32 = 140.0;
const MENU_EDGE: f32 = 8.0;
/// The menu's own parts, in px: the accent rule over it, the padding and
/// type of its title, and of each row.
const RULE_H: f32 = 2.0;
const HEAD_PAD: f32 = 4.0;
const HEAD_TEXT: f32 = 10.0;
const ROW_PAD: f32 = 5.0;
const ROW_TEXT: f32 = 11.0;

/// The title's box and one row's, **measured off the drawn menu** rather
/// than added up from the type sizes above: a label's line box is half as
/// tall again as its text, so the sum comes out a third short.
const HEAD_BOX: f32 = 24.0;
const ROW_BOX: f32 = 30.0;

/// How tall the menu stands with `rows` in it, so that it is held inside
/// the window whatever it offers (#268). It used to be the one row's height
/// written down as a number, which a second row would have pushed through
/// the bottom of the board.
fn menu_height(rows: usize) -> f32 {
    HEAD_BOX + rows as f32 * ROW_BOX
}

/// The little menu a merged tile drops (#194): one thing to do, at the
/// pointer that asked for it, on the same sheet the search wears. A press
/// anywhere else puts it away.
pub fn menu(ui: Ui) -> AnyElement {
    dynamic(move || {
        let Some((m, pal, window, orange)) =
            ui.read(|b| b.tile_menu.clone().map(|m| (m, b.palette(), b.window, b.settings.theme == crate::settings::BoardTheme::Orange)))
        else {
            return view().into_element();
        };
        let ink = move |a: f32| theme::hsla(theme::with_alpha(pal.ink, a));
        let rule = move || if orange { ink(1.0) } else { metro_palette().accent };
        let x = m.at.0.min(window.0 - MENU_W - MENU_EDGE).max(MENU_EDGE);
        let y = m.at.1.min(window.1 - STATUS_H - MENU_EDGE - menu_height(m.items.len())).max(MENU_EDGE);
        let away = ui.clone();
        let rows = m.items.clone().into_iter().map(|item| {
            let go = ui.clone();
            let word = item.label();
            view()
                .px(px(8.))
                .py(px(ROW_PAD))
                .cursor_pointer()
                .hover(move |s| s.bg(ink(0.08)))
                .on_press(move || do_menu(&go, item.clone()))
                .child(label(word).text_size(px(ROW_TEXT)).text_color(ink(0.85)))
        });
        view()
            .absolute()
            .inset_0()
            .on_press(move || away.update(|b| b.tile_menu = None))
            .child(
                view()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(MENU_W))
                    .border(px(1.))
                    .border_color(ink(0.35))
                    .bg(theme::hsla(crate::ui::palette::card_bg(pal)))
                    .on_press(|| {})
                    .child(view().h(px(RULE_H)).bg(rule))
                    .child(view().px(px(8.)).py(px(HEAD_PAD)).child(label(m.label).text_size(px(HEAD_TEXT)).text_color(ink(0.45))))
                    .children(rows),
            )
            .into_element()
    })
}

/// Does what a menu row says, and shuts the menu either way.
fn do_menu(ui: &Ui, item: MenuItem) {
    match item {
        MenuItem::PutAway(url) => ui.update(|b| put_pr_away(b, url)),
        // The key itself, not its address: what opens the ticket is a
        // press on the tile (#264), and what gets typed into a branch
        // name or a message is the number.
        MenuItem::Copy(key) => {
            ui.update(|b| b.tile_menu = None);
            drop(set_clipboard_text(key.clone()));
            ui.notice(format!("→ {key} copied"));
        }
        // Writing a file and asking Warp to open it: off the engine thread,
        // and what came of it goes in the status bar the way every other
        // thing the board opens does (#57).
        MenuItem::NewWork(key) => {
            ui.update(|b| b.tile_menu = None);
            let rules = ui.peek(|b| b.settings.newwork.clone());
            let ui = ui.clone();
            let said = key.clone();
            spawn(async move {
                let done = background(async move { crate::newwork::start(&key, &rules) }).await;
                ui.notice(match done {
                    Ok(Ok(command)) => format!("→ {said}: {command}"),
                    Ok(Err(e)) => format!("{said}: {e}"),
                    Err(e) => format!("{said}: {e}"),
                });
            })
            .detach_quietly();
        }
    }
}

/// A title in up to three short lines under a tile's large line.
fn wrap_lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > 22 {
            out.push(std::mem::take(&mut line));
            if out.len() == 3 {
                break;
            }
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if out.len() < 3 && !line.is_empty() {
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{DEFAULT_AGENTS, DEFAULT_PER_ROW, PER_ROW_MAX, PER_ROW_MIN};
    use std::time::Instant;

    /// Three sessions in three different Warp tabs: the first two on one
    /// Linear issue (the first with a pull request), the third on nothing.
    fn work() -> BoardModel {
        use crate::sources::SessionSource;
        let src = crate::sources::FakeSource::new();
        for _ in 0..3 {
            src.add(Phase::Working);
        }
        let ids: Vec<String> = src.snapshot().into_iter().map(|s| s.session_id).collect();
        src.set_ticket(&ids[0], Some(Some(crate::ticket::Status::ALL[0])));
        src.add_pr(&ids[0], crate::pr::Look::ALL[0]);
        let mut list = src.snapshot();
        list.sort_by_key(|s| ids.iter().position(|id| *id == s.session_id));
        list[1].ticket = list[0].ticket.clone();
        list[1].prs.clear();
        list[1].artifacts.clear();
        list[2].ticket = None;
        list[2].prs.clear();
        list[2].artifacts.clear();
        for (k, s) in list.iter_mut().enumerate() {
            s.group = format!("warp-tab:{k}");
            s.subagents.clear();
            s.prs_unanswered.clear();
        }
        list[0].artifacts.clear();
        let mut model = BoardModel::new();
        model.apply(list, Instant::now());
        model.settle();
        model
    }

    fn ticket(key: &str, status: crate::ticket::Status, state: &str) -> crate::ticket::Ticket {
        crate::ticket::Ticket {
            key: key.into(),
            workspace: None,
            status: Some(status),
            state_name: state.into(),
            title: format!("{key} title"),
            canonical_url: Some(format!("https://linear.app/cookieplace/issue/{key}/t")),
        }
    }

    /// The queue stands nearest-to-begun first — what is queued up before
    /// what is merely parked — and inside each group the order Linear gave
    /// survives, newest first (#264). The teams' three names for two states
    /// make two headings, not three.
    #[test]
    fn the_queue_puts_what_is_ready_before_what_is_only_parked() {
        use crate::ticket::Status;
        let todo = [
            ticket("DEV-9", Status::Backlog, "Backlog"),
            ticket("PJM-8", Status::Backlog, "\u{1f4c2} 할 일"),
            ticket("DEV-7", Status::Todo, "Todo"),
            ticket("DEV-6", Status::Backlog, "Backlog"),
        ];
        let groups = todo_groups(&todo, &BoardModel::new());
        let titles: Vec<&str> = groups.iter().map(|(_, t, _)| t.as_str()).collect();
        assert_eq!(titles, ["todo", "backlog"], "ready first, and one heading per state, not per team");
        assert_eq!(groups[0].2, vec![TileKey::Todo("DEV-7".into())]);
        assert_eq!(
            groups[1].2,
            vec![TileKey::Todo("DEV-9".into()), TileKey::Todo("PJM-8".into()), TileKey::Todo("DEV-6".into())],
            "the order the service gave is kept inside the group"
        );
    }

    /// A ticket a session is already on has begun, whatever column Linear
    /// has it in — `DEV-6533` sat in `Backlog` with eight pull requests
    /// open against it (#264). An empty group does not get a heading.
    #[test]
    fn a_ticket_the_board_is_already_on_does_not_stand_in_the_queue() {
        use crate::ticket::Status;
        let model = work();
        let on_board = model.live().filter_map(|c| c.info.ticket.as_ref()).next().expect("the board has an issue").key.clone();
        let todo = [ticket(&on_board, Status::Backlog, "Backlog"), ticket("DEV-404", Status::Backlog, "Backlog")];
        let groups = todo_groups(&todo, &model);
        assert_eq!(groups.len(), 1, "only the backlog heading");
        assert_eq!(groups[0].2, vec![TileKey::Todo("DEV-404".into())], "the one nobody is on");

        let only_running = todo_groups(&todo[..1], &model);
        assert!(only_running.is_empty(), "a group with nothing left in it does not get a heading");
    }

    /// A ticket reads the same on both tabs: the key large, the title under
    /// it, and **the team's own name** for the state at its foot — the one
    /// thing the queue's heading does not already say (#264).
    #[test]
    fn a_queued_ticket_is_drawn_as_the_board_draws_its_own() {
        use crate::ticket::Status;
        let model = work();
        let board_key = model.live().filter_map(|c| c.info.ticket.as_ref()).next().expect("an issue").key.clone();
        let on_board = shows_in(&model, inks(), DEFAULT_AGENTS, &TileKey::Issue(board_key)).expect("on the board");
        let queued = ticket_shows(&ticket("PJM-8", Status::Backlog, "\u{1f4c2} 할 일"), inks());
        assert_eq!(queued.mark, Some(Mark::Linear), "the same mark the board's issue tile wears");
        assert_eq!(queued.front.big, "PJM-8");
        assert_eq!(queued.front.small, wrap_lines("PJM-8 title"));
        assert_eq!(queued.front.foot.as_deref(), Some("\u{1f4c2} 할 일"), "the team's own word, lower case");
        assert!(queued.back.is_none(), "nothing is running on it, so it has no live face");
        assert_eq!(queued.fill, on_board.fill, "and the same paint as the board's own backlog issue");
        assert_eq!(size_of(&TileKey::Todo("PJM-8".into()), &model), TileSize::Medium, "nothing here is waiting on you");
        assert!(pressable(&TileKey::Todo("PJM-8".into())), "it opens in Linear");
    }

    /// Both tabs begin at the same left edge and run the same width, so
    /// the pivot title does not move when the tab does (#264). The queue is
    /// measured against a **full** row of the board, so a board with one
    /// group — or none at all — does not squeeze it.
    #[test]
    fn the_queue_stands_where_the_board_stands() {
        for room in [600.0_f32, 980.0, 2512.0] {
            for columns in [NARROW, WIDE] {
                let board = frame_in(Tab::Start, room, columns, 12, DEFAULT_PER_ROW);
                let queue = frame_in(Tab::Todo, room, columns, 12, DEFAULT_PER_ROW);
                assert_eq!(queue.inset, board.inset, "{room}/{columns}: the two tabs share a left edge");
                let board_row = board.per_row as f32 * group_width(columns) + (board.per_row - 1) as f32 * GROUP_GAP;
                assert!(group_width(queue.columns) <= board_row + 0.5, "{room}/{columns}: the queue overruns the board's row");
                assert_eq!(queue.per_row, 1, "one group to a row");

                let empty = frame_in(Tab::Todo, room, columns, 0, DEFAULT_PER_ROW);
                assert_eq!(empty.columns, queue.columns, "{room}/{columns}: an empty board does not narrow the queue");
                assert_eq!(empty.inset, queue.inset);
            }
        }
    }

    /// A right-click offers what the tile can actually do (#194, #265,
    /// #268): a landed pull request can be put away; a queued ticket can be
    /// started and its number taken; a session or a live pull request has
    /// nothing to offer.
    #[test]
    fn a_right_click_offers_what_the_tile_can_do() {
        use crate::ticket::Status;
        let mut b = Board::new();
        b.model = work();
        b.todo = vec![ticket("DEV-404", Status::Backlog, "Backlog")];
        let queued = TileKey::Todo("DEV-404".into());
        assert_eq!(
            menu_of(&b, &queued),
            Some(("DEV-404".into(), vec![MenuItem::NewWork("DEV-404".into()), MenuItem::Copy("DEV-404".into())])),
            "the heavier thing first, then the one that only moves a few letters"
        );
        assert_eq!(MenuItem::NewWork("DEV-404".into()).label(), "newwork");
        assert_eq!(MenuItem::Copy("DEV-404".into()).label(), "번호 복사");
        // The menu is held inside the window however much it offers (#268).
        // Measured on screen: the title's box and one row's come to 78 px
        // for two rows, where adding up the type sizes gives 62.
        assert!(menu_height(2) > menu_height(1), "a second row makes it taller");
        assert!((menu_height(2) - 78.0).abs() <= 8.0, "two rows stand about as tall as they draw: {}", menu_height(2));
        assert!(menu_height(1) <= 60.0, "the one-row height the number used to stand for");

        let session = TileKey::Session(b.model.chips[0].info.session_id.clone());
        assert_eq!(menu_of(&b, &session), None, "a session has nothing a right-click can do");
        let open_pr = b.model.live().flat_map(|c| c.info.prs.iter()).next().map(|p| TileKey::Pr(p.url()));
        if let Some(key) = open_pr {
            assert_eq!(menu_of(&b, &key), None, "a pull request still going cannot be put away (#194)");
        }
        assert_eq!(menu_of(&b, &TileKey::Todo("NOT-HERE".into())), None, "a ticket that is no longer on the queue");

        b.todo.clear();
        assert_eq!(menu_of(&b, &queued), None, "and the menu goes with it");
    }

    /// The queue is one list to a row, in whole medium tiles (#264).
    #[test]
    fn the_queue_fills_the_window_in_whole_tiles() {
        for room in [200.0_f32, 400.0, 932.0, 1600.0] {
            let n = across(room);
            assert!(n >= WIDE, "{room}: never narrower than a wide tile");
            assert_eq!(n % 2, 0, "{room}: whole medium tiles, no half tile of dead space");
            assert!(group_width(n) <= room.max(group_width(WIDE)), "{room}: {n} columns overruns the window");
        }
        assert!(across(1600.0) > across(400.0), "a wider window holds more of the queue to a row");
    }

    #[test]
    fn sessions_on_one_issue_share_a_group_whatever_tab_they_run_in() {
        let model = work();
        let groups = groups(&model, DEFAULT_AGENTS);
        assert_eq!(groups.len(), 2, "one group for the issue, one for the loose session");
        assert_eq!(
            groups[0].1,
            vec![Kind::Issue(0), Kind::Session(0), Kind::Session(1), Kind::Pr(0, 0)],
            "the issue once, both sessions, then what they produced"
        );
        assert_eq!(groups[1].1, vec![Kind::Session(2)]);
    }

    /// A folder is not a piece of work (#191). Sessions that share only a
    /// directory are sorted by where they sit — so a Herdr tab, a Warp tab
    /// and the next tab along each keep their own heading — while a ticket
    /// or a pull request still gathers them whatever window they run in
    /// (#162).
    /// What is put away stays away, and only what landed can be (#194).
    /// The key is the url: a pull request number belongs to a repository,
    /// and the board watches several.
    #[test]
    fn only_a_merged_pull_request_can_be_put_away_and_it_goes_by_url() {
        use crate::pr::{Look, Pr};
        assert!(can_put_away(&Pr::synthetic(1, Look::Merged)));
        for live in [Look::Draft, Look::Open, Look::Failing, Look::Closed] {
            assert!(!can_put_away(&Pr::synthetic(1, live)), "{live:?} can still change what it says");
        }

        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Idle);
        s.prs = vec![Pr::synthetic(7, Look::Merged), Pr::synthetic(8, Look::Open)];
        let (gone, kept) = (s.prs[0].url(), s.prs[1].url());
        assert_ne!(gone, kept);

        let mut list = [s.clone()];
        without_dismissed(&mut list, &[]);
        assert_eq!(list[0].prs.len(), 2, "with nothing put away nothing goes");

        let mut list = [s.clone()];
        without_dismissed(&mut list, &[gone.clone()]);
        assert_eq!(list[0].prs.iter().map(|p| p.url()).collect::<Vec<_>>(), vec![kept], "only the one put away");

        let mut list = [s];
        without_dismissed(&mut list, &["https://github.com/someone/else/pull/7".into()]);
        assert_eq!(list[0].prs.len(), 2, "the same number in another repository is another pull request");
    }

    #[test]
    fn a_shared_folder_alone_does_not_make_one_section() {
        let mut a = SessionInfo::synthetic(1, "A", Phase::Idle);
        let mut b = SessionInfo::synthetic(2, "B", Phase::Idle);
        for s in [&mut a, &mut b] {
            s.cwd = "/Users/x/git/crepe/yoshi".into();
            s.ticket = None;
            s.prs.clear();
            s.prs_unanswered.clear();
        }
        a.group = "warp-tab:1-1".into();
        b.group = "herdr-tab:93362db4".into();
        assert_ne!(work_unit(&a), work_unit(&b), "one folder, two places, two sections");

        b.group = "warp-tab:1-3".into();
        assert_ne!(work_unit(&a), work_unit(&b), "two tabs of one app are two places too");

        b.group = a.group.clone();
        assert_ne!(work_unit(&a), work_unit(&b), "two names in one tab are two pieces of work (#237)");

        b.name = a.name.clone();
        assert_eq!(work_unit(&a), work_unit(&b), "the same folder, the same tab, the same name: one section");

        // What a session is on outranks where it sits, which is the whole
        // point of grouping by work (#162).
        b.group = "herdr-tab:93362db4".into();
        for s in [&mut a, &mut b] {
            s.ticket = Some(crate::ticket::Ticket::synthetic(7, Some(crate::ticket::Status::Started)));
        }
        assert_eq!(work_unit(&a), work_unit(&b), "one issue is one section, wherever it is worked on");
    }

    #[test]
    fn a_section_is_named_for_its_sessions() {
        let model = work();
        let mut a = model.chips[0].info.clone();
        a.name = "fix login".into();
        let mut b = model.chips[1].info.clone();
        b.name = String::new();
        let c = a.clone();
        let name = section_name([&a, &b, &c].into_iter());
        assert_eq!(name, format!("fix login  ·  {}", b.label().to_lowercase()), "renamed as written, unnamed by directory, each once");
    }

    #[test]
    fn subagents_follow_their_session_and_the_eighth_counts_the_rest() {
        let mut model = work();
        let info = model.chips[2].info.clone();
        let mut list: Vec<SessionInfo> = model.chips.iter().map(|c| c.info.clone()).collect();
        for k in 0..10 {
            list[2].subagents.push(crate::model::SubagentInfo::synthetic(k, "AGENT", "", true));
        }
        model.apply(list, Instant::now());
        model.settle();
        let groups = groups(&model, DEFAULT_AGENTS);
        let loose = &groups.iter().find(|(_, k)| k.contains(&Kind::Session(2))).unwrap().1;
        assert_eq!(
            loose,
            &std::iter::once(Kind::Session(2)).chain((0..DEFAULT_AGENTS).map(|k| Kind::Agent(2, k))).collect::<Vec<_>>(),
            "{}: eight small tiles after the session, never more",
            info.label()
        );
        // The settings say how many (#254); the last one counts the rest.
        for cap in [1, 3, 9] {
            let loose = super::groups(&model, cap).into_iter().find(|(_, k)| k.contains(&Kind::Session(2))).unwrap().1;
            assert_eq!(loose.iter().filter(|k| matches!(k, Kind::Agent(..))).count(), cap, "{cap}");
            let last = TileKey::of(&Kind::Agent(2, cap - 1), &model).unwrap();
            let text = shows_in(&model, inks(), cap, &last).unwrap().agent.unwrap();
            assert_eq!(text, (format!("+{}", 10 - (cap - 1)), true), "{cap}");
        }
    }

    #[test]
    fn groups_stay_one_tile_wide_until_one_needs_two() {
        let model = work();
        // The issue's group has four things in it: two tiles wide.
        assert_eq!(columns(&model, &groups(&model, DEFAULT_AGENTS)), WIDE);
        let one = vec![("a".to_string(), vec![Kind::Session(0), Kind::Pr(0, 0)])];
        assert_eq!(columns(&model, &one), NARROW, "a session and its pull request fit one tile wide");
        let agents = vec![("a".to_string(), vec![Kind::Session(0), Kind::Agent(0, 0), Kind::Agent(0, 1)])];
        assert_eq!(columns(&model, &agents), NARROW, "subagents take one medium tile's room between them");
    }

    /// A wide tile is two medium tiles across, so the group it is in has to
    /// be two wide — every group does, since they stand in one grid — or it
    /// is drawn over the group beside it (#230).
    #[test]
    fn a_group_holding_a_wide_tile_is_two_tiles_wide() {
        let quiet = SessionInfo::synthetic(1, "S-1", Phase::Idle);
        let model = board_of(vec![quiet.clone()]);
        assert_eq!(columns(&model, &groups(&model, DEFAULT_AGENTS)), NARROW, "one idle session: one tile wide");

        let asking = SessionInfo::synthetic(1, "S-1", Phase::NeedsUser);
        let key = TileKey::Session(asking.session_id.clone());
        let model = board_of(vec![asking]);
        assert_eq!(size_of(&key, &model), TileSize::Wide);
        assert_eq!(columns(&model, &groups(&model, DEFAULT_AGENTS)), WIDE, "the one tile in it needs two tiles' room");

        // And the guard under it: whatever the rule says, a tile never goes
        // out wider than the group it is drawn in.
        assert_eq!(fits(TileSize::Wide, NARROW), TileSize::Medium);
        assert_eq!(fits(TileSize::Wide, WIDE), TileSize::Wide);
        assert_eq!(fits(TileSize::Small, NARROW), TileSize::Small);
    }

    #[test]
    fn groups_wrap_to_the_window_instead_of_running_off_it() {
        // One medium tile a group: 136 px and a 56 px gap each.
        let most = DEFAULT_PER_ROW;
        assert_eq!(groups_per_row(136.0, NARROW, most), 1);
        assert_eq!(groups_per_row(136.0 * 3.0 + 56.0 * 2.0, NARROW, most), 3, "three fit exactly");
        assert_eq!(groups_per_row(136.0 * 3.0 + 56.0 * 2.0 - 1.0, NARROW, most), 2);
        assert_eq!(groups_per_row(20.0, WIDE, most), 1, "never none, however narrow");
        assert_eq!(groups_per_row(10_000.0, NARROW, most), 4, "four pieces of work a row by default");
    }

    /// The settings' number is a ceiling (#287): a wide window holds that
    /// many and no more, a narrower one wraps at what fits.
    #[test]
    fn the_groups_to_a_row_stop_at_the_setting_and_at_the_window() {
        let row = |n: f32| 136.0 * n + 56.0 * (n - 1.0);
        assert_eq!(groups_per_row(10_000.0, NARROW, PER_ROW_MAX), PER_ROW_MAX, "twelve when there is room");
        assert_eq!(groups_per_row(10_000.0, NARROW, 7), 7);
        assert_eq!(groups_per_row(row(5.0), NARROW, PER_ROW_MAX), 5, "a window that fits five holds five");
        assert_eq!(groups_per_row(row(5.0), NARROW, PER_ROW_MIN), PER_ROW_MIN, "and the setting below that wins");

        let mut b = board_with((1..=10).map(|i| bare(i, &format!("/w/{i}"))).collect());
        b.window.0 = 10_000.0;
        b.settings.per_row = 8;
        assert_eq!(frame_of(&b).per_row, 8, "the board reads the setting");
        b.settings.per_row = 99;
        assert_eq!(frame_of(&b).per_row, PER_ROW_MAX, "held in range");
    }

    #[test]
    fn a_wide_window_centres_the_widest_row() {
        // Three narrow groups (3 × 136 + 2 × 56 = 520) in 1000: 240 either side.
        assert_eq!(centring(1000.0, NARROW, 3, 4), 240.0);
        // Seven groups go four to a row: the four-wide row is what is centred.
        let four = 4.0 * 136.0 + 3.0 * 56.0;
        assert_eq!(centring(1000.0, NARROW, 7, 4), (1000.0 - four) / 2.0);
        assert_eq!(centring(300.0, NARROW, 3, 1), 82.0, "one to a row on a narrow window, still centred");
        assert_eq!(centring(100.0, WIDE, 1, 1), 0.0, "never pushed off the left");
    }

    /// The accent calls you over, so only the session may use it (#188). A
    /// pull request with red checks is its own tile on a start screen and
    /// says `fail` there; a session that is not asking anything stays grey
    /// however that tile reads, which is what the status bar counts.
    #[test]
    fn a_sleeping_session_is_not_coloured_for_its_pull_request() {
        let inks = Inks { pal: theme::PALETTE, accent: Rgba { r: 1.0, g: 0.44, b: 0.0, a: 1.0 } };
        let red = crate::pr::Pr::synthetic(1, crate::pr::Look::Failing);

        let mut idle = SessionInfo::synthetic(1, "S-1", Phase::Idle);
        idle.prs.push(red.clone());
        assert_eq!(inks.session(&idle), inks.quiet(), "a red pull request does not wake its session's tile");

        let mut busy = SessionInfo::synthetic(2, "S-2", Phase::Working);
        busy.prs.push(red);
        assert_eq!(inks.session(&busy), theme::PALETTE.chip, "nor does it stop one working");

        let asking = SessionInfo::synthetic(3, "S-3", Phase::NeedsUser);
        assert_eq!(inks.session(&asking), inks.accent, "the accent is for a session asking");
    }

    #[test]
    fn a_title_wraps_by_word_into_three_lines_at_most() {
        let lines = wrap_lines("make the start screen draw with the metro library instead of the board canvas please");
        assert!(lines.len() <= 3, "{lines:?}");
        assert!(lines.iter().all(|l| l.chars().count() <= 22 || !l.contains(' ')), "{lines:?}");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
    }

    /// One live session, settled on a fresh board.
    fn board_of(infos: Vec<SessionInfo>) -> BoardModel {
        let mut model = BoardModel::new();
        model.apply(infos, Instant::now());
        model.settle();
        model
    }

    fn inks() -> Inks {
        Inks { pal: theme::PALETTE, accent: Rgba { r: 1.0, g: 0.44, b: 0.0, a: 1.0 } }
    }

    fn seat(host: &'static str) -> Option<crate::host::Seat> {
        Some(crate::host::Seat { host, handle: String::new(), window: None, focus_url: None })
    }

    fn session_tile(model: &BoardModel, i: usize) -> Shows {
        shows_in(model, inks(), DEFAULT_AGENTS, &TileKey::Session(model.chips[i].info.session_id.clone())).expect("the session is on the board")
    }

    /// A front with nothing to say but the name carries the session's
    /// source in the middle: the app it runs in, or Claude where it sits in
    /// none (#196). A `!` or a count of subagents at work is something to
    /// say, and the source makes way for it.
    #[test]
    fn a_quiet_session_tile_shows_where_it_runs() {
        let mut idle = SessionInfo::synthetic(1, "S-1", Phase::Idle);
        idle.subagents.clear();
        let mut warp = SessionInfo::synthetic(2, "S-2", Phase::Working);
        warp.subagents.clear();
        warp.seat = seat("warp");
        let asking = SessionInfo::synthetic(3, "S-3", Phase::NeedsUser);
        let mut busy = SessionInfo::synthetic(4, "S-4", Phase::Working);
        busy.subagents = vec![crate::model::SubagentInfo::synthetic(1, "AGENT", "", true)];
        let model = board_of(vec![idle, warp, asking, busy]);

        let quiet = session_tile(&model, 0);
        assert!(plain_front(&quiet), "nothing on the front but the name");
        assert_eq!(quiet.source, Some(Mark::Claude), "no seat: Claude's mark");
        assert_eq!(quiet.mark, None, "and no corner mark to stand in for it");

        let seated = session_tile(&model, 1);
        assert!(plain_front(&seated));
        assert_eq!((seated.source, seated.mark), (Some(Mark::Warp), Some(Mark::Warp)), "the app it runs in");

        assert!(!plain_front(&session_tile(&model, 2)), "a session asking says `!` instead");
        assert!(!plain_front(&session_tile(&model, 3)), "one with subagents at work counts them instead");
    }

    /// A tile is looked up again by its key, so a session whose host changes
    /// shows the new one without the tile being built again (#205, #206).
    #[test]
    fn a_change_of_host_reaches_the_tile() {
        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Idle);
        s.seat = seat("warp");
        let mut model = board_of(vec![s.clone()]);
        assert_eq!(session_tile(&model, 0).mark, Some(Mark::Warp));
        s.seat = seat("orca");
        model.apply(vec![s], Instant::now());
        assert_eq!(session_tile(&model, 0).mark, Some(Mark::Orca), "the same tile, the new host");
    }

    /// Where a pull request's review stands is on the tile itself now: the
    /// foot says it in words, a signed-off one wears a tick in the corner,
    /// and one still waiting on review wears only a wash of its green — the
    /// thin band across the top is gone (#217).
    #[test]
    fn a_pull_request_tile_says_where_its_review_stands() {
        use crate::pr::{Look, Pr};
        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Idle);
        let open = Pr::synthetic(1, Look::Open);
        let approved = Pr { approved: true, ..Pr::synthetic(2, Look::Open) };
        let nobody = Pr { asked: false, ..Pr::synthetic(3, Look::Open) };
        let landed = Pr { approved: true, ..Pr::synthetic(4, Look::Merged) };
        s.prs = vec![open.clone(), approved.clone(), nobody.clone(), landed.clone()];
        let model = board_of(vec![s]);
        let tile = |p: &Pr| shows_in(&model, inks(), DEFAULT_AGENTS, &TileKey::Pr(p.url())).expect("the pull request is on the board");

        assert_eq!(tile(&open).front.foot.as_deref(), Some("in review"));
        assert_eq!(tile(&approved).front.foot.as_deref(), Some("approved"));
        assert_eq!(tile(&nobody).front.foot.as_deref(), Some("no reviewer"));

        // The tick is drawn, not lettered (#221); the corner word is the
        // board's `!`, which belongs to whatever is waiting on a person.
        assert!(tile(&approved).front.tick, "signed off wears a tick");
        assert!(tile(&approved).front.bang, "and it is mine to let in (#226)");
        assert_eq!(tile(&approved).front.corner, None);
        assert!(!tile(&open).front.tick);
        assert!(!tile(&landed).front.tick, "on a landed one the sign-off is history (#116)");
        assert!(!tile(&open).front.bang, "out with a reviewer is nobody's turn here");
        assert!(tile(&nobody).front.bang, "nobody asked: my turn (#219)");
        assert!(!tile(&landed).front.bang, "landed: put it away when it suits you (#232)");

        // Green while it is being looked at, blue once it is signed off
        // (#225). The ink rules set a fill's lightness, so the two differ
        // in hue and their contrast is about 1.0 by design.
        let turn = |a: Rgba, b: Rgba| {
            let d = (theme::hsla(a).h - theme::hsla(b).h).abs();
            d.min(1.0 - d)
        };
        let (waiting, signed) = (tile(&open).fill, tile(&approved).fill);
        assert!(turn(waiting, signed) > 0.12, "{waiting:?} and {signed:?} are the same colour");
        let blue = theme::hsla(signed).h;
        assert!((0.5..0.72).contains(&blue), "signed off is a blue: {signed:?} (hue {blue})");
        assert!(
            theme::luma(waiting) > 0.02 && (theme::luma(waiting) - theme::luma(signed)).abs() < 0.08,
            "both are painted at the board's weight, neither washed out: {waiting:?} vs {signed:?}"
        );

        // Checks still running: the board waits with you (#235).
        let ci = Pr { pending: 2, approved: true, ..Pr::synthetic(9, Look::Open) };
        let mut testing = SessionInfo::synthetic(5, "S-5", Phase::Idle);
        testing.prs = vec![ci.clone()];
        let bench = board_of(vec![testing]);
        let ci_key = TileKey::Pr(ci.url());
        assert!(ci.running());
        assert!(!shows_in(&bench, inks(), DEFAULT_AGENTS, &ci_key).expect("on the board").front.bang, "the answer is not in yet");
        assert_eq!(size_of(&ci_key, &bench), TileSize::Medium);

        // In the merge queue: going in by itself, so it says `merging` and
        // asks nothing — no sign, no width (#231).
        let going = Pr { queued: true, ..Pr::synthetic(7, Look::Merging) };
        let mut sending = SessionInfo::synthetic(4, "S-4", Phase::Idle);
        sending.prs = vec![going.clone()];
        let queue = board_of(vec![sending]);
        let going_key = TileKey::Pr(going.url());
        let going_tile = shows_in(&queue, inks(), DEFAULT_AGENTS, &going_key).expect("on the board");
        assert_eq!(going_tile.front.foot.as_deref(), Some("merging"));
        // Landing and landed are both purples, a step apart (#233).
        let pal = inks().pal;
        let (going_fill, landed_fill) = (crate::ink::pr_fill(&going, pal), crate::ink::pr_fill(&landed, pal));
        let turn = |a: Rgba, b: Rgba| {
            let d = (theme::hsla(a).h - theme::hsla(b).h).abs();
            d.min(1.0 - d)
        };
        assert!(turn(going_fill, landed_fill) > 0.03, "{going_fill:?} and {landed_fill:?} are the same purple");
        assert!(turn(going_fill, landed_fill) < 0.15, "still the same family: {going_fill:?} vs {landed_fill:?}");
        assert!(!going_tile.front.bang, "the queue is doing it");
        assert_eq!(size_of(&going_key, &queue), TileSize::Medium);

        // Nobody asked is my turn, so it takes the wide tile (#218) — but a
        // pull request stacked on another one waits for that one, not for
        // me, so it keeps its square and its quiet corner (#220).
        assert_eq!(size_of(&TileKey::Pr(nobody.url()), &model), TileSize::Wide);
        assert_eq!(size_of(&TileKey::Pr(landed.url()), &model), TileSize::Medium, "landed asks for neither");
        assert_eq!(size_of(&TileKey::Pr(approved.url()), &model), TileSize::Wide, "nobody else will merge it");
        assert_eq!(size_of(&TileKey::Pr(open.url()), &model), TileSize::Medium, "out with a reviewer: their turn");

        // Signed off but stacked: the button belongs to the one underneath,
        // so it stays a quiet blue square (#227).
        let blocked = Pr { approved: true, stacked: true, ..Pr::synthetic(6, Look::Open) };
        let mut below = SessionInfo::synthetic(3, "S-3", Phase::Idle);
        below.prs = vec![blocked.clone()];
        let held = board_of(vec![below]);
        let blocked_key = TileKey::Pr(blocked.url());
        assert_eq!(size_of(&blocked_key, &held), TileSize::Medium);
        let blocked_tile = shows_in(&held, inks(), DEFAULT_AGENTS, &blocked_key).expect("on the board");
        assert!(!blocked_tile.front.bang, "it cannot go in until the one below it does");
        assert!(blocked_tile.front.tick, "review has still passed");
        assert_eq!(blocked_tile.front.foot.as_deref(), Some("approved"));

        let stacked = Pr { asked: false, stacked: true, ..Pr::synthetic(5, Look::Open) };
        // Its word says why it is quiet rather than leaving a `no reviewer`
        // tile with nothing asking for anything.

        let mut on_top = SessionInfo::synthetic(2, "S-2", Phase::Idle);
        on_top.prs = vec![stacked.clone()];
        let stack = board_of(vec![on_top]);
        let key = TileKey::Pr(stacked.url());
        assert!(!stacked.unasked(), "the one underneath is what it waits for");
        assert_eq!(size_of(&key, &stack), TileSize::Medium);
        let shown = shows_in(&stack, inks(), DEFAULT_AGENTS, &key).expect("on the board");
        assert!(!shown.front.bang);
        assert_eq!(shown.front.foot.as_deref(), Some("stacked"));
    }

    /// A published page has a colour of its own (#238) and auto-merge has a
    /// mark of its own (#239): it goes in by itself, so it asks nothing.
    #[test]
    fn a_page_and_an_automerging_pull_request_say_what_they_are() {
        use crate::pr::{Look, Pr};
        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Idle);
        let auto = Pr { approved: true, auto: true, ..Pr::synthetic(1, Look::Open) };
        let hand = Pr { approved: true, ..Pr::synthetic(2, Look::Open) };
        s.prs = vec![auto.clone(), hand.clone()];
        s.artifacts = vec![page_of("Abc123", "weekly report")];
        let model = board_of(vec![s]);
        let tile = |u: String| shows_in(&model, inks(), DEFAULT_AGENTS, &TileKey::Pr(u)).expect("on the board");

        let going = tile(auto.url());
        assert!(going.front.auto, "it says it goes in by itself");
        assert!(going.front.tick, "and that review has passed");
        assert!(!going.front.bang, "nobody has to press anything (#239)");
        assert_eq!(size_of(&TileKey::Pr(auto.url()), &model), TileSize::Medium);

        let mine = tile(hand.url());
        assert!(!mine.front.auto);
        assert!(mine.front.bang, "this one is still mine to let in (#226)");

        // The page: its own teal, away from the quiet grey it shared with an
        // idle session and from the greens of work in flight.
        let page = model.chips[0].info.artifacts.first().map(|a| a.url());
        if let Some(url) = page {
            let fill = shows_in(&model, inks(), DEFAULT_AGENTS, &TileKey::Page(url)).expect("on the board").fill;
            let pal = inks().pal;
            assert_ne!(fill, inks().quiet(), "not the quiet grey any more");
            let turn = |a: Rgba, b: Rgba| {
                let d = (theme::hsla(a).h - theme::hsla(b).h).abs();
                d.min(1.0 - d)
            };
            assert!(turn(fill, crate::ink::floor_color(pal.text_on, pal)) > 0.05, "a step off the board's green");
        }
    }

    /// One made-up published page.
    fn page_of(id: &str, title: &str) -> crate::artifact::Artifact {
        crate::artifact::Artifact { id: id.into(), title: title.into(), version: Some(2) }
    }

    /// A page the session published is on the board even when that session
    /// also opened a pull request (#255).
    ///
    /// The board drew the page only for a session with no pull request at
    /// all, which hid it from exactly the sessions with the most to show —
    /// a rule half-copied from the honeycomb, where a cell has three rows
    /// and the output row has to be shared (#137). A start screen has no
    /// such limit.
    #[test]
    fn a_published_page_stands_beside_the_pull_requests() {
        use crate::pr::{Look, Pr};
        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Working);
        let pr = Pr::synthetic(1, Look::Open);
        s.prs = vec![pr.clone()];
        s.artifacts = vec![page_of("Abc123", "weekly report")];
        let page = s.artifacts[0].url();
        let model = board_of(vec![s]);

        let keys: Vec<TileKey> = groups(&model, DEFAULT_AGENTS)
            .into_iter()
            .flat_map(|(_, kinds)| kinds)
            .filter_map(|k| TileKey::of(&k, &model))
            .collect();
        assert!(keys.contains(&TileKey::Pr(pr.url())), "the pull request is drawn");
        assert!(keys.contains(&TileKey::Page(page)), "and so is the page it published");
    }

    /// A pull request that has landed goes behind the ones that have not
    /// (#262). A `/newwork` batch leaves most of its lane merged while one
    /// or two are still moving (#261), and reading it oldest-first put the
    /// finished half in front of the half that still wants something.
    #[test]
    fn a_pull_request_that_landed_stands_behind_the_ones_still_going() {
        use crate::pr::{Look, Pr};
        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Working);
        // The order they were opened in: two landed, then one failing and
        // one open, then another landed.
        let looks = [Look::Merged, Look::Merged, Look::Failing, Look::Open, Look::Merged];
        s.prs = looks.iter().enumerate().map(|(n, &l)| Pr::synthetic(n as u32 + 1, l)).collect();
        let urls: Vec<String> = s.prs.iter().map(|p| p.url()).collect();
        let model = board_of(vec![s]);

        let shown: Vec<String> = groups(&model, DEFAULT_AGENTS)
            .into_iter()
            .flat_map(|(_, kinds)| kinds)
            .filter_map(|k| match TileKey::of(&k, &model) {
                Some(TileKey::Pr(u)) => Some(u),
                _ => None,
            })
            .collect();
        assert_eq!(shown.len(), looks.len(), "every pull request is still drawn, none hidden");
        assert_eq!(
            shown,
            vec![urls[2].clone(), urls[3].clone(), urls[0].clone(), urls[1].clone(), urls[4].clone()],
            "the two still going come first, and the three that landed keep their own order behind them"
        );

        // Being in the queue is not having landed: it is the one state that
        // is still on its way in (#233), so it stays in front.
        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Working);
        s.prs = vec![Pr::synthetic(1, Look::Merged), Pr::synthetic(2, Look::Merging)];
        let going = s.prs[1].url();
        let model = board_of(vec![s]);
        let first = groups(&model, DEFAULT_AGENTS)
            .into_iter()
            .flat_map(|(_, kinds)| kinds)
            .find_map(|k| match TileKey::of(&k, &model) {
                Some(TileKey::Pr(u)) => Some(u),
                _ => None,
            });
        assert_eq!(first.as_deref(), Some(going.as_str()), "a pull request on its way in is not done");
    }

    /// And the ones waiting on a person come first of all (#263). The
    /// board already decides that once, for the sign in the corner and the
    /// width of the tile; the order is the third place it is said, out of
    /// the same answer, so the three can never disagree.
    #[test]
    fn what_wants_a_person_leads_its_group_whenever_it_was_opened() {
        use crate::pr::{Look, Pr};
        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Working);
        // Opened in this order: out for review, landed, red, signed off and
        // nobody pressing, out for review again.
        let reviewing = |n: u32| Pr::synthetic(n, Look::Open);
        let approved = Pr { approved: true, ..Pr::synthetic(4, Look::Open) };
        s.prs = vec![reviewing(1), Pr::synthetic(2, Look::Merged), Pr::synthetic(3, Look::Failing), approved, reviewing(5)];
        let url: Vec<String> = s.prs.iter().map(|p| p.url()).collect();
        let model = board_of(vec![s]);

        let shown: Vec<String> = groups(&model, DEFAULT_AGENTS)
            .into_iter()
            .flat_map(|(_, kinds)| kinds)
            .filter_map(|k| match TileKey::of(&k, &model) {
                Some(TileKey::Pr(u)) => Some(u),
                _ => None,
            })
            .collect();
        assert_eq!(
            shown,
            vec![url[2].clone(), url[3].clone(), url[0].clone(), url[4].clone(), url[1].clone()],
            "red and signed-off lead, the two out for review keep the middle in the order they were opened, landed last"
        );

        // The order says exactly what the corner says: the leading tiles are
        // the ones wearing the bang, and no tile behind them wears it.
        let leading: Vec<bool> = shown
            .iter()
            .map(|u| shows_in(&model, inks(), DEFAULT_AGENTS, &TileKey::Pr(u.clone())).expect("on the board").front.bang)
            .collect();
        assert_eq!(leading, vec![true, true, false, false, false], "the sign and the order never disagree");
    }

    /// What is waiting on a person is twice as wide: a session that needs an
    /// answer, a pull request whose checks failed, one that has landed and
    /// can be put away. Work that is getting on with itself keeps its square
    /// (#216). The size rides in the tile's id too — a tile's faces are
    /// built once, so a square that becomes wide has to be a new tile.
    #[test]
    fn what_waits_on_a_person_gets_a_wide_tile() {
        let mut asking = SessionInfo::synthetic(1, "S-1", Phase::NeedsUser);
        asking.prs = vec![
            crate::pr::Pr::synthetic(1, crate::pr::Look::Failing),
            crate::pr::Pr::synthetic(2, crate::pr::Look::Merged),
            crate::pr::Pr::synthetic(3, crate::pr::Look::Open),
        ];
        let busy = SessionInfo::synthetic(2, "S-2", Phase::Working);
        let model = board_of(vec![asking.clone(), busy.clone()]);
        let size = |k: &TileKey| size_of(k, &model);
        let pr = |i: usize| TileKey::Pr(asking.prs[i].url());

        assert_eq!(size(&TileKey::Session(asking.session_id.clone())), TileSize::Wide, "it is waiting on me");
        assert_eq!(size(&TileKey::Session(busy.session_id.clone())), TileSize::Medium, "it is getting on with it");
        assert_eq!(size(&pr(0)), TileSize::Wide, "a check failed");
        assert_eq!(size(&pr(1)), TileSize::Medium, "it landed: it asks for nothing (#229, #232)");
        assert_eq!(size(&pr(2)), TileSize::Medium, "open and green is nobody's turn");
        assert_eq!(size(&TileKey::Agent("S-1".into(), 0)), TileSize::Small);
        assert_eq!(size(&TileKey::Issue("PJM-1".into())), TileSize::Medium);

        // The group carries the sizes, so a session that starts waiting
        // re-packs its group rather than leaving a square in a wide slot.
        let key = TileKey::Session(asking.session_id.clone());
        assert_ne!(tile_id(&key, TileSize::Wide), tile_id(&key, TileSize::Medium), "the same session, a new tile");
        assert_eq!(tile_id(&key, TileSize::Medium), key.id(), "a square tile is named after what it is of");
    }

    /// The sign in the corner and the wide tile are the same question asked
    /// twice (#219), and after #232 nothing answers them differently: every
    /// tile on the board either wears the sign *and* takes the width, or
    /// neither. A subagent's tile is the one shape of its own, and it never
    /// asks for anything.
    #[test]
    fn the_sign_and_the_width_never_disagree() {
        use crate::pr::{Look, Pr};
        let mut asking = SessionInfo::synthetic(1, "S-1", Phase::NeedsUser);
        asking.prs = Look::ALL
            .iter()
            .enumerate()
            .map(|(i, look)| Pr { stacked: i % 2 == 0, ..Pr::synthetic(i as u32 + 1, *look) })
            .collect();
        let mut busy = SessionInfo::synthetic(2, "S-2", Phase::Working);
        busy.prs = vec![
            Pr { approved: true, ..Pr::synthetic(20, Look::Open) },
            Pr { asked: false, ..Pr::synthetic(21, Look::Open) },
        ];
        let idle = SessionInfo::synthetic(3, "S-3", Phase::Idle);
        let model = board_of(vec![asking, busy, idle]);

        let mut seen = 0;
        for (_, _, kinds) in keyed_groups(&model, DEFAULT_AGENTS) {
            for key in kinds.iter().filter_map(|k| TileKey::of(k, &model)) {
                let shown = shows_in(&model, inks(), DEFAULT_AGENTS, &key).expect("on the board");
                let size = size_of(&key, &model);
                if matches!(key, TileKey::Agent(..)) {
                    assert_eq!(size, TileSize::Small, "{key:?}");
                    assert!(!shown.front.bang, "a subagent asks for nothing: {key:?}");
                } else {
                    assert_eq!(
                        shown.front.bang,
                        size == TileSize::Wide,
                        "{key:?} wears the sign and takes the width, or neither"
                    );
                }
                seen += 1;
            }
        }
        assert!(seen >= 10, "the board under test is a thin one: {seen} tiles");
    }

    /// A subagent's tile is not a way anywhere (#204); everything else is.
    #[test]
    fn only_a_subagent_tile_takes_no_press() {
        assert!(!pressable(&TileKey::Agent("s".into(), 0)));
        for key in [
            TileKey::Session("s".into()),
            TileKey::Issue("PJM-1".into()),
            TileKey::Pr("https://github.com/o/r/pull/1".into()),
            TileKey::Unanswered("https://github.com/o/r/pull/2".into()),
            TileKey::Page("https://claude.ai/artifact/x".into()),
        ] {
            assert!(pressable(&key), "{key:?}");
        }
    }

    /// A session that picks up a Linear issue or opens a pull request moves
    /// to other work (`work_unit`), but its group is the same group: it keeps
    /// its key, so the new tile is pushed in rather than the group being
    /// dropped and built again (#200).
    #[test]
    fn a_group_keeps_its_key_when_its_session_takes_up_work() {
        let mut s = SessionInfo::synthetic(1, "S-1", Phase::Working);
        s.ticket = None;
        s.prs.clear();
        s.prs_unanswered.clear();
        s.artifacts.clear();
        s.subagents.clear();
        let key_of = |model: &BoardModel| keyed_groups(model, DEFAULT_AGENTS)[0].0.clone();
        let mut model = board_of(vec![s.clone()]);
        let (before, unit) = (key_of(&model), work_unit(&s));

        s.ticket = Some(crate::ticket::Ticket::synthetic(7, Some(crate::ticket::Status::Started)));
        model.apply(vec![s.clone()], Instant::now());
        assert_ne!(work_unit(&s), unit, "the work it is on changed");
        assert_eq!(key_of(&model), before, "the group did not");
        assert_eq!(keyed_groups(&model, DEFAULT_AGENTS)[0].2.first(), Some(&Kind::Issue(0)), "the issue joins at the head of it");

        s.prs.push(crate::pr::Pr::synthetic(1, crate::pr::Look::Open));
        model.apply(vec![s], Instant::now());
        assert_eq!(key_of(&model), before, "nor when it opens a pull request");
        assert!(keyed_groups(&model, DEFAULT_AGENTS)[0].2.contains(&Kind::Pr(0, 0)), "which joins it too");
    }


    /// A board with these sessions on it, laid out in a 980 pt window.
    fn board_with(infos: Vec<SessionInfo>) -> Board {
        let mut b = Board::new();
        b.model.apply(infos, Instant::now());
        b.model.settle();
        b.resize(980.0, 620.0);
        b
    }

    fn bare(n: u32, dir: &str) -> SessionInfo {
        let mut s = SessionInfo::synthetic(n, &format!("S-{n}"), Phase::Working);
        s.cwd = dir.into();
        s.ticket = None;
        s.prs.clear();
        s.prs_unanswered.clear();
        s.artifacts.clear();
        s.subagents.clear();
        s
    }

    /// A session that comes in makes a group of its own and leaves the
    /// others as they were: their keys stay, so they are not built again
    /// and turned in from scratch (#198).
    #[test]
    fn a_new_group_leaves_the_others_where_they_are() {
        let (a, b) = (bare(1, "/w/a"), bare(2, "/w/b"));
        let before: Vec<String> = keyed_groups(&board_of(vec![a.clone(), b.clone()]), DEFAULT_AGENTS).into_iter().map(|g| g.0).collect();
        let after: Vec<String> = keyed_groups(&board_of(vec![a, b, bare(3, "/w/c")]), DEFAULT_AGENTS).into_iter().map(|g| g.0).collect();
        assert_eq!(after.len(), 3);
        assert_eq!(&after[..2], &before[..], "the two that were there keep their keys and their order");
    }

    /// When one group outgrows a single tile every group widens (#173), and
    /// the frame the screen is laid out in follows: the width, how many go
    /// to a row and the centring, read from the board each time rather than
    /// fixed when the screen was built (#201).
    #[test]
    fn the_frame_follows_a_group_that_outgrows_one_tile() {
        let mut b = board_with(vec![bare(1, "/w/a"), bare(2, "/w/b")]);
        let narrow = frame_of(&b);
        assert_eq!(narrow.columns, NARROW);

        let mut grown = bare(1, "/w/a");
        grown.ticket = Some(crate::ticket::Ticket::synthetic(7, Some(crate::ticket::Status::Started)));
        grown.prs.push(crate::pr::Pr::synthetic(1, crate::pr::Look::Open));
        b.model.apply(vec![grown, bare(2, "/w/b")], Instant::now());
        let wide = frame_of(&b);
        assert_eq!(wide.columns, WIDE, "an issue, a session and a pull request are three tiles' worth");
        let room = b.window.0 / b.layout.zoom - 2.0 * MARGIN;
        assert_eq!(wide.per_row, groups_per_row(room, WIDE, b.settings.per_row()), "and the groups to a row are worked out again");
        assert_eq!(wide.inset, centring(room, WIDE, 2, wide.per_row), "as is the centring");
    }

    /// A press lands on what its tile is a tile of: a session jumps to its
    /// terminal, an issue opens in Linear (its app first), a pull request,
    /// a number GitHub did not answer for, and a page in the browser (#203).
    #[test]
    fn a_press_goes_where_its_tile_points() {
        let mut s = bare(1, "/w/a");
        s.ticket = Some(crate::ticket::Ticket::synthetic(7, Some(crate::ticket::Status::Started)));
        s.prs.push(crate::pr::Pr::synthetic(1, crate::pr::Look::Open));
        s.prs_unanswered.push(crate::pr::PrRef { repo: "sandbox/demo".into(), number: 2 });
        let b = board_with(vec![s.clone()]);
        let t = s.ticket.clone().unwrap();
        let pr = s.prs[0].clone();
        let unanswered = s.prs_unanswered[0].clone();

        assert!(matches!(press_of(&b, &TileKey::Session(s.session_id.clone())), Some(Press::Session(id)) if id == s.session_id));
        assert!(matches!(
            press_of(&b, &TileKey::Issue(t.key.clone())),
            Some(Press::Link { first, then, what: "Linear issue", .. }) if first == t.app_url() && then == t.url()
        ));
        assert!(matches!(
            press_of(&b, &TileKey::Pr(pr.url())),
            Some(Press::Link { then: Some(url), what: "pull request", .. }) if url == pr.url()
        ));
        assert!(matches!(
            press_of(&b, &TileKey::Unanswered(unanswered.url())),
            Some(Press::Link { then: Some(url), .. }) if url == unanswered.url()
        ));
        assert!(press_of(&b, &TileKey::Pr("https://github.com/o/r/pull/999".into())).is_none(), "a tile of nothing on the board goes nowhere");
    }

    /// The grid runs its tile list again and drops what the last run made;
    /// the tile's memo has to outlive that, or a tile built on the first run
    /// keeps the colours it had then (#211).
    #[test]
    fn a_tiles_memo_outlives_the_run_that_asked_for_it() {
        use crate::settings::BoardTheme;
        use nsh_core::element::{Runtime, create_root};
        // The engine's reactive graph, entered here as a running app has it.
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let (_root, ()) = create_root(|| {
            let s = bare(1, "/w/a");
            let mut board = board_with(vec![s.clone()]);
            board.settings.theme = BoardTheme::White;
            let ui = Ui::new(board);
            let key = TileKey::Session(s.session_id.clone());
            let memos = TileMemos::new();

            // The grid's first run asks for the memo, and is then dropped.
            let (run, first) = create_root(|| memos.of(&ui, &key));
            run.dispose();
            let white = first.get().unwrap().fill;

            ui.update(|b| b.settings.theme = BoardTheme::Orange);
            let orange = first.get().unwrap().fill;
            assert_ne!(white, orange, "the tile built on that run still follows the theme");
            assert_eq!(orange, theme::ORANGE.ink, "a board that prints paints every tile in its ink");
            assert!(memos.of(&ui, &key) == first, "and a later run gets the same memo");
        });
    }

}
