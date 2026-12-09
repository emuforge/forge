//! **A player who starts the app without a game picks one,** in the system's own window for
//! opening files, as the Android app does (`standalone/android.rs`). It is what happens when the
//! app is opened from the Finder, the Dock or Launchpad, which give it no arguments. macOS has
//! it (NSOpenPanel); other desktops do not yet ([`AVAILABLE`]), and say "which game?" as before.
//!
//! It runs in the event loop, once the system has finished starting the app, and before the
//! game's window opens. Shown before the event loop runs, the window made macOS finish starting
//! the app before winit listened: the app had no menu, and the game's window never came to the
//! front.

use std::path::PathBuf;

/// Whether this system has a window for picking a game.
pub(crate) const AVAILABLE: bool = cfg!(target_os = "macos");

/// Shows the window for picking a game for `emulator`, with files whose names end in one of
/// `kinds` (without the dot), and gives the one that was picked, or none if the player did not
/// pick one.
#[cfg(target_os = "macos")]
pub(crate) fn pick_game(emulator: &str, kinds: &[String]) -> Result<Option<PathBuf>, String> {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};
    use objc2_uniform_type_identifiers::UTType;

    let main = MainThreadMarker::new().ok_or("a game is picked on the main thread")?;
    // In front of what the player started the app from, such as the Finder.
    #[allow(deprecated, reason = "NSApplication's activate() needs macOS 14, and this runs on 12")]
    NSApplication::sharedApplication(main).activateIgnoringOtherApps(true);
    let panel = NSOpenPanel::openPanel(main);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setTitle(Some(&NSString::from_str(&format!("Open a game in {emulator}"))));
    panel.setMessage(Some(&NSString::from_str(&format!("Choose a game for {emulator}"))));
    let types: Vec<Retained<UTType>> = kinds
        .iter()
        .filter_map(|kind| UTType::typeWithFilenameExtension(&NSString::from_str(kind)))
        .collect();
    if !types.is_empty() {
        panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
    }
    if panel.runModal() != NSModalResponseOK {
        return Ok(None);
    }
    let path =
        panel.URL().and_then(|url| url.path()).ok_or("the game that was picked has no path")?;
    Ok(Some(PathBuf::from(path.to_string())))
}

/// There is no window for picking a game here yet ([`AVAILABLE`]).
#[cfg(not(target_os = "macos"))]
pub(crate) fn pick_game(_emulator: &str, _kinds: &[String]) -> Result<Option<PathBuf>, String> {
    Err("which game?".into())
}
