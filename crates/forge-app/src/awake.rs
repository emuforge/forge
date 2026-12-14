//! **Keeping the screen awake while a game runs**, as a player who holds a gamepad or watches a
//! movie touches no keyboard or mouse, which is all that a desktop counts. It is on only while
//! the game runs: not while it is paused in its menu, not after it stopped, and never after it
//! ended. Nothing is linked for it, and nothing is opened before a game first runs.
//!
//! | System | How |
//! |---|---|
//! | Linux | the desktop's `org.freedesktop.ScreenSaver.Inhibit` on the session's D-Bus (KDE Plasma has it; other desktops were not checked), spoken here over the bus's socket: no D-Bus library. The desktop lets go when the app's connection closes, so a crash leaves nothing behind |
//! | Android | the window's `FLAG_KEEP_SCREEN_ON` (`standalone::android`) |
//! | Windows | `SetThreadExecutionState` |
//! | macOS | an IOKit power assertion that keeps the display on |
//!
//! `FORGE_NO_AWAKE` turns it off, as it is for a test on a hidden screen (`tools/drive.py`): the
//! desktop of the person at the computer is not the hidden screen's.

/// Whether the app may keep the screen awake: not when `FORGE_NO_AWAKE` is set.
pub fn allowed() -> bool {
    std::env::var_os("FORGE_NO_AWAKE").is_none()
}

/// **Keeps the screen awake while it is told to.** Telling it the same again costs nothing, so a
/// loop can tell it every turn. It lets go when it is dropped.
pub struct Awake {
    /// What it was told last.
    on: bool,
    /// What it was told to say why, to the desktop. Android's flag, iOS's timer and Windows' call
    /// say nothing.
    #[cfg_attr(any(target_os = "android", target_os = "ios", windows), allow(dead_code))]
    reason: String,
    #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
    bus: Option<std::sync::mpsc::Sender<bool>>,
    #[cfg(target_os = "macos")]
    assertion: Option<u32>,
    /// What the window does on Android: set by the activity.
    #[cfg(target_os = "android")]
    #[allow(clippy::type_complexity)]
    window: Option<Box<dyn Fn(bool)>>,
}

impl std::fmt::Debug for Awake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Awake").field("on", &self.on).finish_non_exhaustive()
    }
}

impl Awake {
    /// Asleep until it is told otherwise. `app` names the app to the desktop, and `reason` says
    /// why, such as "Playing a game".
    pub fn new(app: &str, reason: &str) -> Self {
        Self {
            on: false,
            reason: format!("{app}\n{reason}"),
            #[cfg(all(
                unix,
                not(any(target_os = "android", target_os = "macos", target_os = "ios"))
            ))]
            bus: None,
            #[cfg(target_os = "macos")]
            assertion: None,
            #[cfg(target_os = "android")]
            window: None,
        }
    }

    /// On Android, what turns the window's flag on and off.
    #[cfg(target_os = "android")]
    pub(crate) fn set_window(&mut self, window: Box<dyn Fn(bool)>) {
        self.window = Some(window);
    }

    /// Whether it keeps the screen awake now.
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// **Keeps the screen awake, or lets it sleep again.**
    pub fn set(&mut self, on: bool) {
        let on = on && allowed();
        if on == self.on {
            return;
        }
        self.on = on;
        log::debug!(target: "app", "the screen is kept awake: {on}");
        self.tell(on);
    }

    #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
    fn tell(&mut self, on: bool) {
        if self.bus.is_none() {
            if !on {
                return;
            }
            let (app, reason) = self.reason.split_once('\n').unwrap_or((&self.reason, ""));
            self.bus = dbus::start(app.to_owned(), reason.to_owned());
        }
        if let Some(bus) = &self.bus
            && bus.send(on).is_err()
        {
            self.bus = None;
        }
    }

    #[cfg(target_os = "android")]
    fn tell(&mut self, on: bool) {
        if let Some(window) = &self.window {
            window(on);
        }
    }

    #[cfg(target_os = "ios")]
    fn tell(&mut self, on: bool) {
        if let Some(main) = objc2::MainThreadMarker::new() {
            objc2_ui_kit::UIApplication::sharedApplication(main).setIdleTimerDisabled(on);
        }
    }

    #[cfg(windows)]
    fn tell(&mut self, on: bool) {
        windows::set(on);
    }

    #[cfg(target_os = "macos")]
    fn tell(&mut self, on: bool) {
        match (on, self.assertion.take()) {
            (true, None) => {
                let (_, reason) = self.reason.split_once('\n').unwrap_or(("", &self.reason));
                self.assertion = macos::assert(reason);
            }
            (false, Some(id)) => macos::release(id),
            (_, kept) => self.assertion = kept,
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn tell(&mut self, _on: bool) {}
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// The desktop's screen saver on the session's D-Bus, from a thread of its own, as the bus can
/// be slow to answer and a game's frames must not wait for it.
#[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
pub(crate) mod dbus {
    use std::io;
    use std::sync::mpsc::{Sender, channel};

    use crate::dbus::Bus;

    const SCREEN_SAVER: &str = "org.freedesktop.ScreenSaver";
    const SCREEN_SAVER_PATH: &str = "/org/freedesktop/ScreenSaver";

    /// Starts the thread, which keeps the screen awake while the last thing that it was sent is
    /// `true`, and lets go when the sender is dropped.
    pub(crate) fn start(app: String, reason: String) -> Option<Sender<bool>> {
        let (send, told) = channel::<bool>();
        let spawned = std::thread::Builder::new().name("awake".into()).spawn(move || {
            let mut held: Option<(Bus, u32)> = None;
            while let Ok(mut on) = told.recv() {
                // Only the last of what came meanwhile counts.
                while let Ok(newer) = told.try_recv() {
                    on = newer;
                }
                match (on, held.take()) {
                    (true, None) => match inhibit(&app, &reason) {
                        Ok(inhibited) => held = Some(inhibited),
                        Err(e) => log::info!(target: "app", "the screen saver: {e}"),
                    },
                    (false, Some((mut bus, cookie))) => {
                        if let Err(e) =
                            bus.call_u32(SCREEN_SAVER, SCREEN_SAVER_PATH, "UnInhibit", cookie)
                        {
                            log::debug!(target: "app", "the screen saver: {e}");
                        }
                    }
                    (_, kept) => held = kept,
                }
            }
            // Closing the connection lets go of what it holds, whatever happened before.
            if let Some((mut bus, cookie)) = held {
                let _ = bus.call_u32(SCREEN_SAVER, SCREEN_SAVER_PATH, "UnInhibit", cookie);
            }
        });
        spawned.map_err(|e| log::warn!(target: "app", "cannot keep the screen awake: {e}")).ok()?;
        Some(send)
    }

    /// Asks the desktop to keep the screen awake, and says the connection and the cookie that let
    /// go of it.
    fn inhibit(app: &str, reason: &str) -> io::Result<(Bus, u32)> {
        let mut bus = Bus::session()?;
        let cookie = bus.call_ss(SCREEN_SAVER, SCREEN_SAVER_PATH, "Inhibit", app, reason)?;
        Ok((bus, cookie))
    }
}

/// `SetThreadExecutionState`, on the thread that runs the game.
#[cfg(windows)]
#[allow(unsafe_code, reason = "a call to Windows' kernel32")]
mod windows {
    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }

    pub(super) fn set(on: bool) {
        let flags = if on {
            ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        // SAFETY: it takes flags by value and touches no memory of ours.
        if unsafe { SetThreadExecutionState(flags) } == 0 {
            log::info!(target: "app", "Windows did not keep the screen awake");
        }
    }
}

/// An IOKit assertion that keeps the display on.
#[cfg(target_os = "macos")]
#[allow(unsafe_code, reason = "calls to macOS' IOKit and CoreFoundation")]
mod macos {
    use std::ffi::{CString, c_char, c_void};

    type CFStringRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;
    const LEVEL_ON: u32 = 255;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFRelease(object: *const c_void);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            kind: CFStringRef,
            level: u32,
            name: CFStringRef,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    fn string(text: &str) -> Option<CFStringRef> {
        let text = CString::new(text.replace('\0', " ")).ok()?;
        // SAFETY: the text is a C string that lives until the call returns, which copies it.
        let made = unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) };
        (!made.is_null()).then_some(made)
    }

    pub(super) fn assert(reason: &str) -> Option<u32> {
        let kind = string("PreventUserIdleDisplaySleep")?;
        let Some(name) = string(reason) else {
            // SAFETY: made above, and released once.
            unsafe { CFRelease(kind) };
            return None;
        };
        let mut id = 0u32;
        // SAFETY: both strings are valid, and `id` is written once.
        let result = unsafe { IOPMAssertionCreateWithName(kind, LEVEL_ON, name, &mut id) };
        // SAFETY: made above, and released once; the call keeps what it needs.
        unsafe {
            CFRelease(kind);
            CFRelease(name);
        }
        if result != 0 {
            log::info!(target: "app", "macOS did not keep the screen awake: {result}");
            return None;
        }
        Some(id)
    }

    pub(super) fn release(id: u32) {
        // SAFETY: the id is one that `assert` was given, released once.
        unsafe { IOPMAssertionRelease(id) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_until_it_is_told_and_telling_it_again_does_nothing() {
        let mut awake = Awake::new("forge-app", "a test");
        assert!(!awake.is_on());
        // No bus is asked while it is off.
        awake.set(false);
        #[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
        assert!(awake.bus.is_none());
    }
}
