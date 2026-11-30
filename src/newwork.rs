//! Starting `/newwork` on a ticket off the queue (#265).
//!
//! The board can already say *what has not begun* (#264); this is the one
//! thing worth doing about it from here — a right-click on a queued tile and
//! the work is under way in Warp.
//!
//! **Warp is handed a launch configuration.** Two ways in were measured:
//!
//! - `warp://action/open_tab_config?name=…`, over a TOML file in
//!   `~/.warp/tab_configs/`, opens a **tab** and its `commands` field is
//!   exactly what is wanted — but it answered once and then never again,
//!   not for a brand-new file and not after twenty seconds' wait.
//! - `warp://launch/<name>`, over a YAML file in
//!   `~/.warp/launch_configurations/`, answered **every time**, running the
//!   command in a new window.
//!
//! So the window it is. A mechanism that works four times out of five is no
//! mechanism for a button, and this is the one Warp documents.
//!
//! **The command and the directories are the settings file's** (#266, #267),
//! not this module's: which repository a team's tickets are worked in is
//! the machine's business, and `{ticket}` is the only thing substituted.

use std::path::PathBuf;

use crate::settings::{NewWork, TICKET};

/// The launch configuration's name, and so its file's. One name, rewritten
/// each time: a file per ticket would fill Warp's own launch list with
/// rubbish that nobody put there.
pub const CONFIG: &str = "claudmagi-newwork";

/// Where Warp keeps them, under the home directory.
pub const CONFIG_DIR: &str = ".warp/launch_configurations";

/// The team a ticket belongs to: what stands before the dash (#266).
/// `PJM-2958` → `PJM`. A key with no dash is its own team.
pub fn team(key: &str) -> &str {
    key.split_once('-').map(|(t, _)| t).unwrap_or(key)
}

/// Where a ticket's work is done (#266): its team's directory, or the one
/// kept for teams with no entry of their own.
pub fn dir_of(key: &str, s: &NewWork) -> String {
    expand(s.dirs.get(team(key)).unwrap_or(&s.dir))
}

/// What is run there (#267): the settings' command with the issue key in
/// place of `{ticket}`.
pub fn command_of(key: &str, s: &NewWork) -> String {
    s.command.replace(TICKET, key)
}

/// `~` and `~/…` against the home directory; everything else as written.
fn expand(path: &str) -> String {
    let Some(home) = dirs::home_dir().map(|h| h.display().to_string()) else { return path.to_string() };
    match path {
        "~" => home,
        p => match p.strip_prefix("~/") {
            Some(rest) => format!("{home}/{rest}"),
            None => p.to_string(),
        },
    }
}

/// A YAML single-quoted scalar: the one quoting that needs no knowledge of
/// what is inside it. A command is somebody's shell line, so it will hold
/// double quotes and slashes, and the key may hold neither — only `'` has
/// to be said twice.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The launch configuration Warp is handed: one window, one tab, in the
/// ticket's directory, running the command.
pub fn config_yaml(key: &str, s: &NewWork) -> String {
    format!(
        "---\nname: {}\nwindows:\n  - tabs:\n      - layout:\n          cwd: {}\n          commands:\n            - exec: {}\n",
        quoted(CONFIG),
        quoted(&dir_of(key, s)),
        quoted(&command_of(key, s)),
    )
}

fn config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(CONFIG_DIR).join(format!("{CONFIG}.yaml")))
}

/// Writes the configuration and asks Warp to open it. The `open` returns at
/// once; whether Warp then does its part is Warp's to say.
pub fn start(key: &str, s: &NewWork) -> Result<String, String> {
    let path = config_path().ok_or("no home directory")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, config_yaml(key, s)).map_err(|e| e.to_string())?;
    let url = format!("warp://launch/{CONFIG}");
    match crate::pr::open(&url) {
        Ok(true) => Ok(command_of(key, s)),
        Ok(false) => Err(format!("`open` refused {url}")),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> NewWork {
        NewWork::default()
    }

    /// The team is the key's own front half, and it picks the directory
    /// (#266). A team nobody wrote down falls back rather than failing.
    #[test]
    fn the_team_in_the_key_picks_the_directory() {
        assert_eq!(team("PJM-2958"), "PJM");
        assert_eq!(team("DEV-6603"), "DEV");
        assert_eq!(team("NOPE"), "NOPE", "a key with no dash is its own team");
        let s = rules();
        assert!(dir_of("PJM-2958", &s).ends_with("/crepe/yoshi"), "{}", dir_of("PJM-2958", &s));
        assert!(dir_of("DEV-6603", &s).ends_with("/crepe/frontend"), "{}", dir_of("DEV-6603", &s));
        assert_ne!(dir_of("PJM-1", &s), dir_of("DEV-1", &s), "the two teams are not worked in one place");
        let home = dirs::home_dir().map(|h| h.display().to_string()).unwrap_or_default();
        assert_eq!(dir_of("ZZZ-1", &s), home, "a team with no entry falls back rather than failing");
        assert!(!dir_of("PJM-1", &s).starts_with('~'), "the tilde is spent before Warp sees it");
    }

    /// The command is the file's, and the key is the one thing put into it
    /// (#267).
    #[test]
    fn the_command_is_the_file_s_with_the_key_in_it() {
        let s = rules();
        assert_eq!(command_of("PJM-2958", &s), "claude \"/newwork PJM-2958\"");
        let mine = NewWork { command: "do {ticket} twice: {ticket}".into(), ..rules() };
        assert_eq!(command_of("DEV-1", &mine), "do DEV-1 twice: DEV-1", "every mention of it");
        let none = NewWork { command: "plain".into(), ..rules() };
        assert_eq!(command_of("DEV-1", &none), "plain", "a command that does not want the key keeps its word");
    }

    /// Warp is handed one window with one tab in the ticket's directory,
    /// and whatever is in the command survives the quoting — a shell line
    /// is full of quotes and slashes.
    #[test]
    fn the_configuration_says_where_and_what() {
        let s = rules();
        let yaml = config_yaml("PJM-2958", &s);
        for wanted in ["name: 'claudmagi-newwork'", "windows:", "- tabs:", "cwd: '", "/crepe/yoshi'", "- exec: '"] {
            assert!(yaml.contains(wanted), "{wanted} missing from\n{yaml}");
        }
        assert!(yaml.contains(r#"claude "/newwork PJM-2958""#), "the command goes in as written:\n{yaml}");
        let awkward = NewWork { command: "echo 'it''s' \"fine\"".into(), ..rules() };
        let yaml = config_yaml("DEV-1", &awkward);
        let line = yaml.lines().find(|l| l.contains("exec")).expect("an exec line");
        assert!(line.ends_with('\''), "the scalar closes: {line}");
        assert_eq!(line.matches("''").count(), 4, "every apostrophe is said twice: {line}");
    }
}
