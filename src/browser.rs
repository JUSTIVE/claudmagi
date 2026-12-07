//! Opening a page where it is already open (#273).
//!
//! `open <url>` hands the address to the default browser, and Chrome's
//! answer to that is always a new tab: press the same pull request twice
//! and there are two of it. So before handing it over, the board asks
//! Chrome what it already has.
//!
//! **Apple events are the only way to ask.** Chrome keeps its open tabs in
//! an SNSS session file that is undocumented, binary and written when it
//! feels like it, and its DevTools protocol needs the browser to have been
//! started with `--remote-debugging-port`. The scripting interface is the
//! one supported road, and it costs a permission: the first ask puts up
//! macOS's Automation prompt, which needs `NSAppleEventsUsageDescription`
//! in the bundle to appear at all.
//!
//! **Not being able to ask is not a failure.** No permission, no Chrome
//! running, another browser entirely — every one of them falls back to
//! `open`, which is what the board did before (#58).

use std::process::{Command, Stdio};

/// One tab Chrome has open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tab {
    /// Chrome's own window id, which `focus` addresses the window by.
    pub window: i64,
    /// Its place in that window, counted from 1 as AppleScript counts.
    pub at: i64,
    pub url: String,
}

/// Whether a tab is showing the page `want` asks for (#273).
///
/// The same address, or somewhere inside it: a pull request tab that has
/// been read is sitting on `/files` or at a comment, and that is still the
/// page. The boundary is the point — without it `…/pull/1177` claims
/// `…/pull/11777`.
pub fn same_page(tab: &str, want: &str) -> bool {
    let tab = tab.trim();
    if tab == want {
        return true;
    }
    tab.strip_prefix(want).is_some_and(|rest| rest.starts_with(['/', '#', '?']))
}

/// The tab to go to, if Chrome has one: the first in its own order, so the
/// answer does not depend on which window happens to be in front.
pub fn pick<'a>(tabs: &'a [Tab], want: &str) -> Option<&'a Tab> {
    tabs.iter().find(|t| same_page(&t.url, want))
}

/// Whether this is a page a browser would open at all. `linear://` and
/// `warp://` are addressed to applications, and Chrome has never heard of
/// them.
pub fn is_page(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Asks Chrome for its tabs, without starting it.
///
/// `is running` first, and asked of the application rather than of System
/// Events: addressing a tab of an application that is not open would launch
/// it, and going through System Events would want a **second** Automation
/// permission for a question `is running` answers on its own.
///
/// The separators are made before the `tell` block on purpose: inside it,
/// `tab` is Chrome's own word for a tab, not the character.
const LIST: &str = r#"set sep to (ASCII character 9)
set nl to (ASCII character 10)
set out to ""
if application "Google Chrome" is running then
  tell application "Google Chrome"
    repeat with w in windows
      set i to 0
      repeat with t in tabs of w
        set i to i + 1
        set out to out & (id of w as text) & sep & (i as text) & sep & (URL of t as text) & nl
      end repeat
    end repeat
  end tell
end if
return out"#;

/// The tabs in `osascript`'s answer. A line that is not three fields is
/// skipped rather than taken for a tab.
pub fn parse(out: &str) -> Vec<Tab> {
    out.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let window = parts.next()?.trim().parse().ok()?;
            let at = parts.next()?.trim().parse().ok()?;
            let url = parts.next()?.trim().to_string();
            (!url.is_empty()).then_some(Tab { window, at, url })
        })
        .collect()
}

/// The script that brings `tab` to the front: its window's chosen tab, that
/// window in front of Chrome's others, and Chrome in front of everything.
pub fn focus_script(tab: &Tab) -> String {
    format!(
        "tell application \"Google Chrome\"\n  \
         set active tab index of window id {w} to {at}\n  \
         set index of window id {w} to 1\n  \
         activate\n\
         end tell",
        w = tab.window,
        at = tab.at
    )
}

fn run(script: &str) -> Option<String> {
    let out = Command::new("/usr/bin/osascript").arg("-e").arg(script).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Goes to the tab already showing `url`, if there is one. `false` means
/// nobody has it — or Chrome could not be asked, which reads the same from
/// here and is handled the same way: by opening it the old way.
pub fn show(url: &str) -> bool {
    if !is_page(url) {
        return false;
    }
    let Some(listing) = run(LIST) else { return false };
    let tabs = parse(&listing);
    let Some(tab) = pick(&tabs, url) else { return false };
    run(&focus_script(tab)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(window: i64, at: i64, url: &str) -> Tab {
        Tab { window, at, url: url.into() }
    }

    const PR: &str = "https://github.com/cookieplace/crepe/pull/11777";

    /// The same page, or somewhere inside it — and the boundary that keeps
    /// one pull request out of another's tab (#273).
    #[test]
    fn a_tab_is_the_page_when_it_is_that_page_or_inside_it() {
        assert!(same_page(PR, PR), "the address itself");
        for inside in ["/files", "/commits", "#issuecomment-1", "?w=1", "/files#diff-2"] {
            assert!(same_page(&format!("{PR}{inside}"), PR), "{inside} is still that pull request");
        }
        assert!(!same_page("https://github.com/cookieplace/crepe/pull/117770", PR), "a longer number is another one");
        assert!(!same_page("https://github.com/cookieplace/crepe/pull/1177", PR), "and a shorter one too");
        assert!(!same_page("https://github.com/cookieplace/other/pull/11777", PR), "another repository");
        assert!(!same_page("", PR));
    }

    /// Chrome's own order decides, not whichever window is in front.
    #[test]
    fn the_first_tab_that_has_it_wins() {
        let tabs = vec![
            tab(1, 1, "https://linear.app/cookieplace/inbox"),
            tab(1, 4, &format!("{PR}/files")),
            tab(9, 2, PR),
        ];
        assert_eq!(pick(&tabs, PR), Some(&tabs[1]), "the one Chrome lists first");
        assert_eq!(pick(&tabs, "https://example.com"), None);
        assert_eq!(pick(&[], PR), None);
    }

    /// Only a page goes to the browser: the rest are addressed to
    /// applications, and asking Chrome about them is a wasted round trip.
    #[test]
    fn only_a_web_page_is_the_browser_s() {
        assert!(is_page("https://github.com/o/r/pull/1") && is_page("http://localhost:3000"));
        for app in ["linear://cookieplace/issue/DEV-1", "warp://launch/claudmagi-newwork", "claude://code/cse_1", "x-apple.systempreferences:com.apple.x"] {
            assert!(!is_page(app), "{app} is not Chrome's");
        }
        assert!(!show("linear://cookieplace/issue/DEV-1"), "and is never even asked about");
    }

    /// What `osascript` hands back, and what it does when a line is not a
    /// tab (Chrome shut, an error line, a blank).
    #[test]
    fn the_answer_reads_as_tabs_or_as_nothing() {
        let out = format!("17\t1\thttps://linear.app/x\n17\t2\t{PR}/files\n42\t1\thttps://example.com\n");
        assert_eq!(parse(&out), vec![tab(17, 1, "https://linear.app/x"), tab(17, 2, &format!("{PR}/files")), tab(42, 1, "https://example.com")]);
        assert!(parse("").is_empty(), "Chrome is not running");
        assert!(parse("execution error: not authorised (-1743)").is_empty(), "nor is a complaint a tab");
        assert!(parse("17\t1\t\n17\t\n\t\t\n").is_empty(), "nor a line with no address");
    }

    /// The script addresses the window by Chrome's own id rather than by
    /// its place, which moves the moment a window is raised.
    #[test]
    fn the_focus_script_names_the_window_by_id() {
        let script = focus_script(&tab(17, 3, PR));
        assert!(script.contains("window id 17"), "{script}");
        assert!(script.contains("set active tab index of window id 17 to 3"), "{script}");
        assert!(script.contains("activate"), "{script}");
        assert!(!script.contains("window 17"), "a window's index is not its id: {script}");
    }

    /// Chrome is asked whether it is running before it is addressed:
    /// talking to a tab of an application that is not open starts it, and
    /// the board must not open a browser to find out it had nothing. The
    /// question goes to the application itself, not to System Events, which
    /// would want a second Automation permission of its own.
    #[test]
    fn chrome_is_not_started_just_to_be_asked() {
        let gate = LIST.find("if application \"Google Chrome\" is running then").expect("the gate");
        let talk = LIST.find("tell application \"Google Chrome\"").expect("the part that addresses Chrome");
        assert!(gate < talk, "the gate has to come first:\n{LIST}");
        assert!(!LIST.contains("System Events"), "one permission, not two:\n{LIST}");
    }

    /// The field separator is made outside the `tell` block: inside it,
    /// `tab` is Chrome's word for a tab and not the character, which would
    /// put the word "tab" in the middle of every line.
    #[test]
    fn the_separator_is_not_chrome_s_word_for_a_tab() {
        let made = LIST.find("set sep to (ASCII character 9)").expect("the separator");
        let talk = LIST.find("tell application \"Google Chrome\"").expect("the tell block");
        assert!(made < talk, "{LIST}");
        let inside = &LIST[talk..];
        assert!(!inside.contains("& tab &") && !inside.contains("& linefeed &"), "a Chrome word is in the line:\n{inside}");
    }
}
