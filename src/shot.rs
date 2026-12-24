//! `--shot out.png`: the board drawn off screen, for checking how it looks
//! without the screen (#283).
//!
//! The window opens far outside every display, so nobody sees it and a
//! locked screen does not matter, and after the board has settled its
//! layer tree is drawn **in this process** (`CALayer renderInContext`)
//! into a bitmap that is written as a PNG; then the app quits. The window
//! server is not asked for anything — no Screen Recording permission, no
//! window on screen.
//!
//! What it cannot show: Core Animation's own effects (backdrop blur, 3D
//! transforms), which `renderInContext` flattens or leaves out — the board
//! at rest has none — and motion, since it draws the model tree, where
//! every animation has already landed.
//!
//! ```text
//! claudmagi --shot out.png [--sandbox N] [--panel settings|list|dev|inbox|search]
//!                          [--theme white|orange|dark] [--per-row N] [--wait MS]
//! CLAUDMAGI_WINDOW=WxH sets the size, as for a normal run.
//! ```
//!
//! `--theme` and `--per-row` are applied without saving, so `settings.json` keeps the
//! user's own.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use crate::settings::BoardTheme;
use crate::ui::panel::Which;

/// What one `--shot` run draws.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub path: PathBuf,
    /// Sandbox sessions to show in place of the live ones.
    pub sandbox: Option<usize>,
    pub panel: Option<Which>,
    pub theme: Option<BoardTheme>,
    /// The most groups to a row (#287), in place of the saved one.
    pub per_row: Option<usize>,
    /// How long the board gets to settle (tiles turn in, the first poll
    /// lands) before it is drawn.
    pub wait: Duration,
}

/// Long enough for the first poll and the tiles' entrance.
const WAIT_MS: u64 = 2500;

static PLAN: OnceLock<Plan> = OnceLock::new();

/// The plan the arguments ask for, if they ask for a shot.
pub fn parse(args: &[String]) -> Result<Option<Plan>, String> {
    let Some(i) = args.iter().position(|a| a == "--shot") else { return Ok(None) };
    let path = args.get(i + 1).filter(|p| !p.starts_with("--")).ok_or("usage: --shot <out.png>")?;
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|j| args.get(j + 1)).cloned();
    let sandbox = value("--sandbox").map(|n| n.parse::<usize>().map_err(|_| format!("--sandbox {n}: not a count"))).transpose()?;
    let panel = value("--panel")
        .map(|p| match p.as_str() {
            "settings" => Ok(Which::Settings),
            "list" => Ok(Which::List),
            "dev" | "test" => Ok(Which::Dev),
            "inbox" => Ok(Which::Inbox),
            "search" => Ok(Which::Search),
            other => Err(format!("--panel {other}: settings, list, dev, inbox or search")),
        })
        .transpose()?;
    let theme = value("--theme")
        .map(|t| BoardTheme::ALL.into_iter().find(|b| b.label().eq_ignore_ascii_case(&t)).ok_or(format!("--theme {t}: white, orange or dark")))
        .transpose()?;
    let per_row = value("--per-row").map(|n| n.parse::<usize>().map_err(|_| format!("--per-row {n}: not a count"))).transpose()?;
    let wait = value("--wait").map(|w| w.parse::<u64>().map_err(|_| format!("--wait {w}: not milliseconds"))).transpose()?.unwrap_or(WAIT_MS);
    Ok(Some(Plan { path: PathBuf::from(path), sandbox, panel, theme, per_row, wait: Duration::from_millis(wait) }))
}

pub fn set(plan: Plan) {
    let _ = PLAN.set(plan);
}

pub fn plan() -> Option<&'static Plan> {
    PLAN.get()
}

/// Far outside every display: the window opens there, out of sight.
pub const OFF_SCREEN: (f32, f32) = (-30000., -30000.);

/// Draws the app's visible window into `path` and quits; on the main
/// thread, where AppKit has to be asked.
pub fn take(path: PathBuf) {
    dispatch2::DispatchQueue::main().exec_async(move || {
        let code = match draw(&path) {
            Ok(()) => {
                println!("{}", path.display());
                0
            }
            Err(e) => {
                eprintln!("shot: {e}");
                1
            }
        };
        std::process::exit(code);
    });
}

fn draw(path: &std::path::Path) -> Result<(), String> {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSBitmapImageFileType, NSBitmapImageRep, NSGraphicsContext};
    use objc2_foundation::NSDictionary;

    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    // The board is the app's one titled window; the host the backend keeps
    // and any popup are not visible ones with content of that size.
    let window = app
        .windows()
        .to_vec()
        .into_iter()
        .filter(|w| w.isVisible())
        .max_by(|a, b| {
            let (fa, fb) = (a.frame().size, b.frame().size);
            (fa.width * fa.height).total_cmp(&(fb.width * fb.height))
        })
        .ok_or("no window is open")?;
    let view = window.contentView().ok_or("the window has no content")?;
    let layer = view.layer().ok_or("the content view has no layer")?;
    let size = view.bounds().size;
    let scale = window.backingScaleFactor();
    let (w, h) = ((size.width * scale).round() as isize, (size.height * scale).round() as isize);
    if w <= 0 || h <= 0 {
        return Err("the window has no size".into());
    }
    // SAFETY: a fresh RGBA bitmap the size of the view in pixels; the
    // colour space name is AppKit's constant.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            w,
            h,
            8,
            4,
            true,
            false,
            objc2_app_kit::NSDeviceRGBColorSpace,
            0,
            0,
        )
    }
    .ok_or("cannot make a bitmap")?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep).ok_or("cannot draw into the bitmap")?;
    let cg = context.CGContext();
    // A bitmap context's origin is its bottom left; the layer tree is laid
    // out from the top left when the view is flipped, as nsh's are.
    if view.isFlipped() {
        objc2_core_graphics::CGContext::translate_ctm(Some(&cg), 0.0, h as f64);
        objc2_core_graphics::CGContext::scale_ctm(Some(&cg), scale, -scale);
    } else {
        objc2_core_graphics::CGContext::scale_ctm(Some(&cg), scale, scale);
    }
    layer.renderInContext(&cg);
    context.flushGraphics();
    // SAFETY: PNG with no properties.
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }
        .ok_or("cannot encode the bitmap as PNG")?;
    std::fs::write(path, data.to_vec()).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn a_shot_is_asked_for_by_its_flag_and_its_options_read() {
        assert_eq!(parse(&args("--list")), Ok(None));
        let p = parse(&args("--shot a.png --sandbox 6 --panel settings --theme dark --per-row 8 --wait 900")).unwrap().unwrap();
        assert_eq!(p.per_row, Some(8));
        assert_eq!(p.path, PathBuf::from("a.png"));
        assert_eq!((p.sandbox, p.panel, p.theme), (Some(6), Some(Which::Settings), Some(BoardTheme::Dark)));
        assert_eq!(p.wait, Duration::from_millis(900));
        let bare = parse(&args("--shot b.png")).unwrap().unwrap();
        assert_eq!((bare.sandbox, bare.panel, bare.theme, bare.wait), (None, None, None, Duration::from_millis(WAIT_MS)));
    }

    #[test]
    fn a_shot_without_a_path_or_with_a_bad_option_is_refused() {
        assert!(parse(&args("--shot")).is_err());
        assert!(parse(&args("--shot --sandbox 3")).is_err());
        assert!(parse(&args("--shot a.png --panel nope")).is_err());
        assert!(parse(&args("--shot a.png --sandbox many")).is_err());
        assert!(parse(&args("--shot a.png --theme pink")).is_err());
    }
}
