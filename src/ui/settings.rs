//! Settings panel (⌘, or the settings button): board background, Metro
//! accent, UI size, how many groups stand in a row and how many subagent
//! tiles a session shows.

use nsh_core::prelude::*;
use nsh_metro::{Accent, Mode, Theme, label, palette, radio_button, slider, text_box};

use crate::settings::{AGENTS_MAX, AGENTS_MIN, BoardTheme, PER_ROW_MAX, PER_ROW_MIN};
use crate::ui::metro;
use crate::ui::panel::{Which, button, flyout, hint, section};
use crate::ui::state::{Board, Ui};
use crate::zoom;

const ZOOM_PRESETS: [f32; 5] = [0.5, 0.75, 1.0, 1.5, 2.0];
/// One block of small tiles, two, three, four.
const AGENT_PRESETS: [usize; 4] = [4, 8, 12, 16];
/// Groups to a row (#287): the old four, and on up to twelve.
const PER_ROW_PRESETS: [usize; 4] = [4, 6, 8, 12];
/// The twenty accents as a 10 × 2 grid of swatches, the way the phone's
/// accent picker laid them out as tiles.
const SWATCH: f32 = 26.0;
const SWATCH_GAP: f32 = 2.0;

/// The keys the panel promises. Only gestures the board actually has
/// (#274): the wheel is not one of them any more, and a line that keeps
/// offering it teaches the board's own user a move that does nothing.
const KEYS_HINT: &str = "⌘+ ⌘− ⌘0 · ⌘, toggles this panel · settings persist";

/// The commit this binary was built from, six digits, with a `+` when the
/// tree had changes the commit does not (#276). From `build.rs`.
const BUILD: &str = env!("CLAUDMAGI_COMMIT");

/// Zoom ↔ slider position (0–1), linear over the allowed range.
fn zoom_to_unit(zoom: f32) -> f32 {
    ((zoom - zoom::USER_ZOOM_MIN) / (zoom::USER_ZOOM_MAX - zoom::USER_ZOOM_MIN)).clamp(0.0, 1.0)
}

fn unit_to_zoom(v: f32) -> f32 {
    zoom::USER_ZOOM_MIN + v.clamp(0.0, 1.0) * (zoom::USER_ZOOM_MAX - zoom::USER_ZOOM_MIN)
}

pub fn set_theme(b: &mut Board, theme: BoardTheme) {
    if b.settings.theme != theme {
        b.settings.theme = theme;
        b.settings.save();
        // The panels follow the board: dark board, dark Metro ground.
        metro::sync(&b.settings);
    }
}

/// Subagent count ↔ slider position (0–1), one step per tile.
fn agents_to_unit(n: usize) -> f32 {
    (n.clamp(AGENTS_MIN, AGENTS_MAX) - AGENTS_MIN) as f32 / (AGENTS_MAX - AGENTS_MIN) as f32
}

fn unit_to_agents(v: f32) -> usize {
    AGENTS_MIN + (v.clamp(0.0, 1.0) * (AGENTS_MAX - AGENTS_MIN) as f32).round() as usize
}

pub fn set_agents(b: &mut Board, n: usize) {
    let n = n.clamp(AGENTS_MIN, AGENTS_MAX);
    if b.settings.agents != n {
        b.settings.agents = n;
        b.settings.save();
    }
}

/// Groups-to-a-row ceiling ↔ slider position (0–1), one step per group.
fn per_row_to_unit(n: usize) -> f32 {
    (n.clamp(PER_ROW_MIN, PER_ROW_MAX) - PER_ROW_MIN) as f32 / (PER_ROW_MAX - PER_ROW_MIN) as f32
}

fn unit_to_per_row(v: f32) -> usize {
    PER_ROW_MIN + (v.clamp(0.0, 1.0) * (PER_ROW_MAX - PER_ROW_MIN) as f32).round() as usize
}

pub fn set_per_row(b: &mut Board, n: usize) {
    let n = n.clamp(PER_ROW_MIN, PER_ROW_MAX);
    if b.settings.per_row != n {
        b.settings.per_row = n;
        b.settings.save();
    }
}

pub fn set_accent(b: &mut Board, accent: Accent) {
    if b.settings.accent != accent.name() {
        b.settings.accent = accent.name().into();
        b.settings.save();
        metro::sync(&b.settings);
    }
}

/// Opens `settings.json` in whatever opens text, so the rules that have no
/// control of their own can be edited (#267).
fn open_settings_file() {
    let Some(path) = crate::settings::settings_path() else { return };
    // The file is only written when something changes; a board that has
    // never been touched has none to open.
    if !path.exists() {
        crate::settings::Settings::load().save();
    }
    let _ = std::process::Command::new("/usr/bin/open").arg("-t").arg(path).status();
}

pub fn panel(ui: &Ui) -> AnyElement {
    flyout(ui, Which::Settings, nsh_metro::FlyoutWidth::Narrow, |_| "settings".into(), body)
}

fn body(ui: &Ui) -> AnyElement {
    let mut themes = view();
    for t in BoardTheme::ALL {
        let (on, set) = (ui.memo(move |b| b.settings.theme == t), ui.clone());
        themes = themes.child(
            radio_button(move || on.get())
                .label(t.label().to_lowercase())
                .on_select(move || set.update(|b| set_theme(b, t))),
        );
    }

    let mut swatches = view().flex_row().flex_wrap().gap(px(SWATCH_GAP)).w(px(10.0 * SWATCH + 9.0 * SWATCH_GAP));
    for a in Accent::ALL {
        let (on, set) = (ui.memo(move |b| metro::accent_of(&b.settings.accent) == a), ui.clone());
        let chosen = move || on.get();
        swatches = swatches.child(
            view()
                .size(px(SWATCH))
                .bg(a.color())
                .cursor_pointer()
                .border(px(2.))
                .border_color(move || if chosen() { palette().foreground } else { Hsla::transparent_black() })
                .hover(|s| s.opacity(0.8))
                .on_press(move || set.update(|b| set_accent(b, a))),
        );
    }
    // Under the twenty, the one macOS's settings chose: a strip the grid's
    // width, painted in that accent now (in the shade for the ground), so
    // changing it in System Settings repaints the strip and, when it is
    // the chosen one, everything in the accent.
    let system = {
        let (on, set) = (ui.memo(|b| metro::accent_of(&b.settings.accent) == Accent::System), ui.clone());
        let shade = || Accent::System.shade(global::<Theme>().get().mode == Mode::Dark);
        view()
            .mt(px(SWATCH_GAP))
            .w(px(10.0 * SWATCH + 9.0 * SWATCH_GAP))
            .h(px(SWATCH))
            .px(px(8.))
            .justify_center()
            .bg(shade)
            .cursor_pointer()
            .border(px(2.))
            .border_color(move || if on.get() { palette().foreground } else { Hsla::transparent_black() })
            .hover(|s| s.opacity(0.8))
            .on_press(move || set.update(|b| set_accent(b, Accent::System)))
            .child(label("system").text_size(px(metro::SMALL)).text_color(Accent::System.ink()))
    };
    let current = {
        let name = ui.memo(|b| metro::accent_of(&b.settings.accent).name());
        move || SharedString::from(name.get())
    };

    let mut presets = view().flex_row().flex_wrap().gap(px(4.));
    for z in ZOOM_PRESETS {
        let (on, set) = (ui.memo(move |b| (b.settings.zoom - z).abs() < 0.01), ui.clone());
        presets = presets.child(button(
            format!("{:.0}%", z * 100.0),
            move || on.get(),
            move || set.update(|b| b.set_zoom(z)),
        ));
    }
    let (zoom_now, set) = (ui.memo(|b| (b.settings.zoom * 1000.0).round() as i32), ui.clone());
    let zoom_slider = slider(move || zoom_to_unit(zoom_now.get() as f32 / 1000.0))
        .header(move || SharedString::from(format!("{:.0}%", zoom_now.get() as f32 / 10.0)))
        .on_change(move |v| set.update(|b| b.set_zoom(unit_to_zoom(v))));

    let mut agent_presets = view().flex_row().flex_wrap().gap(px(4.));
    for n in AGENT_PRESETS {
        let (on, set) = (ui.memo(move |b| b.settings.agents() == n), ui.clone());
        agent_presets = agent_presets.child(button(n.to_string(), move || on.get(), move || set.update(|b| set_agents(b, n))));
    }
    let (agents_now, set) = (ui.memo(|b| b.settings.agents()), ui.clone());
    let agents_slider = slider(move || agents_to_unit(agents_now.get()))
        .header(move || SharedString::from(format!("{} per session", agents_now.get())))
        .on_change(move |v| set.update(|b| set_agents(b, unit_to_agents(v))));

    // The most groups to a row (#287). A ceiling: the header says so,
    // because on a window that fits fewer the board shows fewer.
    let mut per_row_presets = view().flex_row().flex_wrap().gap(px(4.));
    for n in PER_ROW_PRESETS {
        let (on, set) = (ui.memo(move |b| b.settings.per_row() == n), ui.clone());
        per_row_presets =
            per_row_presets.child(button(n.to_string(), move || on.get(), move || set.update(|b| set_per_row(b, n))));
    }
    let (per_row_now, set) = (ui.memo(|b| b.settings.per_row()), ui.clone());
    let per_row_slider = slider(move || per_row_to_unit(per_row_now.get()))
        .header(move || SharedString::from(format!("up to {} a row", per_row_now.get())))
        .on_change(move |v| set.update(|b| set_per_row(b, unit_to_per_row(v))));

    // The way back for anything put away by hand (#194). Only when there is
    // something to bring back.
    let put_away = {
        let ui = ui.clone();
        dynamic(move || {
            let n = ui.read(|b| b.settings.dismissed.len());
            if n == 0 {
                return view().into_element();
            }
            let back = ui.clone();
            section("put away")
                .child(hint(format!("{n} merged pull request(s) hidden")))
                .child(button("bring back", || false, move || back.update(crate::ui::tiles::restore_dismissed)))
                .into_element()
        })
    };

    // What `newwork` on a queued ticket runs, and where (#265, #266, #267).
    // Shown rather than edited here: the value is a shell line and a list
    // of paths, which wants a text editor, not a panel — so the panel says
    // what it is and opens the file it is in.
    let newwork = {
        let ui = ui.clone();
        dynamic(move || {
            let rules = ui.read(|b| b.settings.newwork.clone());
            let mut lines = view().gap(px(2.)).child(hint(rules.command.clone()));
            for (team, dir) in &rules.dirs {
                lines = lines.child(hint(format!("{team} → {dir}")));
            }
            section("newwork")
                .child(lines.child(hint(format!("· → {}", rules.dir))))
                .child(button("edit", || false, open_settings_file))
                .into_element()
        })
    };

    // The Linear key the inbox and the queue spend (#241, #264), put in
    // here rather than with `security` in a terminal. It goes to the login
    // keychain, never to settings.json, and the box is masked and cleared
    // once it is handed over.
    let linear = {
        let ui = ui.clone();
        let draft = signal(String::new());
        let status = {
            let ui = ui.clone();
            move || {
                SharedString::from(ui.read(|b| {
                    let source = match b.linear_key {
                        crate::inbox::KeySource::Env => "using LINEAR_API_KEY from the environment",
                        crate::inbox::KeySource::Keychain => "key in keychain",
                        crate::inbox::KeySource::None => "no key",
                    };
                    match &b.linear_key_note {
                        Some(note) => format!("{source} · {note}"),
                        None => source.to_string(),
                    }
                }))
            }
        };
        let (submit, save, remove) = (ui.clone(), ui.clone(), ui.clone());
        let save_draft = move |ui: &Ui, text: String| {
            match crate::inbox::clean_key(&text) {
                Ok(key) => {
                    draft.set(String::new());
                    crate::ui::app::set_linear_key(ui, Some(key));
                }
                Err(e) => ui.update(|b| b.linear_key_note = Some(e)),
            }
        };
        let save_on_submit = save_draft.clone();
        section("linear")
            .child(
                text_box(draft)
                    .masked()
                    .placeholder("lin_api_…")
                    .on_submit(move |text| save_on_submit(&submit, text)),
            )
            .child(
                view()
                    .flex_row()
                    .gap(px(4.))
                    .child(button("save", || false, move || save_draft(&save, draft.get_untracked())))
                    .child(button("remove", || false, move || crate::ui::app::set_linear_key(&remove, None))),
            )
            .child(label(status).text_size(px(metro::BODY)).text_color(move || palette().subtle))
            .child(hint("linear → settings → security & access → personal api keys"))
    };

    view()
        .child(section("background").child(themes))
        .child(
            section("accent")
                .child(view().child(swatches).child(system))
                .child(label(current).text_size(px(metro::BODY)).text_color(move || palette().accent)),
        )
        .child(section("ui size").child(zoom_slider).child(presets))
        .child(
            section("groups per row")
                .child(per_row_slider)
                .child(per_row_presets)
                .child(hint("fewer when the window is narrower")),
        )
        .child(section("subagent tiles").child(agents_slider).child(agent_presets))
        .child(linear)
        .child(put_away)
        .child(newwork)
        .child(hint(KEYS_HINT))
        .child(hint(format!("build {BUILD}")))
        .into_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_slider_maps_the_whole_range() {
        assert_eq!(zoom_to_unit(zoom::USER_ZOOM_MIN), 0.0);
        assert_eq!(zoom_to_unit(zoom::USER_ZOOM_MAX), 1.0);
        for z in ZOOM_PRESETS {
            assert!((unit_to_zoom(zoom_to_unit(z)) - z).abs() < 1e-5);
        }
    }

    /// The panel names a commit, not whatever `git` happened to print.
    #[test]
    fn build_is_six_digits_of_a_commit() {
        if BUILD == "unknown" {
            return;
        }
        let hash = BUILD.strip_suffix('+').unwrap_or(BUILD);
        assert_eq!(hash.len(), 6, "{BUILD}");
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()), "{BUILD}");
    }

    #[test]
    fn per_row_slider_steps_through_every_count() {
        assert_eq!(unit_to_per_row(0.0), PER_ROW_MIN);
        assert_eq!(unit_to_per_row(1.0), PER_ROW_MAX);
        for n in PER_ROW_MIN..=PER_ROW_MAX {
            assert_eq!(unit_to_per_row(per_row_to_unit(n)), n);
        }
    }

    #[test]
    fn agents_slider_steps_through_every_count() {
        assert_eq!(unit_to_agents(0.0), AGENTS_MIN);
        assert_eq!(unit_to_agents(1.0), AGENTS_MAX);
        for n in AGENTS_MIN..=AGENTS_MAX {
            assert_eq!(unit_to_agents(agents_to_unit(n)), n);
        }
    }
}
