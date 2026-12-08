//! The window's size and the user's zoom.
//!
//! **Zoom moves only where someone asked for it** (#274): the keys
//! (`⌘+`, `⌘−`, `⌘0`) and the settings slider. Nothing is bound to the
//! wheel, and that absence is a decision rather than an oversight — see
//! the guard at the bottom of this file.

/// The window a fresh board opens at.
pub const DESIGN_W: f32 = 980.0;
pub const DESIGN_H: f32 = 620.0;
/// User zoom (⌘+ / ⌘-) is the only scaling: the board never grows with the
/// window (#19); a bigger window simply shows more of it.
pub const USER_ZOOM_MIN: f32 = 0.5;
pub const USER_ZOOM_MAX: f32 = 3.0;
pub const USER_ZOOM_STEP: f32 = 1.15;

/// The window in design units, at the user's zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub zoom: f32,
    pub width: f32,
    pub height: f32,
}

impl Layout {
    pub fn new(win_w: f32, win_h: f32, user_zoom: f32) -> Self {
        let zoom = user_zoom.clamp(USER_ZOOM_MIN, USER_ZOOM_MAX);
        Self { zoom, width: win_w / zoom, height: win_h / zoom }
    }
}

#[cfg(test)]
mod tests {
    /// The window does not listen to the wheel (#274).
    ///
    /// ⌘ + wheel was a browser's gesture, and it fired without anyone
    /// meaning it: macOS keeps sending momentum wheel events for about a
    /// second after the fingers leave the trackpad, so a ⌘ pressed for ⌘K
    /// or ⌘, lands on a scroll that is **still arriving** and the board
    /// shrinks on its own. The board has nothing to scroll either — tiles
    /// fold to the window instead of running off it.
    ///
    /// Read from the source because the binding is the bug: a handler that
    /// is there at all is already wrong, whatever it goes on to do with the
    /// event. The needle is split so this test does not match itself.
    #[test]
    fn the_window_does_not_listen_to_the_wheel() {
        let app = include_str!("ui/app.rs");
        let bind = concat!("on_", "wheel(");
        assert!(!app.contains(bind), "the window binds the wheel again — zoom is for the keys and the slider (#274)");
    }
}
