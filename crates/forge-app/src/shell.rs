//! **A front end's own screen**, such as its library of games, in the window that games are
//! played in. A front end gives a [`View`]: it draws itself into pixels of the window's own size,
//! and is told what the player does. The window, the gamepads, the keys, the mouse and touch are
//! forge-app's, the same as in a game.
//!
//! - **Nothing runs while nothing changes.** A view is drawn only when it says that it changed,
//!   or the window did. Without a gamepad, the app sleeps until an event comes; with one, it
//!   looks at the gamepads 60 times a second, as gilrs and Android's sticks are only read.
//! - **Buttons are by position** ([`Button`]): the same on every gamepad, and the keyboard has the
//!   standard layout (arrows or W A S D, Enter or Z for `south`, Backspace, Escape or X for
//!   `east`, C and V for `west` and `north`, 1 and 2 for `l1` and `r1`, Q, E, Page Up and Page
//!   Down for `l2` and `r2`, Tab for `select` and Space for `start`). Directions and the shoulder
//!   buttons repeat while they are held.
//! - **Text** is typed into a view that takes it ([`View::typing`]), as a search does; Ctrl+F or
//!   `/` asks a view to find something ([`View::find`]). A view is made for a gamepad first: the
//!   keyboard is a quicker way, where there is one.
//! - **A game is played in the same window** ([`View::game`]): its core's app has the window, as
//!   its own program would, until its menu's Quit, and then the view has it again
//!   ([`View::ended`]).
//! - **A view can have its own menu over its games** ([`View::game_menu`], a [`GameMenu`]). The
//!   menu's keys and buttons (F1, Escape, `guide`, Android's Back) then open it in place of the
//!   core's, and the game is held while it is open. It draws itself over the whole window, from
//!   the game's data, and does what it does with the same calls as every program
//!   ([`crate::control::Control`]).
//! - On the desktop, [`run`] has the window until the view leaves or the window is closed. On
//!   Android, `Activity::show` has it until the view leaves.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use forge_menu::stick_nav;
#[cfg(not(target_family = "wasm"))]
use gilrs::{Axis, Button as PadButton};

use crate::clock::Instant;
use crate::control::Control;
#[cfg(not(target_family = "wasm"))]
use crate::standalone::App;
use crate::standalone::{Core, PLAYERS, PortTuning, Waker};

/// Process-wide toggle that translates desktop left-mouse presses and drags into single-finger
/// touch events (for testing mobile/touch layouts and on-screen touch controls without a phone).
static MOUSE_AS_TOUCH: AtomicBool = AtomicBool::new(false);
/// Optional initial logical window size `(width << 32) | height` (0 means default 960x720).
static INITIAL_WINDOW_SIZE: AtomicU64 = AtomicU64::new(0);

/// Enables or disables desktop mouse-to-touch emulation across the shell, pause menu, and
/// in-game touch controller overlay.
pub fn set_mouse_as_touch(on: bool) {
    MOUSE_AS_TOUCH.store(on, Ordering::Relaxed);
}

/// Returns `true` when desktop left-mouse input is translated into single-finger touch events.
#[must_use]
pub fn mouse_as_touch() -> bool {
    MOUSE_AS_TOUCH.load(Ordering::Relaxed)
}

/// Sets an optional initial logical window size `(width, height)` for desktop windows opened by
/// [`run`] (pass `None` to use the default 960x720 window).
pub fn set_initial_window_size(size: Option<(u32, u32)>) {
    let packed = size.map_or(0, |(w, h)| (u64::from(w.max(1)) << 32) | u64::from(h.max(1)));
    INITIAL_WINDOW_SIZE.store(packed, Ordering::Relaxed);
}

/// Returns the configured initial logical window size, if set via [`set_initial_window_size`].
#[cfg_attr(any(target_os = "android", target_os = "ios", target_family = "wasm"), allow(dead_code))]
#[must_use]
pub(crate) fn initial_window_size() -> Option<(u32, u32)> {
    let packed = INITIAL_WINDOW_SIZE.load(Ordering::Relaxed);
    (packed != 0).then_some(((packed >> 32) as u32, packed as u32))
}

/// How long a button is held before it repeats, and how often it does then.
const DELAY: Duration = Duration::from_millis(400);
const INTERVAL: Duration = Duration::from_millis(90);

/// How often the gamepads are looked at while at least one is connected.
#[cfg(not(target_family = "wasm"))]
pub(crate) const PAD_TURN: Duration = Duration::from_millis(16);

/// How often desktop/iOS checks for newly plugged-in gamepads while zero are connected (2 Hz
/// instead of 62.5 Hz so idle CPU stays near 0%).
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
pub(crate) const PAD_HOTPLUG: Duration = Duration::from_millis(500);

/// How far a finger moves before a touch is a drag and not a tap, in pixels.
const SLOP: f64 = 24.0;

/// Reads plain text from the OS clipboard, when available (Wayland, X11, macOS, Windows).
#[cfg(not(any(target_os = "android", target_os = "ios", target_family = "wasm")))]
pub fn read_clipboard() -> Option<String> {
    let run = |cmd: &str, args: &[&str]| -> Option<String> {
        let out = std::process::Command::new(cmd).args(args).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8(out.stdout).ok()?;
        let clean: String = text.chars().filter(|c| !c.is_control() || *c == ' ').collect();
        (!clean.is_empty()).then_some(clean)
    };
    #[cfg(target_os = "macos")]
    {
        run("pbpaste", &[])
    }
    #[cfg(target_os = "windows")]
    {
        run("powershell", &["-NoProfile", "-Command", "Get-Clipboard"])
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some()
            && let Some(text) = run("wl-paste", &["--no-newline"])
        {
            return Some(text);
        }
        run("xclip", &["-o", "-selection", "clipboard"])
            .or_else(|| run("xsel", &["-ob"]))
            .or_else(|| run("wl-paste", &["--no-newline"]))
    }
}

/// Puts plain text on the OS clipboard, and says whether that worked (Wayland, X11, macOS,
/// Windows), through the system's own tool as [`read_clipboard`] reads it: `wl-copy`, `xclip` or
/// `xsel`, `pbcopy`, PowerShell.
#[cfg(not(any(target_os = "android", target_os = "ios", target_family = "wasm")))]
pub fn write_clipboard(text: &str) -> bool {
    use std::io::Write;
    let run = |cmd: &str, args: &[&str]| -> bool {
        let Ok(mut child) = std::process::Command::new(cmd)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return false;
        };
        let written =
            child.stdin.take().is_some_and(|mut input| input.write_all(text.as_bytes()).is_ok());
        written && child.wait().is_ok_and(|status| status.success())
    };
    #[cfg(target_os = "macos")]
    {
        run("pbcopy", &[])
    }
    #[cfg(target_os = "windows")]
    {
        run("clip", &[])
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        (std::env::var_os("WAYLAND_DISPLAY").is_some() && run("wl-copy", &[]))
            || run("xclip", &["-selection", "clipboard"])
            || run("xsel", &["-ib"])
    }
}

/// The clipboard cannot be written here: the host does it.
#[cfg(any(target_os = "android", target_os = "ios", target_family = "wasm"))]
pub fn write_clipboard(_text: &str) -> bool {
    false
}

/// Reads plain text from Android's clipboard via `ForgeActivity.readClipboard()`.
#[cfg(target_os = "android")]
pub fn read_clipboard() -> Option<String> {
    crate::standalone::documents::read_clipboard()
}

/// Reads plain text from iOS's `UIPasteboard.generalPasteboard`.
#[cfg(target_os = "ios")]
#[allow(unsafe_code, reason = "reading UIKit generalPasteboard string")]
pub fn read_clipboard() -> Option<String> {
    // SAFETY: `generalPasteboard().string()` is read on the main thread.
    let text = unsafe { objc2_ui_kit::UIPasteboard::generalPasteboard().string() }?;
    let clean: String = text.to_string().chars().filter(|c| !c.is_control() || *c == ' ').collect();
    (!clean.is_empty()).then_some(clean)
}

/// Reads plain text from the clipboard (always `None` on WebAssembly; the host handles paste).
#[cfg(target_family = "wasm")]
pub fn read_clipboard() -> Option<String> {
    None
}

/// A button of the standard pad, by position, or the key in its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    /// Up: the D-pad, the left stick, or the arrow.
    Up,
    /// Down.
    Down,
    /// Left.
    Left,
    /// Right.
    Right,
    /// The lowest face button (A on most gamepads): it does what is chosen.
    South,
    /// The right face button: back.
    East,
    /// The left face button.
    West,
    /// The top face button.
    North,
    /// The left shoulder button.
    L1,
    /// The right shoulder button.
    R1,
    /// The left trigger.
    L2,
    /// The right trigger.
    R2,
    /// Start.
    Start,
    /// Select.
    Select,
}

impl Button {
    /// Every button, in the order of their bits.
    const ALL: [Self; 14] = [
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
        Self::South,
        Self::East,
        Self::West,
        Self::North,
        Self::L1,
        Self::R1,
        Self::L2,
        Self::R2,
        Self::Start,
        Self::Select,
    ];

    /// Its bit, where several are held.
    #[must_use]
    pub fn bit(self) -> u16 {
        1 << Self::ALL.iter().position(|&b| b == self).unwrap_or(0)
    }

    /// Whether it repeats while it is held.
    fn repeats(self) -> bool {
        matches!(
            self,
            Self::Up
                | Self::Down
                | Self::Left
                | Self::Right
                | Self::L1
                | Self::R1
                | Self::L2
                | Self::R2
        )
    }
}

/// Display density, safe-area insets, primary touch mode, and OS dark/light preference of the host window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayMetrics {
    /// Physical pixels per logical density-independent pixel (dp) / scale factor.
    pub scale: f32,
    /// Safe-area insets `[left, top, right, bottom]` in physical pixels (status bar, notches,
    /// display cutouts, and bottom gesture bar).
    pub insets: [f32; 4],
    /// Whether touch is the primary interaction mode (Android, or touch-device preview).
    pub touch: bool,
    /// OS dark/light preference (`Some(true)` = dark, `Some(false)` = light, `None` = unknown).
    pub dark_mode: Option<bool>,
}

impl Default for DisplayMetrics {
    fn default() -> Self {
        Self { scale: 1.0, insets: [0.0; 4], touch: false, dark_mode: None }
    }
}

/// How a point of the window was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    /// A finger was lifted there, without a drag.
    Touch,
    /// The mouse's left button was pressed there.
    Click,
    /// The second press of a double click.
    DoubleClick,
    /// The mouse's right button was pressed there.
    RightClick,
}

/// Phase of a direct pointer drag (e.g. repositioning a touch controller element).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragPhase {
    /// Pointer pressed down.
    Start,
    /// Pointer moved while held.
    Move,
    /// Pointer released.
    End,
}

/// Extra bit flags in [`PadSnapshot::buttons`] beyond the 14 [`Button`] variants.
pub const PAD_L3: u32 = 1 << 14;
/// Right stick click bit in [`PadSnapshot::buttons`].
pub const PAD_R3: u32 = 1 << 15;
/// Guide / Home button bit in [`PadSnapshot::buttons`].
pub const PAD_GUIDE: u32 = 1 << 16;

/// Which input device class last interacted with the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputSource {
    /// Mouse, touch, or keyboard.
    MouseKeyboard,
    /// Physical gamepad.
    Gamepad,
}

/// Live snapshot of one connected physical gamepad, for a front end's controller setup screen.
#[derive(Clone, Debug, PartialEq)]
pub struct PadSnapshot {
    /// The device's human-readable name.
    pub name: String,
    /// Held buttons: bits 0..14 in the order of [`Button`], plus [`PAD_L3`], [`PAD_R3`], [`PAD_GUIDE`].
    pub buttons: u32,
    /// Live stick axes: left X, left Y, right X, right Y (-1.0 to 1.0, up/right positive).
    pub sticks: [f32; 4],
    /// Live analog trigger pressures: left trigger (`l2`), right trigger (`r2`), from `0.0` to `1.0`.
    pub triggers: [f32; 2],
}

/// A game that a view chose: it is played in the same window, in its core, and the view comes
/// back when it ends ([`View::ended`]).
#[derive(Clone)]
pub struct Game {
    /// The core.
    pub core: Core,
    /// The arguments of the run, as the command line has them: the game first.
    pub args: Vec<std::ffi::OsString>,
    /// Optional 4-port gamepad assignment, deadzone, and rumble configuration.
    pub ports: Option<[PortTuning; PLAYERS]>,
    /// Optional initial setting values `(index, value)` applied before the console turns on.
    pub settings: Vec<(usize, i32)>,
    /// Optional initial `controls.txt`-formatted button mapping text for this run.
    pub controls: Option<String>,
    /// Optional initial mobile touch layout for this run.
    pub touch_layout: Option<crate::touch_controls::TouchLayout>,
    /// When `true`, settings and controls persistence is owned by the front end rather than
    /// `settings.txt` / `controls.txt` inside the core's data folder.
    pub managed_settings: bool,
}

impl Game {
    /// Creates a launch request with default gamepad port settings.
    #[must_use]
    pub fn new(core: Core, args: Vec<std::ffi::OsString>) -> Self {
        Self {
            core,
            args,
            ports: None,
            settings: Vec::new(),
            controls: None,
            touch_layout: None,
            managed_settings: false,
        }
    }

    /// Attaches per-port controller configuration to this launch request.
    #[must_use]
    pub fn with_ports(mut self, ports: [PortTuning; PLAYERS]) -> Self {
        self.ports = Some(ports);
        self
    }

    /// Attaches initial setting values `(index, value)` applied before the console turns on.
    #[must_use]
    pub fn with_settings(mut self, settings: Vec<(usize, i32)>) -> Self {
        self.settings = settings;
        self
    }

    /// Attaches `controls.txt`-formatted button mappings for this session.
    #[must_use]
    pub fn with_controls_text(mut self, controls: Option<String>) -> Self {
        self.controls = controls;
        self
    }

    /// Attaches a mobile touch controller layout for this session.
    #[must_use]
    pub fn with_touch_layout(mut self, layout: Option<crate::touch_controls::TouchLayout>) -> Self {
        self.touch_layout = layout;
        self
    }

    /// Tells the core session whether settings and controls persistence is managed by the front
    /// end (`true` prevents `Session::set` from overwriting `settings.txt` or `controls.txt`).
    #[must_use]
    pub fn with_managed_settings(mut self, managed: bool) -> Self {
        self.managed_settings = managed;
        self
    }
}

/// How a game that a view chose ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It was quit.
    Quit,
    /// It did not start, or stopped: why, in words for the player.
    Failed(String),
}

/// A folder that Android's folder picker gave: the app may read it, and the folders in it,
/// through the picker's grant (`standalone::documents`), and still can after it starts again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedFolder {
    /// The tree's address (`content://...`), which the grant is for.
    pub tree: String,
    /// Its name, as the system shows it.
    pub name: String,
}

/// Whether a view goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// It stays.
    Stay,
    /// It is done: [`run`] or `Activity::show` returns.
    Leave,
}

/// Client-side window control commands requested by a [`View`] that draws its own decorations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowCommand {
    /// Minimize the window.
    Minimize,
    /// Toggle maximized / restored window state.
    ToggleMaximize,
    /// Start dragging the window from the client-side title bar.
    DragMove,
    /// Close the application window.
    Close,
}

/// What came of a game's stream so far ([`GameBar::stream`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StreamFigures {
    /// The frames that came for the decoder.
    pub came: u64,
    /// The pictures that it gave.
    pub pictures: u64,
    /// What decodes, such as `VAAPI`.
    pub decoder: &'static str,
    /// The last picture's decode, in milliseconds.
    pub decode_ms: f64,
}

/// **A view's bar over a game that goes on**: drawn over the picture while the game runs, unlike
/// its menu, which holds the game. A point on it, the keys while it is open, the text typed into it
/// and the controllers' buttons while it is open are its; everything else is the game's. Its hotkey
/// (`HotkeyAction::CoopBar`) opens and folds it.
pub trait GameBar {
    /// Whether it shows now.
    fn shows(&self) -> bool;
    /// Whether it has to be drawn again.
    /// Asked in each turn of the loop, also while the game's menu covers the bar.
    fn changed(&mut self) -> bool;
    /// When it changes by itself next.
    fn next(&self) -> Option<Instant> {
        None
    }
    /// Draws itself over the game: four bytes for each pixel of the window, which is `size`, that
    /// start transparent.
    fn draw(&mut self, rgba: &mut [u8], size: (u32, u32));
    /// The pointer, at a point of the window in its pixels: pressed, moved or let go. Whether it
    /// was the bar's: a press or a release there is not the game's.
    fn pointer(&mut self, at: (f64, f64), what: Pointer) -> bool;
    /// The wheel turned at a point of the window, by lines (down is positive): whether the bar
    /// took it.
    fn wheel(&mut self, at: (f64, f64), lines: f32) -> bool {
        let _ = (at, lines);
        false
    }
    /// How many of the window's pixels at its bottom the bar takes from the game, which is fitted
    /// above them.
    fn inset(&self) -> u32 {
        0
    }
    /// The window's pixels for one of its points (its scale factor), before it is drawn.
    fn set_scale(&mut self, scale: f32) {
        let _ = scale;
    }
    /// Whether it is open, and takes the keys and the controllers' buttons.
    fn is_open(&self) -> bool;
    /// Whether it takes typed text now.
    fn typing(&self) -> bool;
    /// Text that was typed (Enter as `\r`, Backspace as `\u{8}`, Escape as `\u{1b}`).
    fn text(&mut self, text: &str);
    /// A button, from the keyboard or a controller, while it is open.
    fn press(&mut self, button: Button);
    /// Opens or folds it.
    fn toggle(&mut self);
    /// A hotkey that is the host's (`CoopBar`, `StatsOverlay`), whether the bar shows or not.
    /// By default the co-op bar's opens and folds it.
    fn hotkey(&mut self, action: crate::hotkeys::HotkeyAction) {
        if action == crate::hotkeys::HotkeyAction::CoopBar && self.shows() {
            self.toggle();
        }
    }
    /// The app's window went, behind another app or with the screen off, or it is back. Nothing of
    /// the bar is asked for meanwhile. Android and iOS say it.
    fn away(&mut self, away: bool) {
        let _ = away;
    }
    /// **The stream that the game's pictures come from**, for a check that drives the app. `None`
    /// for a game that runs here.
    fn stream(&self) -> Option<StreamFigures> {
        None
    }
    /// Whether the person chose to leave the game from it.
    fn leaves(&mut self) -> bool {
        false
    }
    /// Whether the person asked for the whole screen from it, or the window back.
    fn wants_fullscreen(&mut self) -> bool {
        false
    }
    /// Whether the window has the whole screen, before each time it is asked whether it changed.
    fn set_fullscreen(&mut self, on: bool) {
        let _ = on;
    }
    /// Whether the person asked for the game's own menu from it.
    fn wants_menu(&mut self) -> bool {
        false
    }
    /// **A part of the bar that the GPU draws**, where the window has one: its place in the
    /// window (`x`, `y` from the top left, width and height), as the bar was drawn last. The bar's
    /// own picture leaves it to [`GameBar::draw_layer`] while [`GameBar::set_gpu`] says so.
    fn layer(&self) -> Option<[f32; 4]> {
        None
    }
    /// Whether the GPU draws the bar's [`GameBar::layer`] from now on, before it is drawn.
    fn set_gpu(&mut self, on: bool) {
        let _ = on;
    }
    /// Whether the layer has to be drawn again, while the rest of the bar does not.
    fn layer_changed(&mut self) -> bool {
        false
    }
    /// Records the layer into `frame`, whose size is the layer's. Whether it did.
    fn draw_layer(&mut self, frame: &mut crate::ui_gpu::UiFrame) -> bool {
        let _ = frame;
        false
    }
    /// **Records the bar for the GPU** in place of [`GameBar::draw`], without its layer, into
    /// `frame`, whose size is the bar's window. Whether it did.
    fn draw_gpu(&mut self, frame: &mut crate::ui_gpu::UiFrame) -> bool {
        let _ = frame;
        false
    }
    /// Whether a finger that moves here scrolls as the wheel does ([`GameBar::wheel`]), and only a
    /// tap is a press. Elsewhere it is the pointer.
    fn scrolls_at(&self, at: (f64, f64)) -> bool {
        let _ = at;
        false
    }
    /// Whether the view's own work is to go on while the game plays, as it does while no game
    /// does: a bar that shows the view's library, whose pictures and lists keep coming.
    fn keeps_view_awake(&self) -> bool {
        false
    }
    /// **New pictures in what [`GameBar::draw_gpu`] recorded last**, such as someone's camera: only
    /// their uploads, to the textures that they had there. The bar is not recorded again for them.
    /// Whether there are any.
    fn pictures(&mut self, frame: &mut crate::ui_gpu::UiFrame) -> bool {
        let _ = frame;
        false
    }
    /// What can be chosen on it as it was drawn last, for checks and inspectors: each place
    /// (`x`, `y`, width, height) and what it is.
    fn targets(&self) -> Vec<([f32; 4], String)> {
        Vec::new()
    }
}

/// What the pointer did, for [`GameBar::pointer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    /// Pressed.
    Down,
    /// Moved.
    Move,
    /// Let go.
    Up,
}

/// What a press in a [`GameMenu`] does to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuFlow {
    /// It stays open.
    Stay,
    /// It closes, and the game goes on (or ends, after [`Control::quit`]).
    Resume,
}

/// **A front end's own menu over a game,** in its own look, made from the game's data. The game
/// is held while it is open. All that it does, it does with the calls of [`Control`], so that it
/// can do nothing that another program cannot.
pub trait GameMenu {
    /// It opens over the game, which is held.
    fn open(&mut self, game: &mut dyn Control);

    /// Called over and over while it is open, for what it waits for and then does to the game.
    fn turn(&mut self, game: &mut dyn Control) -> MenuFlow {
        let _ = game;
        MenuFlow::Stay
    }

    /// Whether it has to be drawn again.
    fn changed(&self) -> bool;

    /// Draws itself over the game: four bytes (red, green, blue and alpha) for each pixel of the
    /// window, which is `size`. They start transparent, and the game is seen through them as far
    /// as they are.
    fn draw(&mut self, rgba: &mut [u8], size: (u32, u32), game: &dyn Control);

    /// Optional GPU-accelerated 2D UI display list path composited directly over the paused game
    /// frame without CPU full-window rasterization or RGBA texture upload. Return `true` if the
    /// menu recorded into `frame`, or `false` to fall back to CPU [`GameMenu::draw`].
    fn draw_gpu(&mut self, frame: &mut crate::ui_gpu::UiFrame, game: &dyn Control) -> bool {
        let _ = (frame, game);
        false
    }

    /// A button was pressed, or repeats.
    fn press(&mut self, button: Button, game: &mut dyn Control) -> MenuFlow;

    /// A device's own Back, as on Android: out of a page, and then out of the menu.
    fn back(&mut self, game: &mut dyn Control) -> MenuFlow {
        self.press(Button::East, game)
    }

    /// A point of the window, in its pixels, was chosen.
    fn point(&mut self, at: (f64, f64), how: Point, game: &mut dyn Control) -> MenuFlow {
        let _ = (at, how, game);
        MenuFlow::Stay
    }

    /// The wheel was turned or a finger dragged, by this many pixels: more is further down.
    fn scroll(&mut self, by: f64, game: &mut dyn Control) -> MenuFlow {
        let _ = (by, game);
        MenuFlow::Stay
    }

    /// A finger dragged horizontally starting at `origin`, by `by` pixels: more is further right.
    fn scroll_x(&mut self, origin: (f64, f64), by: f64, game: &mut dyn Control) -> MenuFlow {
        let _ = (origin, by, game);
        MenuFlow::Stay
    }

    /// Called when a touch scroll gesture finishes (finger lifted), so elastic overscroll can
    /// spring back smoothly.
    fn scroll_end(&mut self) {}

    /// A pointer moved across the view (`None` when it left the window). Returns `true` when
    /// hovering over an interactive target so the host can show a pointer cursor.
    fn hover(&mut self, at: Option<(f64, f64)>) -> bool {
        let _ = at;
        false
    }

    /// Direct pointer drag hook (returns `true` on [`DragPhase::Start`] to capture the pointer
    /// for 1:1 dragging inside the in-game menu, e.g. repositioning touch controls).
    fn drag(&mut self, phase: DragPhase, at: (f64, f64), game: &mut dyn Control) -> bool {
        let _ = (phase, at, game);
        false
    }

    /// When this menu wants to be woken next for an active animation (e.g. overscroll bounce).
    fn next(&self) -> Option<Instant> {
        None
    }

    /// Advances time-based menu animations (e.g. overscroll spring-back); returns `true` if a
    /// redraw is needed.
    fn tick(&mut self) -> bool {
        false
    }

    /// Whether the menu currently wants live physical gamepad snapshots (for in-game controller setup).
    fn wants_pads(&self) -> bool {
        false
    }

    /// Live physical gamepad snapshots delivered when [`GameMenu::wants_pads`] is true.
    fn pads(&mut self, pads: &[PadSnapshot]) {
        let _ = pads;
    }

    /// Whether gamepad UI navigation should be locked out while testing or binding buttons in-game.
    fn lock_gamepad_nav(&self) -> bool {
        false
    }

    /// Whether the in-game menu is currently capturing a raw key or gamepad input to bind a control.
    fn capturing_input(&self) -> bool {
        false
    }

    /// Raw keyboard key name delivered while [`GameMenu::capturing_input`] is true.
    fn captured_key(&mut self, key_name: &str, game: &mut dyn Control) -> MenuFlow {
        let _ = (key_name, game);
        MenuFlow::Stay
    }

    /// Raw standard-pad input name delivered while [`GameMenu::capturing_input`] is true.
    fn captured_pad(&mut self, pad_name: &str, game: &mut dyn Control) -> MenuFlow {
        let _ = (pad_name, game);
        MenuFlow::Stay
    }

    /// Notifies the in-game menu when the player switches between mouse/keyboard and gamepad input.
    fn input_source(&mut self, source: InputSource) {
        let _ = source;
    }

    /// Updates the in-game menu with host display scale, safe-area insets, and touch mode.
    fn display_metrics(&mut self, metrics: DisplayMetrics) {
        let _ = metrics;
    }

    /// Optional semantic UI inspection pass: records regions, painted panels, text runs, and
    /// interactive hit targets into `out` so headless agent harnesses can inspect layout, focus,
    /// and real-estate utilization without parsing screenshots.
    fn inspect(
        &mut self,
        size: (u32, u32),
        game: &dyn Control,
        out: &mut crate::ui_inspect::UiRecorder,
    ) {
        let _ = (size, game, out);
    }
}

/// A screen of a front end's own.
pub trait View {
    /// It is shown, and `waker` wakes the app when work of its own, on another thread, has
    /// something to show: [`View::woken`] is called then.
    fn shown(&mut self, waker: Waker) {
        let _ = waker;
    }

    /// Whether it has to be drawn again. A view that is not asked to draw is never woken for it.
    fn changed(&self) -> bool;

    /// Draws itself: four bytes (red, green, blue and alpha) for each pixel of the window, which
    /// is `size`. Used on CPU software fallback and headless tests.
    fn draw(&mut self, rgba: &mut [u8], size: (u32, u32));

    /// Notifies the view whether hardware GPU acceleration is active for UI rendering (`true` on
    /// real OpenGL/GLES/Metal GPUs; `false` on `llvmpipe`/software/GPU-less fallbacks so the view
    /// can disable heavy animations and complex shaders).
    fn set_gpu_accelerated(&mut self, on: bool) {
        let _ = on;
    }

    /// Optional GPU fast path: records a 2D [`crate::ui_gpu::UiFrame`] display list executed
    /// directly on the hardware GPU. Returns `true` if drawn, or `false` to fall back to
    /// [`View::draw`].
    fn draw_gpu(&mut self, frame: &mut crate::ui_gpu::UiFrame) -> bool {
        let _ = frame;
        false
    }

    /// A button was pressed, or repeats.
    fn press(&mut self, button: Button) -> Flow;

    /// A point of the window, in its pixels, was chosen.
    fn point(&mut self, at: (f64, f64), how: Point) -> Flow {
        let _ = (at, how);
        Flow::Stay
    }

    /// The wheel was turned or a finger dragged, by this many pixels: more is further down.
    fn scroll(&mut self, by: f64) -> Flow {
        let _ = by;
        Flow::Stay
    }

    /// A finger dragged horizontally starting at `origin`, by `by` pixels: more is further right.
    fn scroll_x(&mut self, origin: (f64, f64), by: f64) -> Flow {
        let _ = (origin, by);
        Flow::Stay
    }

    /// Called when a touch scroll gesture finishes (finger lifted), so elastic overscroll can
    /// spring back smoothly.
    fn scroll_end(&mut self) {}

    /// A pointer moved across the view (`None` when it left the window). Returns `true` when
    /// hovering over an interactive target so the host can show a pointer cursor.
    fn hover(&mut self, at: Option<(f64, f64)>) -> bool {
        let _ = at;
        false
    }

    /// Direct pointer drag hook (returns `true` on [`DragPhase::Start`] to capture the pointer
    /// for 1:1 dragging instead of scrolling or tapping).
    fn drag(&mut self, phase: DragPhase, at: (f64, f64)) -> bool {
        let _ = (phase, at);
        false
    }

    /// Work of its own woke the app, or time passed.
    fn woken(&mut self) -> Flow {
        Flow::Stay
    }

    /// When it wants to be woken next without an event, for something that moves.
    fn next(&self) -> Option<Instant> {
        None
    }

    /// The player asked to close it: the window's close button, or Android's Back. It leaves
    /// unless it says otherwise.
    fn close(&mut self) -> Flow {
        Flow::Leave
    }

    /// Whether it takes text now, as a search does. Then the keys that type, letters, digits and
    /// the space among them, give [`View::text`] and are no buttons; arrows, Enter, Backspace,
    /// Escape and Tab are still buttons.
    fn typing(&self) -> bool {
        false
    }

    /// Whether the view is light where the system's bars lie over it, so that their signs are
    /// drawn dark.
    fn light(&self) -> bool {
        false
    }

    /// **The device's own keyboard on the screen**, for a view that takes text now, where a
    /// device has one: the number changes when it is asked for again, as by a tap on the field
    /// after the person closed it. `None` leaves it closed. What it covers is told as the
    /// window's bottom edge ([`View::display_metrics`]).
    fn keyboard(&self) -> Option<u32> {
        self.typing().then_some(0)
    }

    /// Text that was typed on a keyboard, while it takes text.
    fn text(&mut self, text: &str) -> Flow {
        let _ = text;
        Flow::Stay
    }

    /// The keyboard's key to find something (Ctrl+F or `/`), while it takes no text.
    fn find(&mut self) -> Flow {
        Flow::Stay
    }

    /// A game to play now, in the same window, if the view chose one. It is asked after
    /// everything that the view is told.
    fn game(&mut self) -> Option<Game> {
        None
    }

    /// The game that it chose ended, and the view is shown again.
    fn ended(&mut self, ended: Ended) {
        let _ = ended;
    }

    /// Updates the view with host display scale, safe-area insets, and primary touch mode.
    fn display_metrics(&mut self, metrics: DisplayMetrics) {
        let _ = metrics;
    }

    /// Updates the view with an explicit host locale hint (BCP-47 tag such as `"es-MX"`,
    /// `"zh-TW"`, or `"de"`), or `None` to fall back to the host OS locale.
    fn set_locale_hint(&mut self, tag: Option<&str>) {
        let _ = tag;
    }

    /// **Whether the window should be in fullscreen now,** or back in a window: a setting of the
    /// view's. It is asked after everything that the view is told; `None` leaves it as it is.
    /// Only the desktop has a window that can be either.
    fn fullscreen(&mut self) -> Option<bool> {
        None
    }

    /// The player put the window in fullscreen, or back (F11, Alt with Enter, or in a game), so
    /// that the view can keep it.
    fn fullscreen_changed(&mut self, on: bool) {
        let _ = on;
    }

    /// Whether this view draws its own client-side window decorations (minimize, maximize, close,
    /// titlebar drag) instead of relying on the compositor/window manager's titlebar.
    fn custom_decorations(&self) -> bool {
        false
    }

    /// A pending client-side window command requested by the view (polled after input events).
    fn window_command(&mut self) -> Option<WindowCommand> {
        None
    }

    /// Notifies the view when the window's maximized state changes.
    fn maximized_changed(&mut self, maximized: bool) {
        let _ = maximized;
    }

    /// **Whether it wants the system's folder picker now,** on Android. It is asked after
    /// everything that the view is told, and [`View::picked_folder`] has the answer. Elsewhere
    /// the answer is `None` at once: a view there has a browser of its own.
    fn pick_folder(&mut self) -> bool {
        false
    }

    /// **Whether it wants a QR code now,** on Android with the feature `scan`: what the camera's screen
    /// says to the player. [`View::scanned_code`] has the answer. Elsewhere it is not asked.
    fn scan_code(&mut self) -> Option<String> {
        None
    }

    /// The text of the code, or what the player pasted instead; `None` when they left.
    fn scanned_code(&mut self, text: Option<String>) {
        let _ = text;
    }

    /// What the folder picker gave, or `None` when nothing was picked.
    fn picked_folder(&mut self, folder: Option<PickedFolder>) {
        let _ = folder;
    }

    /// **Its own menu over its games,** if it has one. Then the core's menu is never shown.
    fn game_menu(&mut self) -> Option<&mut dyn GameMenu> {
        None
    }

    /// **A bar over a game that goes on**, if it has one now, such as the bar of a game that
    /// several play ([`GameBar`]).
    fn game_bar(&mut self) -> Option<&mut dyn GameBar> {
        None
    }

    /// Whether the view wants live gamepad snapshots (for a controller setup screen).
    fn wants_pads(&self) -> bool {
        false
    }

    /// Connected physical gamepads and their live button/stick state, delivered when
    /// [`View::wants_pads`] is true.
    fn pads(&mut self, pads: &[PadSnapshot]) {
        let _ = pads;
    }

    /// Whether gamepad UI navigation (`View::press`) should be locked out so the player can
    /// freely press any gamepad button to test live hardware input without leaving the page.
    /// Live [`View::pads`] snapshots and [`View::captured_pad`] still fire normally.
    fn lock_gamepad_nav(&self) -> bool {
        false
    }

    /// Whether the view is currently capturing raw keyboard/gamepad inputs for rebinding.
    fn capturing_input(&self) -> bool {
        false
    }

    /// A raw keyboard key name (e.g. `"KeyZ"`, `"Space"`, `"Escape"`) delivered while
    /// [`View::capturing_input`] is true.
    fn captured_key(&mut self, key_name: &str) -> Flow {
        let _ = key_name;
        Flow::Stay
    }

    /// A raw standard-pad input name (e.g. `"south"`, `"l1"`, `"left_up"`) delivered while
    /// [`View::capturing_input`] is true.
    fn captured_pad(&mut self, pad_name: &str) -> Flow {
        let _ = pad_name;
        Flow::Stay
    }

    /// Notifies the view when the player switches between mouse/keyboard and gamepad input.
    fn input_source(&mut self, source: InputSource) {
        let _ = source;
    }

    /// Optional semantic UI inspection pass: records regions, painted panels, text runs, and
    /// interactive hit targets into `out` so headless agent harnesses can inspect layout, focus,
    /// and real-estate utilization without parsing screenshots.
    fn inspect(&mut self, size: (u32, u32), out: &mut crate::ui_inspect::UiRecorder) {
        let _ = (size, out);
    }
}

/// **Which buttons are held, and when they repeat**: the same in the app's window and in a page.
#[derive(Default)]
pub struct Held {
    held: u16,
    since: Option<Instant>,
    repeated: Option<Instant>,
    /// Since when nothing counts until everything is let go. See [`Held::rest`].
    resting: Option<Instant>,
}

/// How long a gamepad rests at least after a game, as what it holds may only be read a moment later.
const REST: Duration = Duration::from_millis(250);

impl Held {
    /// What is held now is no press, and nothing is one until all of it was let go: the buttons
    /// that ended a game are for the game.
    pub fn rest(&mut self, now: Instant) {
        *self = Self { resting: Some(now), ..Self::default() };
    }

    /// What was pressed or repeats, from what is held now ([`Button::bit`] of each).
    pub fn update(&mut self, now_held: u16, now: Instant) -> Vec<Button> {
        if let Some(since) = self.resting {
            self.held = now_held;
            if now_held == 0 && now.duration_since(since) >= REST {
                self.resting = None;
            }
            return Vec::new();
        }
        let new = now_held & !self.held;
        self.held = now_held;
        let mut pressed: Vec<Button> =
            Button::ALL.iter().copied().filter(|b| new & b.bit() != 0).collect();
        if new != 0 {
            self.since = Some(now);
            self.repeated = None;
        }
        let repeating =
            Button::ALL.iter().copied().filter(|b| b.repeats() && now_held & b.bit() != 0);
        if let Some(since) = self.since
            && now.duration_since(since) >= DELAY
            && self.repeated.is_none_or(|at| now.duration_since(at) >= INTERVAL)
        {
            let all: Vec<Button> = repeating.collect();
            if !all.is_empty() {
                self.repeated = Some(now);
                pressed.extend(all.into_iter().filter(|b| new & b.bit() == 0));
            }
        }
        if now_held == 0 {
            self.since = None;
        }
        pressed
    }
}

/// **A view's own menu over a game,** while the game's app has it open: when it opens, what is
/// pressed in it, and its picture. The same on the desktop and on Android.
#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
pub(crate) struct MenuHost {
    /// Whether it is open.
    pub(crate) open: bool,
    /// The size that it was last drawn at.
    pub(crate) drawn: (u32, u32),
    pixels: Vec<u8>,
    ui_frame: crate::ui_gpu::UiFrame,
    held: Held,
}

#[cfg(not(target_family = "wasm"))]
impl MenuHost {
    /// Follows the game's app, which opens and closes the menu with its keys, and says whether
    /// it is open. `held` is what the gamepads hold now ([`pad_held`]), which is no press when
    /// it opens.
    pub(crate) fn follow(&mut self, app: &mut App, menu: &mut dyn GameMenu, held: u16) -> bool {
        if !app.host_menu_open() {
            self.open = false;
            self.drawn = (0, 0);
            return false;
        }
        if !self.open {
            self.open = true;
            self.drawn = (0, 0);
            menu.open(app);
            let _ = self.held.update(held, Instant::now());
        }
        let flow = menu.turn(app);
        !self.flow(app, flow)
    }

    /// Tells the menu what the gamepads press now.
    pub(crate) fn pads(&mut self, app: &mut App, menu: &mut dyn GameMenu, held: u16) {
        for button in self.held.update(held, Instant::now()) {
            let flow = menu.press(button, app);
            if self.flow(app, flow) {
                return;
            }
        }
    }

    /// Does what the menu said, and says whether it closed.
    pub(crate) fn flow(&mut self, app: &mut App, flow: MenuFlow) -> bool {
        if flow == MenuFlow::Resume {
            app.close_host_menu();
            self.open = false;
            self.drawn = (0, 0);
        }
        !self.open
    }

    /// Draws the menu over the game, when it changed or the window did.
    pub(crate) fn draw(&mut self, app: &mut App, menu: &mut dyn GameMenu) {
        let size = app.window_pixels();
        if !self.open || size.0 == 0 || size.1 == 0 || (size == self.drawn && !menu.changed()) {
            return;
        }
        self.drawn = size;
        if app.is_gpu_accelerated() {
            self.ui_frame.begin(size, app.gpu_epoch());
            if menu.draw_gpu(&mut self.ui_frame, app) && app.show_host_menu_gpu(&self.ui_frame) {
                return;
            }
        }
        let len = size.0 as usize * size.1 as usize * 4;
        self.pixels.resize(len, 0);
        self.pixels.fill(0);
        menu.draw(&mut self.pixels, size, app);
        app.show_host_menu(&self.pixels, size);
    }
}

/// What a gamepad holds, as [`Button`]s' bits, by position.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn pad_held(pad: &(impl crate::basics::PadRead + ?Sized), before: u16) -> u16 {
    let stick = stick_nav(pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY), {
        // The stick's own last state, in the menu's bits (up, down, left, right).
        (before & 0xf) as u8
    });
    let mut held = u16::from(stick);
    for (button, pad_button) in [
        (Button::Up, PadButton::DPadUp),
        (Button::Down, PadButton::DPadDown),
        (Button::Left, PadButton::DPadLeft),
        (Button::Right, PadButton::DPadRight),
        (Button::South, PadButton::South),
        (Button::East, PadButton::East),
        (Button::West, PadButton::West),
        (Button::North, PadButton::North),
        (Button::L1, PadButton::LeftTrigger),
        (Button::R1, PadButton::RightTrigger),
        (Button::L2, PadButton::LeftTrigger2),
        (Button::R2, PadButton::RightTrigger2),
        (Button::Start, PadButton::Start),
        (Button::Select, PadButton::Select),
    ] {
        if pad.is_pressed(pad_button) {
            held |= button.bit();
        }
    }
    held
}

/// Only physical digital buttons of one gamepad (never mixing Left Stick into D-Pad), for live
/// controller setup visualizers and analog capture.
#[cfg(not(target_family = "wasm"))]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn pad_digital_buttons(pad: &(impl crate::basics::PadRead + ?Sized)) -> u32 {
    let mut bits = 0u32;
    for (button, pad_button) in [
        (Button::Up, PadButton::DPadUp),
        (Button::Down, PadButton::DPadDown),
        (Button::Left, PadButton::DPadLeft),
        (Button::Right, PadButton::DPadRight),
        (Button::South, PadButton::South),
        (Button::East, PadButton::East),
        (Button::West, PadButton::West),
        (Button::North, PadButton::North),
        (Button::L1, PadButton::LeftTrigger),
        (Button::R1, PadButton::RightTrigger),
        (Button::L2, PadButton::LeftTrigger2),
        (Button::R2, PadButton::RightTrigger2),
        (Button::Start, PadButton::Start),
        (Button::Select, PadButton::Select),
    ] {
        if pad.is_pressed(pad_button) {
            bits |= u32::from(button.bit());
        }
    }
    if pad.is_pressed(PadButton::LeftThumb) {
        bits |= PAD_L3;
    }
    if pad.is_pressed(PadButton::RightThumb) {
        bits |= PAD_R3;
    }
    if pad.is_pressed(PadButton::Mode) {
        bits |= PAD_GUIDE;
    }
    bits
}

/// Analog trigger pressure (`0.0..=1.0`), falling back to `1.0` for digital-only trigger buttons.
#[cfg(not(target_family = "wasm"))]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn trigger_pressure(
    pad: &(impl crate::basics::PadRead + ?Sized),
    button: PadButton,
) -> f32 {
    let p = pad.pressure(button);
    if p == 0.0 && pad.is_pressed(button) { 1.0 } else { p.clamp(0.0, 1.0) }
}

/// Which axis a touch drag locked onto once past slop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragAxis {
    Vertical,
    Horizontal,
}

/// A touch that may become a vertical or horizontal drag.
#[derive(Default)]
pub struct Touch {
    down: Option<(f64, f64)>,
    last: (f64, f64),
    axis: Option<DragAxis>,
    slop: f64,
}

/// What a touch did.
pub enum Touched {
    /// No gesture event yet (still within slop or no touch active).
    Nothing,
    /// Vertical drag scroll delta in pixels.
    Scroll(f64),
    /// Horizontal drag scroll `(origin, delta_x)` in pixels.
    ScrollX((f64, f64), f64),
    /// A scroll drag finished (finger lifted).
    ScrollEnd,
    /// A tap completed without exceeding drag slop.
    Tap((f64, f64)),
}

impl Touch {
    /// Sets the display scale factor used to compute the DPI-aware drag slop threshold.
    pub fn set_scale(&mut self, scale: f32) {
        self.slop = (f64::from(scale.max(1.0)) * 12.0).max(SLOP);
    }

    /// Starts tracking a new touch gesture at `at`.
    pub fn down(&mut self, at: (f64, f64)) {
        let slop = if self.slop > 0.0 { self.slop } else { SLOP };
        *self = Self { down: Some(at), last: at, axis: None, slop };
    }

    /// Updates the active touch position, locking to vertical or horizontal scroll once past slop.
    pub fn moved(&mut self, at: (f64, f64)) -> Touched {
        let Some(down) = self.down else { return Touched::Nothing };
        let slop = if self.slop > 0.0 { self.slop } else { SLOP };
        if self.axis.is_none() {
            let dx = at.0 - down.0;
            let dy = at.1 - down.1;
            if dx.hypot(dy) < slop {
                return Touched::Nothing;
            }
            self.axis = Some(if dx.abs() > dy.abs() * 1.2 {
                DragAxis::Horizontal
            } else {
                DragAxis::Vertical
            });
            self.last = at;
            return match self.axis {
                Some(DragAxis::Horizontal) => Touched::ScrollX(down, down.0 - at.0),
                Some(DragAxis::Vertical) => Touched::Scroll(down.1 - at.1),
                None => Touched::Nothing,
            };
        }
        let prev = self.last;
        self.last = at;
        match self.axis {
            Some(DragAxis::Horizontal) => Touched::ScrollX(down, prev.0 - at.0),
            Some(DragAxis::Vertical) => Touched::Scroll(prev.1 - at.1),
            None => Touched::Nothing,
        }
    }

    /// Finishes the active touch gesture, yielding either [`Touched::Tap`] or [`Touched::ScrollEnd`].
    pub fn up(&mut self, at: (f64, f64)) -> Touched {
        if self.down.is_none() {
            self.axis = None;
            return Touched::Nothing;
        }
        let _ = self.moved(at);
        let was_scrolling = self.axis.is_some();
        self.down = None;
        self.axis = None;
        if was_scrolling { Touched::ScrollEnd } else { Touched::Tap(at) }
    }

    /// Cancels the active touch gesture, returning `true` if a scroll was in progress.
    pub fn cancel(&mut self) -> bool {
        let was_scrolling = self.axis.is_some();
        self.down = None;
        self.axis = None;
        was_scrolling
    }
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
pub(crate) use desktop::StandaloneHost;
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
pub use desktop::run;

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
mod desktop {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use gilrs::{Axis, Gilrs};
    use winit::application::ApplicationHandler;
    use winit::event::{ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
    use winit::window::WindowId;

    use super::{
        Button, Ended, Flow, Held, InputSource, MenuFlow, MenuHost, PAD_TURN, PadButton,
        PadSnapshot, Point, View, WindowCommand, pad_held,
    };
    use crate::basics::{self, Action, Clicks};
    use crate::standalone::pads::{Gamepads, PadEvent};
    use crate::standalone::{App, Controls, MenuBy, Source, Turn, Waker, open_game};
    use crate::video::Video;

    /// **Shows a view in a window of its own** until it leaves or the window is closed. It opens
    /// in fullscreen when `fullscreen` says so; F11, Alt with Enter or a double click on nothing
    /// that the view takes change it.
    ///
    /// # Errors
    /// There is no display, or no window could be opened.
    pub fn run(title: &str, fullscreen: bool, view: &mut dyn View) -> Result<(), String> {
        #[cfg(target_os = "ios")]
        crate::ios_scene::register();
        let events = EventLoop::new().map_err(|e| format!("there is no display: {e}"))?;
        let game_proxy = events.create_proxy();
        let proxy = std::sync::Mutex::new(events.create_proxy());
        let (waker, pending) = Waker::once(move || {
            let proxy = proxy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = proxy.send_event(());
        });
        view.shown(waker);
        let gilrs = (!cfg!(target_os = "ios") && basics::gamepads_allowed())
            .then(|| Gilrs::new().map_err(|e| log::warn!(target: "app", "no gamepads: {e}")).ok())
            .flatten();
        let mut shell = Shell {
            title: title.to_owned(),
            fullscreen,
            view,
            video: None,
            drawn: (0, 0),
            frame_buf: Vec::new(),
            ui_frame: crate::ui_gpu::UiFrame::default(),
            pads: Gamepads::new(gilrs),
            pad_held: 0,
            keys_held: 0,
            held: Held::default(),
            clicks: Clicks::default(),
            pointer: None,
            dragging: false,
            touch: super::Touch::default(),
            touch_id: None,
            mouse_touch_down: false,
            menu_touch: super::Touch::default(),
            menu_touch_id: None,
            menu_dragging: false,
            menu_mouse_touch_down: false,
            menu_mouse_drags: false,
            modifiers: ModifiersState::empty(),
            pending,
            proxy: game_proxy,
            playing: None,
            woken_meanwhile: false,
            failed: None,
            menu: MenuHost::default(),
            chrome: GameChrome::default(),
            bar: BarDrawn::default(),
            last_cursor: None,
        };
        events.run_app(&mut shell).map_err(|e| e.to_string())?;
        shell.failed.map_or(Ok(()), Err)
    }

    struct Shell<'a> {
        title: String,
        fullscreen: bool,
        view: &'a mut dyn View,
        video: Option<Video>,
        /// The size that the view was last drawn at.
        drawn: (u32, u32),
        /// Cached CPU backbuffer so `View::draw` never reads write-combining GPU PBO memory.
        frame_buf: Vec<u8>,
        /// Reused GPU 2D UI display list buffer (zero per-frame heap churn on the GPU fast path).
        ui_frame: crate::ui_gpu::UiFrame,
        pads: Gamepads,
        pad_held: u16,
        keys_held: u16,
        held: Held,
        clicks: Clicks,
        pointer: Option<(f64, f64)>,
        dragging: bool,
        touch: super::Touch,
        touch_id: Option<u64>,
        mouse_touch_down: bool,
        menu_touch: super::Touch,
        menu_touch_id: Option<u64>,
        menu_dragging: bool,
        menu_mouse_touch_down: bool,
        menu_mouse_drags: bool,
        modifiers: ModifiersState,
        pending: Arc<AtomicBool>,
        /// What a game's console wakes the app with.
        proxy: winit::event_loop::EventLoopProxy<()>,
        /// A game that is played in the window, which has it until the game ends.
        playing: Option<App>,
        /// Whether the view's work woke the app while a game was played.
        woken_meanwhile: bool,
        failed: Option<String>,
        /// The view's own menu over the game.
        menu: MenuHost,
        /// Hover top titlebar overlay for borderless CSD windows while a game runs.
        chrome: GameChrome,
        /// The view's bar over the game, as it was drawn last.
        bar: BarDrawn,
        last_cursor: Option<winit::window::CursorIcon>,
    }

    /// Synthetic touch pointer ID used when desktop mouse-to-touch emulation is enabled.
    const MOUSE_TOUCH_ID: u64 = u64::MAX;

    /// Top sliver height that triggers the floating in-game CSD titlebar on mouse hover.
    const CHROME_TRIGGER_H: f64 = 24.0;
    /// Rendered height of the floating in-game CSD titlebar once hovered.
    const CHROME_BAR_H: u32 = 34;

    /// The view's bar as the window has it.
    #[derive(Default)]
    struct BarDrawn {
        /// The bar's display list, and whether the GPU draws the bar from it: `pixels` has the bar
        /// where it does not.
        frame: crate::ui_gpu::UiFrame,
        listed: bool,
        /// The display list of the bar's layer on the GPU, whether the window shows one, and whether
        /// the GPU could not draw one of the two lists: all of the bar is a picture from then on.
        layer_frame: crate::ui_gpu::UiFrame,
        layered: bool,
        gpu_failed: bool,
        /// What the GPU had when the list was made ([`App::gpu_epoch`]).
        epoch: u64,
        shown: bool,
        size: (u32, u32),
        pixels: Vec<u8>,
        pointer: Option<(f64, f64)>,
        /// The finger that is on it.
        finger: Option<u64>,
    }

    impl BarDrawn {
        /// Takes the bar's list and its layer from the window, if the GPU draws them.
        fn take_off_gpu(&mut self, app: &mut App) {
            if std::mem::take(&mut self.listed) {
                app.set_host_bar(None, [0; 4]);
            }
            if std::mem::take(&mut self.layered) {
                app.set_host_layer(None, [0; 4]);
            }
        }
    }

    #[derive(Default)]
    struct GameChrome {
        visible: bool,
        hovered: Option<u8>,
        drawn: (u32, u32, bool, Option<u8>),
        pixels: Vec<u8>,
        /// The view's bar with this over its top, while both show.
        both: Vec<u8>,
    }

    /// The title bar's rows over a copy of the view's bar, into `out`.
    fn over_bar(bar: &[u8], chrome: &[u8], width: u32, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(bar);
        let rows = (CHROME_BAR_H as usize + 2) * width as usize * 4;
        let end = rows.min(out.len()).min(chrome.len());
        for (dst, src) in
            out[..end].as_chunks_mut::<4>().0.iter_mut().zip(chrome[..end].as_chunks::<4>().0)
        {
            let a = u32::from(src[3]);
            if a == 0 {
                continue;
            }
            for c in 0..4 {
                let under = u32::from(dst[c]);
                let top = u32::from(src[c]);
                dst[c] = if c == 3 {
                    (a + under * (255 - a) / 255) as u8
                } else {
                    ((top * a + under * (255 - a)) / 255) as u8
                };
            }
        }
    }

    /// Returns which top-right window button (`0` = Min, `1` = Max, `2` = Close) is under `at`.
    fn chrome_button_at(at: (f64, f64), width: u32) -> Option<u8> {
        let w = f64::from(width);
        let btn_w = 36.0;
        let btn_h = 26.0;
        let gap = 4.0;
        let top = 4.0;
        let right_pad = 6.0;
        if at.1 < top || at.1 > top + btn_h {
            return None;
        }
        let close_x = w - right_pad - btn_w;
        let max_x = close_x - gap - btn_w;
        let min_x = max_x - gap - btn_w;
        if at.0 >= close_x && at.0 <= close_x + btn_w {
            Some(2)
        } else if at.0 >= max_x && at.0 <= max_x + btn_w {
            Some(1)
        } else if at.0 >= min_x && at.0 <= min_x + btn_w {
            Some(0)
        } else {
            None
        }
    }

    /// Renders a sleek translucent top hover bar with a center drag pill and Min/Max/Close icons
    /// into a full-window RGBA buffer (only the top `CHROME_BAR_H` rows are non-transparent).
    fn draw_game_chrome_bar(
        buf: &mut Vec<u8>,
        size: (u32, u32),
        maximized: bool,
        hovered: Option<u8>,
    ) {
        let (w, h) = size;
        let len = w as usize * h as usize * 4;
        if buf.len() != len {
            buf.resize(len, 0);
        } else {
            buf.fill(0);
        }
        let bar_h = CHROME_BAR_H.min(h);
        if w < 120 || bar_h < 16 {
            return;
        }
        let put = |buf: &mut [u8], x: i32, y: i32, rgba: [u8; 4]| {
            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                return;
            }
            let at = (y as usize * w as usize + x as usize) * 4;
            buf[at..at + 4].copy_from_slice(&rgba);
        };
        let fill_rect = |buf: &mut [u8], x0: i32, y0: i32, rw: i32, rh: i32, rgba: [u8; 4]| {
            let x1 = (x0 + rw).min(w as i32);
            let y1 = (y0 + rh).min(h as i32);
            for y in y0.max(0)..y1 {
                for x in x0.max(0)..x1 {
                    let at = (y as usize * w as usize + x as usize) * 4;
                    buf[at..at + 4].copy_from_slice(&rgba);
                }
            }
        };

        // Translucent dark bar + dual-tone bottom edge (visible over both black and white games).
        fill_rect(buf, 0, 0, w as i32, bar_h as i32, [14, 18, 26, 228]);
        fill_rect(buf, 0, bar_h as i32 - 2, w as i32, 1, [255, 255, 255, 48]);
        fill_rect(buf, 0, bar_h as i32 - 1, w as i32, 1, [0, 0, 0, 150]);

        // Centered grab-handle pill (opaque-composited so it never punches a hole on light games).
        let pill_w = 46;
        let pill_x = (w as i32 - pill_w) / 2;
        fill_rect(buf, pill_x, (bar_h as i32 - 4) / 2, pill_w, 4, [152, 162, 178, 232]);

        // Top-right Minimize (0), Maximize/Restore (1), Close (2) pills.
        // Each button uses a high-opacity dark slate fill (never low-alpha white!) plus a crisp
        // rim so the bright glyphs remain >12:1 contrast over pure-white and pure-black games.
        let btn_w = 36;
        let btn_h = 26;
        let gap = 4;
        let top = 4;
        let close_x = w as i32 - 6 - btn_w;
        let max_x = close_x - gap - btn_w;
        let min_x = max_x - gap - btn_w;
        let xs = [min_x, max_x, close_x];
        for (idx, &bx) in xs.iter().enumerate() {
            let is_hov = hovered == Some(idx as u8);
            let bg = if idx == 2 && is_hov {
                [214, 54, 68, 248]
            } else if is_hov {
                [54, 64, 84, 246]
            } else {
                [30, 36, 48, 238]
            };
            let rim = if idx == 2 && is_hov {
                [255, 160, 168, 220]
            } else if is_hov {
                [255, 255, 255, 110]
            } else {
                [255, 255, 255, 56]
            };
            fill_rect(buf, bx, top, btn_w, btn_h, bg);
            fill_rect(buf, bx, top, btn_w, 1, rim);
            fill_rect(buf, bx, top + btn_h - 1, btn_w, 1, rim);
            fill_rect(buf, bx, top, 1, btn_h, rim);
            fill_rect(buf, bx + btn_w - 1, top, 1, btn_h, rim);
            let fg = if is_hov { [255, 255, 255, 255] } else { [242, 246, 252, 255] };
            let cx = bx + btn_w / 2;
            let cy = top + btn_h / 2;
            match idx {
                // Minimize: crisp horizontal dash
                0 => fill_rect(buf, cx - 5, cy + 2, 11, 2, fg),
                // Maximize / Restore: crisp square (or layered double square when maximized)
                1 => {
                    if maximized {
                        fill_rect(buf, cx - 3, cy - 5, 9, 1, fg);
                        fill_rect(buf, cx + 5, cy - 5, 1, 8, fg);
                        fill_rect(buf, cx - 5, cy - 3, 9, 1, fg);
                        fill_rect(buf, cx - 5, cy + 4, 9, 1, fg);
                        fill_rect(buf, cx - 5, cy - 3, 1, 8, fg);
                        fill_rect(buf, cx + 3, cy - 3, 1, 8, fg);
                    } else {
                        fill_rect(buf, cx - 5, cy - 4, 11, 1, fg);
                        fill_rect(buf, cx - 5, cy + 4, 11, 1, fg);
                        fill_rect(buf, cx - 5, cy - 4, 1, 9, fg);
                        fill_rect(buf, cx + 5, cy - 4, 1, 9, fg);
                    }
                }
                // Close: crisp 2px-thick diagonal X
                _ => {
                    for d in -4..=4 {
                        put(buf, cx + d, cy + d, fg);
                        put(buf, cx + d + 1, cy + d, fg);
                        put(buf, cx + d, cy - d, fg);
                        put(buf, cx + d + 1, cy - d, fg);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_menu_touch(
        menu_touch: &mut super::Touch,
        menu_touch_id: &mut Option<u64>,
        menu_dragging: &mut bool,
        phase: TouchPhase,
        id: u64,
        at: (f64, f64),
        menu: &mut dyn super::GameMenu,
        app: &mut App,
    ) -> MenuFlow {
        match phase {
            TouchPhase::Started if menu_touch_id.is_none() => {
                *menu_touch_id = Some(id);
                menu.input_source(InputSource::MouseKeyboard);
                if menu.drag(super::DragPhase::Start, at, app) {
                    *menu_dragging = true;
                } else {
                    menu_touch.down(at);
                }
                MenuFlow::Stay
            }
            TouchPhase::Moved if *menu_touch_id == Some(id) => {
                if *menu_dragging {
                    let _ = menu.drag(super::DragPhase::Move, at, app);
                    MenuFlow::Stay
                } else {
                    match menu_touch.moved(at) {
                        super::Touched::Scroll(by) => menu.scroll(by, app),
                        super::Touched::ScrollX(down, by) => menu.scroll_x(down, by, app),
                        _ => MenuFlow::Stay,
                    }
                }
            }
            TouchPhase::Ended if *menu_touch_id == Some(id) => {
                *menu_touch_id = None;
                if *menu_dragging {
                    *menu_dragging = false;
                    let _ = menu.drag(super::DragPhase::End, at, app);
                    MenuFlow::Stay
                } else {
                    match menu_touch.up(at) {
                        super::Touched::Tap(pt) => menu.point(pt, Point::Touch, app),
                        super::Touched::ScrollEnd => {
                            menu.scroll_end();
                            MenuFlow::Stay
                        }
                        _ => MenuFlow::Stay,
                    }
                }
            }
            TouchPhase::Cancelled if *menu_touch_id == Some(id) => {
                *menu_touch_id = None;
                if *menu_dragging {
                    *menu_dragging = false;
                    let _ = menu.drag(super::DragPhase::End, at, app);
                } else if menu_touch.cancel() {
                    menu.scroll_end();
                }
                MenuFlow::Stay
            }
            _ => MenuFlow::Stay,
        }
    }

    impl Shell<'_> {
        /// Handles one touch phase (native touchscreen or mouse-to-touch emulation) on the active
        /// front-end [`View`].
        fn handle_view_touch(
            &mut self,
            events: &ActiveEventLoop,
            phase: TouchPhase,
            id: u64,
            at: (f64, f64),
        ) {
            match phase {
                TouchPhase::Started if self.touch_id.is_none() => {
                    self.touch_id = Some(id);
                    self.view.input_source(InputSource::MouseKeyboard);
                    if self.view.drag(super::DragPhase::Start, at) {
                        self.dragging = true;
                    } else {
                        self.touch.down(at);
                    }
                }
                TouchPhase::Moved if self.touch_id == Some(id) => {
                    if self.dragging {
                        let _ = self.view.drag(super::DragPhase::Move, at);
                    } else {
                        match self.touch.moved(at) {
                            super::Touched::Scroll(by) => {
                                let flow = self.view.scroll(by);
                                self.flow(events, flow);
                            }
                            super::Touched::ScrollX(down, by) => {
                                let flow = self.view.scroll_x(down, by);
                                self.flow(events, flow);
                            }
                            _ => {}
                        }
                    }
                }
                TouchPhase::Ended if self.touch_id == Some(id) => {
                    self.touch_id = None;
                    if self.dragging {
                        self.dragging = false;
                        let _ = self.view.drag(super::DragPhase::End, at);
                    } else {
                        match self.touch.up(at) {
                            super::Touched::Tap(pt) => {
                                let flow = self.view.point(pt, Point::Touch);
                                self.flow(events, flow);
                            }
                            super::Touched::ScrollEnd => {
                                self.view.scroll_end();
                            }
                            _ => {}
                        }
                    }
                }
                TouchPhase::Cancelled if self.touch_id == Some(id) => {
                    self.touch_id = None;
                    if self.dragging {
                        self.dragging = false;
                        let _ = self.view.drag(super::DragPhase::End, at);
                    } else if self.touch.cancel() {
                        self.view.scroll_end();
                    }
                }
                _ => {}
            }
        }
        fn flow(&mut self, events: &ActiveEventLoop, flow: Flow) {
            if flow == Flow::Leave {
                events.exit();
                return;
            }
            if let Some(cmd) = self.view.window_command() {
                match cmd {
                    WindowCommand::Minimize => {
                        if let Some(video) = &self.video {
                            video.minimize();
                        }
                    }
                    WindowCommand::ToggleMaximize => {
                        if let Some(video) = &self.video
                            && !video.is_fullscreen()
                        {
                            let max = video.toggle_maximize();
                            self.view.maximized_changed(max);
                        }
                    }
                    WindowCommand::DragMove => {
                        if let Some(video) = &self.video
                            && !video.is_fullscreen()
                        {
                            video.drag_window();
                        }
                    }
                    WindowCommand::Close => {
                        events.exit();
                        return;
                    }
                }
            }
            if let Some(on) = self.view.fullscreen()
                && let Some(video) = &self.video
                && on != video.is_fullscreen()
            {
                self.fullscreen = on;
                video.set_fullscreen(on);
            }
            // On iOS, present the system folder picker asynchronously and deliver via user_event.
            if self.view.pick_folder() {
                #[cfg(target_os = "ios")]
                {
                    let proxy = std::sync::Mutex::new(self.proxy.clone());
                    if !crate::picker::ios::start_pick_folder(move || {
                        let proxy = proxy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        let _ = proxy.send_event(());
                    }) {
                        self.view.picked_folder(None);
                    }
                }
                #[cfg(not(target_os = "ios"))]
                self.view.picked_folder(None);
            }
            if let Some(game) = self.view.game() {
                self.play(game);
            }
        }

        /// Plays a game that the view chose, in its window.
        fn play(&mut self, mut game: super::Game) {
            let proxy = std::sync::Mutex::new(self.proxy.clone());
            let waker = Waker::once(move || {
                let proxy = proxy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = proxy.send_event(());
            });
            let Some(video) = self.video.take() else { return };
            let menu_by = if self.view.game_menu().is_some() { MenuBy::Host } else { MenuBy::Core };
            let ports = game.ports.take();
            match open_game(game, waker, menu_by) {
                Ok(mut app) => {
                    if let Some(ports) = ports {
                        app.set_ports(ports);
                    }
                    let pads = std::mem::replace(&mut self.pads, Gamepads::new(None));
                    app.take_gamepads(pads);
                    app.take_window(video);
                    self.playing = Some(app);
                }
                Err(e) => {
                    self.video = Some(video);
                    self.view.ended(Ended::Failed(e));
                }
            }
        }

        /// The view's own menu over the game: it opens, is drawn when it changed, and is told
        /// what the gamepads press, while the game's app has it open.
        fn game_menu(&mut self) {
            let (Some(app), Some(menu)) = (&mut self.playing, self.view.game_menu()) else {
                return;
            };
            // Do not poll Shell's duplicate Gilrs instance on every gameplay frame while the
            // pause menu is closed.
            if !self.menu.open && !app.host_menu_open() {
                return;
            }
            let capturing = menu.capturing_input();
            let wants_pads = menu.wants_pads();
            let mut captured_pad: Option<&'static str> = None;
            let mut consider_press = |button: PadButton| {
                if capturing && captured_pad.is_none() {
                    let is_analog_trigger = wants_pads
                        && matches!(button, PadButton::LeftTrigger2 | PadButton::RightTrigger2);
                    if !is_analog_trigger {
                        let name = Controls::pad_source_name(Source::Button(button));
                        if name != "none" {
                            captured_pad = Some(name);
                        }
                    }
                }
            };
            for button in app.take_host_menu_pressed() {
                consider_press(button);
            }
            let pads = app.gamepads_mut();
            pads.poll();
            while let Some((_, event)) = pads.next_event() {
                if let PadEvent::Pressed(button) = event {
                    consider_press(button);
                }
            }
            let mut held = 0;
            let before = self.pad_held;
            pads.each(|_, pad| held |= pad_held(pad, before));
            self.pad_held = held;
            let was_open = self.menu.open;
            if !self.menu.follow(app, menu, held) {
                return;
            }
            if wants_pads {
                let mut snaps = Vec::new();
                let pads = app.gamepads();
                pads.each(|id, pad| {
                    let name = pads.name(id).unwrap_or_else(|| "Game Controller".to_owned());
                    snaps.push(PadSnapshot {
                        name,
                        buttons: super::pad_digital_buttons(pad),
                        sticks: [
                            pad.value(Axis::LeftStickX),
                            pad.value(Axis::LeftStickY),
                            pad.value(Axis::RightStickX),
                            pad.value(Axis::RightStickY),
                        ],
                        triggers: [
                            super::trigger_pressure(pad, PadButton::LeftTrigger2),
                            super::trigger_pressure(pad, PadButton::RightTrigger2),
                        ],
                    });
                });
                menu.pads(&snaps);
            }
            if was_open {
                if capturing {
                    let _ = self.menu.held.update(held, Instant::now());
                    if let Some(name) = captured_pad {
                        menu.input_source(InputSource::Gamepad);
                        let flow = menu.captured_pad(name, app);
                        self.menu.flow(app, flow);
                    }
                } else if menu.lock_gamepad_nav() {
                    let _ = self.menu.held.update(held, Instant::now());
                } else {
                    if held != 0 {
                        menu.input_source(InputSource::Gamepad);
                    }
                    self.menu.pads(app, menu, held);
                }
            }
            let _ = menu.tick();
            self.menu.draw(app, menu);
        }

        /// What the window says while the view's own menu is over the game.
        fn menu_event(&mut self, events: &ActiveEventLoop, event: WindowEvent) {
            let (Some(app), Some(menu)) = (&mut self.playing, self.view.game_menu()) else {
                return;
            };
            let flow = match event {
                WindowEvent::CloseRequested => {
                    self.game_ended();
                    events.exit();
                    return;
                }
                WindowEvent::KeyboardInput { event: key, .. } => {
                    let PhysicalKey::Code(code) = key.physical_key else { return };
                    let down = key.state == ElementState::Pressed;
                    if down {
                        menu.input_source(InputSource::MouseKeyboard);
                    }
                    if down && !key.repeat && menu.capturing_input() {
                        let name = if code == KeyCode::Escape {
                            Some("Escape")
                        } else {
                            Controls::key_code_name(code)
                        };
                        if let Some(name) = name {
                            menu.captured_key(name, app)
                        } else {
                            MenuFlow::Stay
                        }
                    } else {
                        match basics::action(code, self.modifiers) {
                            // F1 and Escape close it, as they open it.
                            Some(Action::Menu) if down && !key.repeat => {
                                app.toggle_menu();
                                MenuFlow::Stay
                            }
                            Some(Action::Menu) => MenuFlow::Stay,
                            // The app's own keys work while it is open, too.
                            Some(_) => {
                                app.on_window(WindowEvent::KeyboardInput {
                                    device_id: winit::event::DeviceId::dummy(),
                                    event: key,
                                    is_synthetic: false,
                                });
                                MenuFlow::Stay
                            }
                            // The app sees what is let go, so that nothing stays held in the game.
                            None if !down => {
                                app.on_window(WindowEvent::KeyboardInput {
                                    device_id: winit::event::DeviceId::dummy(),
                                    event: key,
                                    is_synthetic: false,
                                });
                                MenuFlow::Stay
                            }
                            None => match key_button(code) {
                                Some(button) if !key.repeat || button.repeats() => {
                                    menu.press(button, app)
                                }
                                _ => MenuFlow::Stay,
                            },
                        }
                    }
                }
                WindowEvent::ModifiersChanged(new) => {
                    self.modifiers = new.state();
                    app.on_window(WindowEvent::ModifiersChanged(new));
                    MenuFlow::Stay
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.clicks.moved(position.x, position.y);
                    let at = (position.x, position.y);
                    self.pointer = Some(at);
                    if self.menu_mouse_touch_down {
                        handle_menu_touch(
                            &mut self.menu_touch,
                            &mut self.menu_touch_id,
                            &mut self.menu_dragging,
                            TouchPhase::Moved,
                            MOUSE_TOUCH_ID,
                            at,
                            menu,
                            app,
                        )
                    } else {
                        if self.menu_mouse_drags {
                            let _ = menu.drag(super::DragPhase::Move, at, app);
                        }
                        MenuFlow::Stay
                    }
                }
                WindowEvent::CursorLeft { .. } => {
                    let at = self.pointer.unwrap_or((0.0, 0.0));
                    self.pointer = None;
                    if std::mem::take(&mut self.menu_mouse_drags) {
                        let _ = menu.drag(super::DragPhase::End, at, app);
                    }
                    if self.menu_mouse_touch_down {
                        self.menu_mouse_touch_down = false;
                        handle_menu_touch(
                            &mut self.menu_touch,
                            &mut self.menu_touch_id,
                            &mut self.menu_dragging,
                            TouchPhase::Cancelled,
                            MOUSE_TOUCH_ID,
                            at,
                            menu,
                            app,
                        )
                    } else {
                        MenuFlow::Stay
                    }
                }
                WindowEvent::Focused(false) => {
                    app.on_window(WindowEvent::Focused(false));
                    if std::mem::take(&mut self.menu_mouse_drags) {
                        let at = self.pointer.unwrap_or((0.0, 0.0));
                        let _ = menu.drag(super::DragPhase::End, at, app);
                    }
                    if self.menu_mouse_touch_down {
                        let at = self.pointer.unwrap_or((0.0, 0.0));
                        self.menu_mouse_touch_down = false;
                        handle_menu_touch(
                            &mut self.menu_touch,
                            &mut self.menu_touch_id,
                            &mut self.menu_dragging,
                            TouchPhase::Cancelled,
                            MOUSE_TOUCH_ID,
                            at,
                            menu,
                            app,
                        )
                    } else {
                        MenuFlow::Stay
                    }
                }
                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    button: MouseButton::Left,
                    ..
                } if self.menu_mouse_touch_down => {
                    self.menu_mouse_touch_down = false;
                    let at = self.pointer.unwrap_or((0.0, 0.0));
                    handle_menu_touch(
                        &mut self.menu_touch,
                        &mut self.menu_touch_id,
                        &mut self.menu_dragging,
                        TouchPhase::Ended,
                        MOUSE_TOUCH_ID,
                        at,
                        menu,
                        app,
                    )
                }
                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    button: MouseButton::Left,
                    ..
                } if self.menu_mouse_drags => {
                    self.menu_mouse_drags = false;
                    let at = self.pointer.unwrap_or((0.0, 0.0));
                    let _ = menu.drag(super::DragPhase::End, at, app);
                    MenuFlow::Stay
                }
                WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } => {
                    if button == MouseButton::Left
                        && super::mouse_as_touch()
                        && let Some(at) = self.pointer
                    {
                        self.menu_mouse_touch_down = true;
                        handle_menu_touch(
                            &mut self.menu_touch,
                            &mut self.menu_touch_id,
                            &mut self.menu_dragging,
                            TouchPhase::Started,
                            MOUSE_TOUCH_ID,
                            at,
                            menu,
                            app,
                        )
                    } else if button == MouseButton::Left
                        && let Some(at) = self.pointer
                        && menu.drag(super::DragPhase::Start, at, app)
                    {
                        menu.input_source(InputSource::MouseKeyboard);
                        self.menu_mouse_drags = true;
                        MenuFlow::Stay
                    } else {
                        menu.input_source(InputSource::MouseKeyboard);
                        match (self.pointer, button) {
                            (Some(at), MouseButton::Left) => {
                                let how = if self.clicks.pressed(Instant::now()) {
                                    Point::DoubleClick
                                } else {
                                    Point::Click
                                };
                                menu.point(at, how, app)
                            }
                            (Some(at), MouseButton::Right) => {
                                menu.point(at, Point::RightClick, app)
                            }
                            _ => MenuFlow::Stay,
                        }
                    }
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let by = match delta {
                        MouseScrollDelta::LineDelta(_, lines) => -f64::from(lines) * 48.0,
                        MouseScrollDelta::PixelDelta(at) => -at.y,
                    };
                    menu.scroll(by, app)
                }
                WindowEvent::Touch(touch) => handle_menu_touch(
                    &mut self.menu_touch,
                    &mut self.menu_touch_id,
                    &mut self.menu_dragging,
                    touch.phase,
                    touch.id,
                    (touch.location.x, touch.location.y),
                    menu,
                    app,
                ),
                WindowEvent::RedrawRequested => {
                    self.menu.drawn = (0, 0);
                    MenuFlow::Stay
                }
                WindowEvent::Resized(size) => {
                    app.on_window(WindowEvent::Resized(size));
                    self.menu.drawn = (0, 0);
                    MenuFlow::Stay
                }
                other => {
                    app.on_window(other);
                    MenuFlow::Stay
                }
            };
            self.menu.flow(app, flow);
            if !app.host_menu_open() {
                self.menu_mouse_touch_down = false;
                self.menu_mouse_drags = false;
                self.menu_touch_id = None;
                self.menu_dragging = false;
                let _ = self.menu_touch.cancel();
            }
            self.game_menu();
        }

        /// Brings the view's bar over the game up to date: the hotkeys and presses that are its,
        /// a leave from it, and its picture where it changed.
        fn sync_game_bar(&mut self) {
            let Some(app) = &mut self.playing else { return };
            // The menu has the overlay while it is open; the bar is drawn again once it closes.
            if app.host_menu_open() {
                // It still hears what comes, and rings.
                if let Some(bar) = self.view.game_bar() {
                    let _ = bar.changed();
                }
                self.bar.shown = false;
                self.bar.take_off_gpu(app);
                return;
            }
            let hotkeys = app.take_host_hotkeys();
            let presses = app.take_host_presses();
            if let Some(bar) = self.view.game_bar() {
                for action in hotkeys {
                    bar.hotkey(action);
                }
            }
            let bar = match self.view.game_bar() {
                Some(bar) if bar.shows() => Some(bar),
                _ => None,
            };
            let Some(bar) = bar else {
                app.set_host_bar_open(false);
                if std::mem::take(&mut self.bar.shown) {
                    if !self.bar.listed {
                        app.set_host_chrome(None);
                    }
                    app.set_host_inset(0);
                }
                self.bar.take_off_gpu(app);
                return;
            };
            for press in presses {
                let button = match press {
                    forge_menu::Press::Up => Button::Up,
                    forge_menu::Press::Down => Button::Down,
                    forge_menu::Press::Left => Button::Left,
                    forge_menu::Press::Right => Button::Right,
                    forge_menu::Press::Select | forge_menu::Press::Save => Button::South,
                    forge_menu::Press::Back | forge_menu::Press::Close => Button::East,
                };
                bar.press(button);
            }
            if bar.leaves() {
                crate::control::Control::quit(app);
                return;
            }
            if bar.wants_fullscreen() {
                app.toggle_fullscreen();
            }
            bar.set_fullscreen(app.is_fullscreen());
            if bar.wants_menu() && !app.host_menu_open() {
                app.toggle_menu();
                return;
            }
            app.set_host_bar_open(bar.is_open());
            let size = app.window_pixels();
            if size.0 == 0 || size.1 == 0 {
                return;
            }
            let mut gpu = app.is_gpu_accelerated() && !self.bar.gpu_failed;
            let epoch = app.gpu_epoch();
            let lost = self.bar.listed && epoch != self.bar.epoch;
            let redraw = bar.changed() || size != self.bar.size || !self.bar.shown || lost;
            if redraw {
                bar.set_scale(app.scale_factor() as f32);
                bar.set_gpu(gpu);
                self.bar.epoch = epoch;
                self.bar.frame.begin(size, epoch);
                let whole = [0, 0, size.0 as i32, size.1 as i32];
                let listed = gpu
                    && bar.draw_gpu(&mut self.bar.frame)
                    && app.set_host_bar(Some(&self.bar.frame), whole);
                if !listed {
                    if std::mem::take(&mut gpu) {
                        self.bar.gpu_failed = true;
                        bar.set_gpu(false);
                    }
                    self.bar.take_off_gpu(app);
                    let len = size.0 as usize * size.1 as usize * 4;
                    self.bar.pixels.clear();
                    self.bar.pixels.resize(len, 0);
                    bar.draw(&mut self.bar.pixels, size);
                }
                app.set_host_inset(bar.inset());
                self.bar.size = size;
                let pictured = std::mem::replace(&mut self.bar.shown, true) && !self.bar.listed;
                self.bar.listed = listed;
                if listed && pictured {
                    self.chrome.visible = false;
                    app.set_host_chrome(None);
                } else if listed {
                    // The title bar's picture, if it shows, is over the bar's list as it is.
                } else if self.chrome.visible && self.chrome.pixels.len() == self.bar.pixels.len() {
                    over_bar(&self.bar.pixels, &self.chrome.pixels, size.0, &mut self.chrome.both);
                    app.set_host_chrome(Some((&self.chrome.both, size)));
                } else {
                    self.chrome.visible = false;
                    app.set_host_chrome(Some((&self.bar.pixels, size)));
                }
            }
            if !redraw && self.bar.listed {
                self.bar.frame.begin(size, epoch);
                if bar.pictures(&mut self.bar.frame) {
                    app.set_host_pictures(&self.bar.frame);
                }
            }
            // The bar's layer on the GPU, which the game's pictures then show in its place. Where
            // the GPU cannot draw it, the bar draws it in its own picture from now on.
            if gpu && (redraw || bar.layer_changed()) {
                match bar.layer() {
                    Some([x, y, w, h]) if w >= 1.0 && h >= 1.0 => {
                        self.bar.layer_frame.begin((w as u32, h as u32), epoch);
                        let drawn = bar.draw_layer(&mut self.bar.layer_frame)
                            && app.set_host_layer(
                                Some(&self.bar.layer_frame),
                                [x as i32, y as i32, w as i32, h as i32],
                            );
                        self.bar.layered = drawn;
                        if !drawn {
                            self.bar.gpu_failed = true;
                            bar.set_gpu(false);
                            self.bar.shown = false;
                        }
                    }
                    _ => {
                        if std::mem::take(&mut self.bar.layered) {
                            app.set_host_layer(None, [0; 4]);
                        }
                    }
                }
            }
        }

        /// What the window says to the view's bar while a game goes on: `true` where it was the bar's.
        fn bar_event(&mut self, event: &WindowEvent) -> bool {
            if !self.bar.shown {
                self.bar.finger = None;
                if let WindowEvent::CursorMoved { position, .. } = event {
                    self.bar.pointer = Some((position.x, position.y));
                }
                return false;
            }
            let Some(bar) = self.view.game_bar() else { return false };
            let taken = match event {
                WindowEvent::CursorMoved { position, .. } => {
                    self.bar.pointer = Some((position.x, position.y));
                    bar.pointer((position.x, position.y), super::Pointer::Move);
                    false
                }
                WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                    let what = if *state == ElementState::Pressed {
                        super::Pointer::Down
                    } else {
                        super::Pointer::Up
                    };
                    self.bar.pointer.is_some_and(|at| bar.pointer(at, what))
                }
                // Nothing of the bar is pointed at any more.
                WindowEvent::CursorLeft { .. } => {
                    bar.pointer((-1.0, -1.0), super::Pointer::Move);
                    false
                }
                // The first finger on the bar is its pointer until it is lifted; the others are the
                // game's.
                WindowEvent::Touch(touch) => {
                    let at = (touch.location.x, touch.location.y);
                    let held = self.bar.finger == Some(touch.id);
                    match touch.phase {
                        TouchPhase::Started if self.bar.finger.is_none() => {
                            let taken = bar.pointer(at, super::Pointer::Down);
                            self.bar.finger = taken.then_some(touch.id);
                            taken
                        }
                        TouchPhase::Moved if held => bar.pointer(at, super::Pointer::Move) || held,
                        TouchPhase::Ended | TouchPhase::Cancelled if held => {
                            self.bar.finger = None;
                            // A touch that was taken away lets go of nothing.
                            let ended = touch.phase == TouchPhase::Ended;
                            let at = if ended { at } else { (-1.0, -1.0) };
                            bar.pointer(at, super::Pointer::Up) || held
                        }
                        _ => false,
                    }
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let lines = match delta {
                        winit::event::MouseScrollDelta::LineDelta(_, y) => -*y,
                        winit::event::MouseScrollDelta::PixelDelta(p) => -(p.y as f32) / 40.0,
                    };
                    self.bar.pointer.is_some_and(|at| bar.wheel(at, lines))
                }
                WindowEvent::KeyboardInput { event: key, .. }
                    if key.state == ElementState::Pressed =>
                {
                    let PhysicalKey::Code(code) = key.physical_key else { return false };
                    if bar.typing() {
                        let typed = match code {
                            KeyCode::Enter | KeyCode::NumpadEnter => "\r".to_owned(),
                            KeyCode::Backspace => "\u{8}".to_owned(),
                            KeyCode::Escape => "\u{1b}".to_owned(),
                            _ => key.text.as_ref().map(|t| t.to_string()).unwrap_or_default(),
                        };
                        bar.text(&typed);
                        true
                    } else if bar.is_open() {
                        match key_button(code) {
                            Some(button) => {
                                bar.press(button);
                                true
                            }
                            None => false,
                        }
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if taken {
                self.sync_game_bar();
            }
            taken
        }

        /// Updates or hides the desktop floating hover titlebar overlay over a running game.
        fn sync_game_chrome(&mut self) {
            let Some(app) = &mut self.playing else { return };
            // While the view's bar shows as a picture, the title bar is drawn over its top and taken
            // off it again.
            let bar_shown = self.bar.shown && !self.bar.listed;
            let hide = |app: &mut App, bar: &BarDrawn| {
                if bar_shown {
                    app.set_host_chrome(Some((&bar.pixels, bar.size)));
                } else {
                    app.set_host_chrome(None);
                }
            };
            if !self.view.custom_decorations() || app.host_menu_open() || app.is_fullscreen() {
                if self.chrome.visible {
                    self.chrome.visible = false;
                    self.chrome.hovered = None;
                    hide(app, &self.bar);
                }
                return;
            }
            let size = app.window_pixels();
            let maximized = app.is_maximized();
            let show = self.pointer.is_some_and(|at| {
                at.1 >= 0.0
                    && if self.chrome.visible {
                        at.1 <= f64::from(CHROME_BAR_H) + 4.0
                    } else {
                        at.1 <= CHROME_TRIGGER_H
                    }
            });
            if !show {
                if self.chrome.visible {
                    self.chrome.visible = false;
                    self.chrome.hovered = None;
                    hide(app, &self.bar);
                }
                return;
            }
            let hovered = self.pointer.and_then(|at| chrome_button_at(at, size.0));
            let key = (size.0, size.1, maximized, hovered);
            if !self.chrome.visible || self.chrome.drawn != key {
                self.chrome.visible = true;
                self.chrome.hovered = hovered;
                self.chrome.drawn = key;
                draw_game_chrome_bar(&mut self.chrome.pixels, size, maximized, hovered);
                if bar_shown && self.bar.size == size {
                    over_bar(&self.bar.pixels, &self.chrome.pixels, size.0, &mut self.chrome.both);
                    app.set_host_chrome(Some((&self.chrome.both, size)));
                } else {
                    app.set_host_chrome(Some((&self.chrome.pixels, size)));
                }
            }
        }

        /// The game ended: the window is the view's again.
        fn game_ended(&mut self) {
            self.menu.open = false;
            self.bar.shown = false;
            self.chrome.visible = false;
            self.chrome.hovered = None;
            let Some(mut app) = self.playing.take() else { return };
            self.bar.take_off_gpu(&mut app);
            let (video, pads, stopped) = app.give_back();
            self.pads = pads;
            if let Some(video) = video {
                video.set_title(&self.title);
                video.set_vsync(true);
                // The game's own setting can have changed it.
                let on = video.is_fullscreen();
                if on != self.fullscreen {
                    self.fullscreen = on;
                    self.view.fullscreen_changed(on);
                }
                self.video = Some(video);
            }
            // What is held when the game ends is no press: A that quit the game plays nothing, and
            // Select and Start that did open no menu.
            self.pads.poll();
            while self.pads.next_event().is_some() {}
            let mut held = 0;
            let before = self.pad_held;
            self.pads.each(|_, pad| held |= pad_held(pad, before));
            self.pad_held = held;
            self.held.rest(Instant::now());
            self.keys_held = 0;
            self.mouse_touch_down = false;
            self.touch_id = None;
            self.dragging = false;
            let _ = self.touch.cancel();
            self.menu_mouse_touch_down = false;
            self.menu_mouse_drags = false;
            self.menu_touch_id = None;
            self.menu_dragging = false;
            let _ = self.menu_touch.cancel();
            self.view.ended(stopped.map_or(Ended::Quit, Ended::Failed));
            if std::mem::take(&mut self.woken_meanwhile) {
                let _ = self.view.woken();
            }
            self.draw(true);
        }

        fn draw(&mut self, force: bool) {
            let Some(video) = &mut self.video else { return };
            let size = video.window_pixels();
            if size.0 == 0 || size.1 == 0 {
                return;
            }
            if !force && size == self.drawn && !self.view.changed() {
                return;
            }
            self.drawn = size;
            if video.is_gpu_accelerated() {
                self.ui_frame.begin(size, video.gpu_epoch());
                if self.view.draw_gpu(&mut self.ui_frame) && video.draw_ui(&self.ui_frame) {
                    return;
                }
            }
            let len = size.0 as usize * size.1 as usize * 4;
            if self.frame_buf.len() != len {
                self.frame_buf.resize(len, 0);
            }
            self.view.draw(&mut self.frame_buf, size);
            video.set_pixels(size, &self.frame_buf);
            video.show();
        }

        fn key(
            &mut self,
            events: &ActiveEventLoop,
            (key, text): (KeyCode, Option<&str>),
            down: bool,
            repeat: bool,
        ) {
            if down {
                self.view.input_source(InputSource::MouseKeyboard);
            }
            if down && !repeat && self.view.capturing_input() {
                let name = if key == KeyCode::Escape {
                    Some("Escape")
                } else {
                    Controls::key_code_name(key)
                };
                if let Some(name) = name {
                    let flow = self.view.captured_key(name);
                    self.flow(events, flow);
                }
                return;
            }
            if down && !repeat && key == KeyCode::Escape && self.fullscreen {
                self.toggle_fullscreen();
                return;
            }
            if down && let Some(Action::Fullscreen) = basics::action(key, self.modifiers) {
                self.toggle_fullscreen();
                return;
            }
            let plain = !self.modifiers.control_key() && !self.modifiers.alt_key();
            if down && self.view.typing() {
                let paste = (key == KeyCode::KeyV
                    && (self.modifiers.control_key() || self.modifiers.super_key()))
                    || (key == KeyCode::Insert && self.modifiers.shift_key());
                if paste {
                    if let Some(clip) = super::read_clipboard() {
                        let flow = self.view.text(&clip);
                        self.flow(events, flow);
                    }
                    return;
                }
                if (key == KeyCode::Backspace || key == KeyCode::KeyU)
                    && self.modifiers.control_key()
                {
                    let flow = self.view.text("\x15");
                    self.flow(events, flow);
                    return;
                }
                if key == KeyCode::Backspace && plain {
                    let flow = self.view.text("\x08");
                    self.flow(events, flow);
                    return;
                }
                if let Some(text) = text.filter(|t| plain && t.chars().all(|c| !c.is_control())) {
                    let flow = self.view.text(text);
                    self.flow(events, flow);
                    return;
                }
            } else if down
                && !repeat
                && (key == KeyCode::Slash || (self.modifiers.control_key() && key == KeyCode::KeyF))
            {
                let flow = self.view.find();
                self.flow(events, flow);
                return;
            }
            let Some(button) = key_button(key) else { return };
            if down {
                self.keys_held |= button.bit();
                // The system repeats keys by itself.
                if repeat && !button.repeats() {
                    return;
                }
                let flow = self.view.press(button);
                self.flow(events, flow);
            } else {
                self.keys_held &= !button.bit();
            }
        }

        fn toggle_fullscreen(&mut self) {
            if let Some(video) = &self.video {
                self.fullscreen = !video.is_fullscreen();
                video.set_fullscreen(self.fullscreen);
                self.view.fullscreen_changed(self.fullscreen);
            }
        }

        fn read_pads(&mut self, events: &ActiveEventLoop) {
            let capturing = self.view.capturing_input();
            let wants_pads = self.view.wants_pads();
            let mut captured_pad: Option<&'static str> = None;
            self.pads.poll();
            while let Some((_, event)) = self.pads.next_event() {
                if capturing
                    && captured_pad.is_none()
                    && let PadEvent::Pressed(button) = event
                {
                    // Analog triggers (L2/R2) and analog sticks are captured via the view's live
                    // PadSnapshot hold-to-register detector so light touches never misfire.
                    let is_analog_trigger = wants_pads
                        && matches!(button, PadButton::LeftTrigger2 | PadButton::RightTrigger2);
                    if !is_analog_trigger {
                        let name = Controls::pad_source_name(Source::Button(button));
                        if name != "none" {
                            captured_pad = Some(name);
                        }
                    }
                }
            }
            let mut held = 0;
            let before = self.pad_held;
            self.pads.each(|_, pad| held |= pad_held(pad, before));
            self.pad_held = held;
            if wants_pads {
                let mut snaps = Vec::new();
                self.pads.each(|id, pad| {
                    let name = self.pads.name(id).unwrap_or_else(|| "Game Controller".to_owned());
                    snaps.push(PadSnapshot {
                        name,
                        buttons: super::pad_digital_buttons(pad),
                        sticks: [
                            pad.value(Axis::LeftStickX),
                            pad.value(Axis::LeftStickY),
                            pad.value(Axis::RightStickX),
                            pad.value(Axis::RightStickY),
                        ],
                        triggers: [
                            super::trigger_pressure(pad, PadButton::LeftTrigger2),
                            super::trigger_pressure(pad, PadButton::RightTrigger2),
                        ],
                    });
                });
                self.view.pads(&snaps);
            }
            if capturing {
                // Keep repeat tracker in sync without firing UI navigation presses.
                let _ = self.held.update(held, Instant::now());
                if let Some(name) = captured_pad {
                    self.view.input_source(InputSource::Gamepad);
                    let flow = self.view.captured_pad(name);
                    self.flow(events, flow);
                }
                return;
            }
            if self.view.lock_gamepad_nav() {
                // Lock out all gamepad UI navigation while testing/configuring controllers in GUI
                // mode so pressing B, Start, LB/RB, or D-Pad never navigates off the page.
                let _ = self.held.update(held, Instant::now());
                return;
            }
            for button in self.held.update(held, Instant::now()) {
                self.view.input_source(InputSource::Gamepad);
                let flow = self.view.press(button);
                self.flow(events, flow);
            }
        }
    }

    fn resize_edge(at: (f64, f64), size: (u32, u32)) -> Option<winit::window::ResizeDirection> {
        use winit::window::ResizeDirection;
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        if w < 32.0 || h < 32.0 {
            return None;
        }
        let border = 6.0;
        let left = at.0 < border;
        let right = at.0 > w - border;
        let top = at.1 < border;
        let bottom = at.1 > h - border;
        Some(match (left, right, top, bottom) {
            (true, _, true, _) => ResizeDirection::NorthWest,
            (_, true, true, _) => ResizeDirection::NorthEast,
            (true, _, _, true) => ResizeDirection::SouthWest,
            (_, true, _, true) => ResizeDirection::SouthEast,
            (true, _, _, _) => ResizeDirection::West,
            (_, true, _, _) => ResizeDirection::East,
            (_, _, true, _) => ResizeDirection::North,
            (_, _, _, true) => ResizeDirection::South,
            _ => return None,
        })
    }

    fn resize_cursor(edge: Option<winit::window::ResizeDirection>) -> winit::window::CursorIcon {
        use winit::window::{CursorIcon, ResizeDirection};
        match edge {
            Some(ResizeDirection::North | ResizeDirection::South) => CursorIcon::NsResize,
            Some(ResizeDirection::East | ResizeDirection::West) => CursorIcon::EwResize,
            Some(ResizeDirection::NorthWest | ResizeDirection::SouthEast) => CursorIcon::NwseResize,
            Some(ResizeDirection::NorthEast | ResizeDirection::SouthWest) => CursorIcon::NeswResize,
            None => CursorIcon::Default,
        }
    }

    /// Wraps a standalone [`App`] with the built-in [`crate::ingame::MiniMenu`] over [`MenuHost`]
    /// so every standalone core gets the mini-frontend pause overlay on desktop and iOS without
    /// duplicating the event loop or polling gamepads while the menu is closed.
    pub(crate) struct StandaloneHost {
        app: App,
        menu: MenuHost,
        game_menu: crate::ingame::MiniMenu,
        pad_held: u16,
        clicks: Clicks,
        pointer: Option<(f64, f64)>,
        modifiers: ModifiersState,
        menu_touch: super::Touch,
        menu_touch_id: Option<u64>,
        menu_dragging: bool,
        menu_mouse_drags: bool,
        last_cursor: Option<winit::window::CursorIcon>,
    }

    impl StandaloneHost {
        pub(crate) fn new(app: App) -> Self {
            Self {
                app,
                menu: MenuHost::default(),
                game_menu: crate::ingame::MiniMenu::default(),
                pad_held: 0,
                clicks: Clicks::default(),
                pointer: None,
                modifiers: ModifiersState::empty(),
                menu_touch: super::Touch::default(),
                menu_touch_id: None,
                menu_dragging: false,
                menu_mouse_drags: false,
                last_cursor: None,
            }
        }

        pub(crate) fn into_app(self) -> App {
            self.app
        }

        #[cfg(target_os = "ios")]
        pub(crate) fn take_window(&mut self, video: Video) {
            self.app.take_window(video);
        }

        fn sync_menu(&mut self) {
            use super::GameMenu as _;
            if !self.app.host_menu_open() {
                if self.menu.open {
                    self.menu.open = false;
                    self.menu.drawn = (0, 0);
                    if self.last_cursor != Some(winit::window::CursorIcon::Default) {
                        self.app.set_cursor_icon(winit::window::CursorIcon::Default);
                        self.last_cursor = Some(winit::window::CursorIcon::Default);
                    }
                    self.menu_mouse_drags = false;
                    self.menu_touch_id = None;
                    self.menu_dragging = false;
                    let _ = self.menu_touch.cancel();
                }
                return;
            }
            let mut metrics = self.app.display_metrics();
            metrics.touch = cfg!(target_os = "ios") || super::mouse_as_touch();
            metrics.dark_mode = Some(true);
            self.game_menu.display_metrics(metrics);
            let capturing = self.game_menu.capturing_input();
            let mut captured_pad: Option<&'static str> = None;
            let before = self.pad_held;
            let mut consider_press = |button: PadButton| {
                if capturing && captured_pad.is_none() {
                    let name = Controls::pad_source_name(Source::Button(button));
                    if name != "none" {
                        captured_pad = Some(name);
                    }
                }
            };
            for button in self.app.take_host_menu_pressed() {
                consider_press(button);
            }
            let pads = self.app.gamepads_mut();
            pads.poll();
            while let Some((_, event)) = pads.next_event() {
                if let PadEvent::Pressed(button) = event {
                    consider_press(button);
                }
            }
            let mut held = 0u16;
            pads.each(|_, pad| held |= pad_held(pad, before));
            self.pad_held = held;

            let was_open = self.menu.open;
            if !self.menu.follow(&mut self.app, &mut self.game_menu, held) {
                return;
            }
            if was_open {
                if capturing {
                    let _ = self.menu.held.update(held, Instant::now());
                    if let Some(name) = captured_pad {
                        self.game_menu.input_source(InputSource::Gamepad);
                        let flow = self.game_menu.captured_pad(name, &mut self.app);
                        self.menu.flow(&mut self.app, flow);
                    }
                } else {
                    if held != 0 {
                        self.game_menu.input_source(InputSource::Gamepad);
                    }
                    self.menu.pads(&mut self.app, &mut self.game_menu, held);
                }
            }
            let _ = self.game_menu.tick();
            self.menu.draw(&mut self.app, &mut self.game_menu);
        }

        fn menu_event(&mut self, events: &ActiveEventLoop, event: WindowEvent) {
            use super::GameMenu as _;
            if !self.menu.open {
                self.sync_menu();
            }
            let flow = match event {
                WindowEvent::CloseRequested => {
                    self.app.on_window(WindowEvent::CloseRequested);
                    events.exit();
                    return;
                }
                WindowEvent::KeyboardInput { event: key, .. } => {
                    let PhysicalKey::Code(code) = key.physical_key else { return };
                    let down = key.state == ElementState::Pressed;
                    if down {
                        self.game_menu.input_source(InputSource::MouseKeyboard);
                    }
                    if down && !key.repeat && self.game_menu.capturing_input() {
                        let name = if code == KeyCode::Escape {
                            Some("Escape")
                        } else {
                            Controls::key_code_name(code)
                        };
                        if let Some(name) = name {
                            self.game_menu.captured_key(name, &mut self.app)
                        } else {
                            MenuFlow::Stay
                        }
                    } else {
                        match basics::action(code, self.modifiers) {
                            Some(Action::Menu) if down && !key.repeat => {
                                self.app.toggle_menu();
                                MenuFlow::Stay
                            }
                            Some(Action::Menu) => MenuFlow::Stay,
                            Some(_) => {
                                self.app.on_window(WindowEvent::KeyboardInput {
                                    device_id: winit::event::DeviceId::dummy(),
                                    event: key,
                                    is_synthetic: false,
                                });
                                MenuFlow::Stay
                            }
                            None if !down => {
                                self.app.on_window(WindowEvent::KeyboardInput {
                                    device_id: winit::event::DeviceId::dummy(),
                                    event: key,
                                    is_synthetic: false,
                                });
                                MenuFlow::Stay
                            }
                            None => match key_button(code) {
                                Some(button) if !key.repeat || button.repeats() => {
                                    self.game_menu.press(button, &mut self.app)
                                }
                                _ => MenuFlow::Stay,
                            },
                        }
                    }
                }
                WindowEvent::ModifiersChanged(new) => {
                    self.modifiers = new.state();
                    self.app.on_window(WindowEvent::ModifiersChanged(new));
                    MenuFlow::Stay
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.clicks.moved(position.x, position.y);
                    let at = (position.x, position.y);
                    self.pointer = Some(at);
                    if self.menu_mouse_drags {
                        let _ = self.game_menu.drag(super::DragPhase::Move, at, &mut self.app);
                    } else {
                        let hand = self.game_menu.hover(Some(at));
                        let icon = if hand {
                            winit::window::CursorIcon::Pointer
                        } else {
                            winit::window::CursorIcon::Default
                        };
                        if self.last_cursor != Some(icon) {
                            self.app.set_cursor_icon(icon);
                            self.last_cursor = Some(icon);
                        }
                    }
                    MenuFlow::Stay
                }
                WindowEvent::CursorLeft { .. } => {
                    let at = self.pointer.unwrap_or((0.0, 0.0));
                    self.pointer = None;
                    let _ = self.game_menu.hover(None);
                    if std::mem::take(&mut self.menu_mouse_drags) {
                        let _ = self.game_menu.drag(super::DragPhase::End, at, &mut self.app);
                    }
                    MenuFlow::Stay
                }
                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    button: MouseButton::Left,
                    ..
                } if self.menu_mouse_drags => {
                    self.menu_mouse_drags = false;
                    let at = self.pointer.unwrap_or((0.0, 0.0));
                    let _ = self.game_menu.drag(super::DragPhase::End, at, &mut self.app);
                    MenuFlow::Stay
                }
                WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } => {
                    self.game_menu.input_source(InputSource::MouseKeyboard);
                    if button == MouseButton::Left
                        && let Some(at) = self.pointer
                        && self.game_menu.drag(super::DragPhase::Start, at, &mut self.app)
                    {
                        self.menu_mouse_drags = true;
                        MenuFlow::Stay
                    } else {
                        match (self.pointer, button) {
                            (Some(at), MouseButton::Left) => {
                                let how = if self.clicks.pressed(Instant::now()) {
                                    Point::DoubleClick
                                } else {
                                    Point::Click
                                };
                                self.game_menu.point(at, how, &mut self.app)
                            }
                            (Some(at), MouseButton::Right) => {
                                self.game_menu.point(at, Point::RightClick, &mut self.app)
                            }
                            _ => MenuFlow::Stay,
                        }
                    }
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let by = match delta {
                        MouseScrollDelta::LineDelta(_, lines) => -f64::from(lines) * 48.0,
                        MouseScrollDelta::PixelDelta(at) => -at.y,
                    };
                    self.game_menu.wheel_scroll(by as f32);
                    MenuFlow::Stay
                }
                WindowEvent::Touch(touch) => handle_menu_touch(
                    &mut self.menu_touch,
                    &mut self.menu_touch_id,
                    &mut self.menu_dragging,
                    touch.phase,
                    touch.id,
                    (touch.location.x, touch.location.y),
                    &mut self.game_menu,
                    &mut self.app,
                ),
                WindowEvent::RedrawRequested => {
                    self.menu.drawn = (0, 0);
                    MenuFlow::Stay
                }
                WindowEvent::Resized(size) => {
                    self.app.on_window(WindowEvent::Resized(size));
                    self.menu.drawn = (0, 0);
                    MenuFlow::Stay
                }
                other => {
                    self.app.on_window(other);
                    MenuFlow::Stay
                }
            };
            self.menu.flow(&mut self.app, flow);
            if !self.app.host_menu_open() {
                if self.last_cursor != Some(winit::window::CursorIcon::Default) {
                    self.app.set_cursor_icon(winit::window::CursorIcon::Default);
                    self.last_cursor = Some(winit::window::CursorIcon::Default);
                }
                self.menu_mouse_drags = false;
                self.menu_touch_id = None;
                self.menu_dragging = false;
                let _ = self.menu_touch.cancel();
            }
            self.sync_menu();
        }
    }

    impl ApplicationHandler for StandaloneHost {
        fn user_event(&mut self, events: &ActiveEventLoop, (): ()) {
            self.app.user_event(events, ());
        }

        fn resumed(&mut self, events: &ActiveEventLoop) {
            self.app.resumed(events);
        }

        fn window_event(&mut self, events: &ActiveEventLoop, window: WindowId, event: WindowEvent) {
            if self.app.host_menu_open() {
                self.menu_event(events, event);
            } else {
                match &event {
                    WindowEvent::CursorMoved { position, .. } => {
                        self.pointer = Some((position.x, position.y));
                    }
                    WindowEvent::CursorLeft { .. } => {
                        self.pointer = None;
                    }
                    WindowEvent::ModifiersChanged(new) => {
                        self.modifiers = new.state();
                    }
                    _ => {}
                }
                self.app.window_event(events, window, event);
            }
        }

        fn about_to_wait(&mut self, events: &ActiveEventLoop) {
            use super::GameMenu as _;
            self.app.about_to_wait(events);
            if self.app.host_menu_open() || self.menu.open {
                self.sync_menu();
            }
            if self.app.host_menu_open() {
                let wait =
                    if self.app.gamepads().connected_any() { PAD_TURN } else { super::PAD_HOTPLUG };
                let pad_at = Instant::now() + wait;
                let next = self.game_menu.next().map_or(pad_at, |anim| anim.min(pad_at));
                events.set_control_flow(ControlFlow::WaitUntil(next));
            }
        }
    }

    /// The front end's button of a key, by the standard keyboard's layout.
    fn key_button(key: KeyCode) -> Option<Button> {
        Some(match key {
            KeyCode::ArrowUp | KeyCode::KeyW => Button::Up,
            KeyCode::ArrowDown | KeyCode::KeyS => Button::Down,
            KeyCode::ArrowLeft | KeyCode::KeyA => Button::Left,
            KeyCode::ArrowRight | KeyCode::KeyD => Button::Right,
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::KeyZ => Button::South,
            KeyCode::Backspace | KeyCode::Escape | KeyCode::KeyX => Button::East,
            KeyCode::KeyC => Button::West,
            KeyCode::KeyV => Button::North,
            KeyCode::Digit1 => Button::L1,
            KeyCode::Digit2 => Button::R1,
            KeyCode::KeyQ | KeyCode::PageUp => Button::L2,
            KeyCode::KeyE | KeyCode::PageDown => Button::R2,
            KeyCode::Space => Button::Start,
            KeyCode::Tab => Button::Select,
            _ => return None,
        })
    }

    impl ApplicationHandler for Shell<'_> {
        fn user_event(&mut self, events: &ActiveEventLoop, (): ()) {
            if let Some(app) = &mut self.playing {
                // The game's console and the view's work wake the app the same way.
                app.woke();
                if self.pending.swap(false, Ordering::AcqRel) {
                    if self.view.game_bar().is_some_and(|bar| bar.keeps_view_awake()) {
                        let _ = self.view.woken();
                    } else {
                        self.woken_meanwhile = true;
                    }
                }
                self.sync_game_bar();
                return;
            }
            #[cfg(target_os = "ios")]
            if let Some(picked) = crate::picker::ios::take_picked() {
                let folder = picked.map(|p| {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned());
                    super::PickedFolder { tree: p.to_string_lossy().into_owned(), name }
                });
                self.view.picked_folder(folder);
            }
            self.pending.store(false, Ordering::Release);
            let flow = self.view.woken();
            self.flow(events, flow);
        }

        fn resumed(&mut self, events: &ActiveEventLoop) {
            if let Some(app) = &mut self.playing {
                #[cfg(target_os = "ios")]
                {
                    crate::control::Control::pause(app, false);
                    app.redraw();
                }
                #[cfg(not(target_os = "ios"))]
                let _ = app;
                return;
            }
            if self.video.is_some() {
                return;
            }
            let decorated = !self.view.custom_decorations();
            match Video::new_decorated(events, &self.title, (1, 1), self.fullscreen, decorated) {
                Ok(video) => {
                    video.set_vsync(true);
                    self.view.maximized_changed(video.is_maximized());
                    let metrics = video.display_metrics();
                    self.touch.set_scale(metrics.scale);
                    self.menu_touch.set_scale(metrics.scale);
                    self.view.display_metrics(metrics);
                    self.view.set_gpu_accelerated(video.is_gpu_accelerated());
                    self.video = Some(video);
                    self.draw(true);
                }
                Err(e) => {
                    self.failed = Some(format!("cannot open a window: {e}"));
                    events.exit();
                }
            }
        }

        fn suspended(&mut self, _: &ActiveEventLoop) {
            #[cfg(target_os = "ios")]
            if let Some(app) = &mut self.playing {
                crate::control::Control::pause(app, true);
            }
        }

        fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            // Not for what the system asks over the app, as for the camera: only behind another app.
            #[cfg(target_os = "ios")]
            if let WindowEvent::Occluded(away) = event
                && let Some(bar) = self.view.game_bar()
            {
                bar.away(away);
            }
            if self.playing.is_some() {
                let csd = self.view.custom_decorations();
                let menu_open = self.playing.as_ref().is_some_and(App::host_menu_open);
                if menu_open {
                    if csd {
                        match &event {
                            WindowEvent::CursorMoved { position, .. } => {
                                if let Some(app) = &self.playing {
                                    let edge = (!app.is_fullscreen() && !app.is_maximized())
                                        .then(|| {
                                            resize_edge(
                                                (position.x, position.y),
                                                app.window_pixels(),
                                            )
                                        })
                                        .flatten();
                                    let icon = resize_cursor(edge);
                                    if self.last_cursor != Some(icon) {
                                        self.last_cursor = Some(icon);
                                        app.set_cursor_icon(icon);
                                    }
                                }
                            }
                            WindowEvent::MouseInput {
                                state: ElementState::Pressed,
                                button: MouseButton::Left,
                                ..
                            } => {
                                if let (Some(app), Some(at)) = (&self.playing, self.pointer)
                                    && !app.is_fullscreen()
                                {
                                    if !app.is_maximized()
                                        && let Some(dir) = resize_edge(at, app.window_pixels())
                                    {
                                        app.drag_resize_window(dir);
                                        return;
                                    }
                                    if !super::mouse_as_touch() && at.1 <= 24.0 {
                                        if self.clicks.pressed(Instant::now()) {
                                            let max = app.toggle_maximize();
                                            self.view.maximized_changed(max);
                                        } else {
                                            app.drag_window();
                                        }
                                        return;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    return self.menu_event(events, event);
                }
                if self.bar_event(&event) {
                    return;
                }

                // Borderless CSD window chrome while playing a game: edge resize + top-sliver
                // hover overlay (drag, double-click maximize, Minimize / Maximize / Close).
                if csd {
                    match &event {
                        WindowEvent::CursorMoved { position, .. } => {
                            self.clicks.moved(position.x, position.y);
                            self.pointer = Some((position.x, position.y));
                            if let Some(app) = &self.playing {
                                let edge = (!app.is_fullscreen() && !app.is_maximized())
                                    .then(|| {
                                        resize_edge((position.x, position.y), app.window_pixels())
                                    })
                                    .flatten();
                                let icon = resize_cursor(edge);
                                if self.last_cursor != Some(icon) {
                                    self.last_cursor = Some(icon);
                                    app.set_cursor_icon(icon);
                                }
                            }
                            self.sync_game_chrome();
                        }
                        WindowEvent::CursorLeft { .. } => {
                            self.pointer = None;
                            self.sync_game_chrome();
                        }
                        WindowEvent::Resized(_) => {
                            if let Some(app) = &mut self.playing {
                                let _ = app.on_window(event);
                                self.view.maximized_changed(app.is_maximized());
                            }
                            self.sync_game_chrome();
                            return;
                        }
                        WindowEvent::MouseInput {
                            state: ElementState::Pressed,
                            button: MouseButton::Left,
                            ..
                        } => {
                            if let Some(at) = self.pointer {
                                let (full, max, size) =
                                    self.playing.as_ref().map_or((true, false, (0, 0)), |a| {
                                        (a.is_fullscreen(), a.is_maximized(), a.window_pixels())
                                    });
                                if !full {
                                    if !max && let Some(dir) = resize_edge(at, size) {
                                        if let Some(app) = &self.playing {
                                            app.drag_resize_window(dir);
                                        }
                                        return;
                                    }
                                    if self.chrome.visible && at.1 <= f64::from(CHROME_BAR_H) + 4.0
                                    {
                                        match chrome_button_at(at, size.0) {
                                            Some(0) => {
                                                self.pointer = None;
                                                self.sync_game_chrome();
                                                if let Some(app) = &self.playing {
                                                    app.minimize();
                                                }
                                            }
                                            Some(1) => {
                                                if let Some(app) = &self.playing {
                                                    let m = app.toggle_maximize();
                                                    self.view.maximized_changed(m);
                                                }
                                                self.sync_game_chrome();
                                            }
                                            Some(2) => {
                                                self.game_ended();
                                                events.exit();
                                            }
                                            _ => {
                                                if self.clicks.pressed(Instant::now()) {
                                                    if let Some(app) = &self.playing {
                                                        let m = app.toggle_maximize();
                                                        self.view.maximized_changed(m);
                                                    }
                                                    self.sync_game_chrome();
                                                } else if let Some(app) = &self.playing {
                                                    app.drag_window();
                                                }
                                            }
                                        }
                                        return;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }

                // The window's close button ends the game, and then the app.
                let keep_going = self.playing.as_mut().is_some_and(|app| app.on_window(event));
                if !keep_going {
                    self.game_ended();
                    events.exit();
                } else if csd {
                    // Refresh chrome state if a hotkey toggled fullscreen or opened the host menu.
                    self.sync_game_chrome();
                }
                return;
            }
            match event {
                WindowEvent::CloseRequested => {
                    let flow = self.view.close();
                    self.flow(events, flow);
                }
                WindowEvent::Resized(size) => {
                    if let Some(video) = &self.video {
                        video.resize(size.width, size.height);
                        self.view.maximized_changed(video.is_maximized());
                        let metrics = video.display_metrics();
                        self.touch.set_scale(metrics.scale);
                        self.menu_touch.set_scale(metrics.scale);
                        self.view.display_metrics(metrics);
                    }
                }
                WindowEvent::ThemeChanged(theme) => {
                    let mut metrics = self
                        .video
                        .as_ref()
                        .map_or_else(super::DisplayMetrics::default, Video::display_metrics);
                    metrics.dark_mode = Some(theme == winit::window::Theme::Dark);
                    self.view.display_metrics(metrics);
                }
                WindowEvent::RedrawRequested => self.draw(true),
                WindowEvent::ModifiersChanged(new) => self.modifiers = new.state(),
                WindowEvent::Focused(false) => {
                    self.keys_held = 0;
                    if self.mouse_touch_down {
                        self.mouse_touch_down = false;
                        let at = self.pointer.unwrap_or((0.0, 0.0));
                        self.handle_view_touch(events, TouchPhase::Cancelled, MOUSE_TOUCH_ID, at);
                    }
                }
                WindowEvent::KeyboardInput { event, .. } => {
                    if let PhysicalKey::Code(key) = event.physical_key {
                        let down = event.state == ElementState::Pressed;
                        self.key(events, (key, event.text.as_deref()), down, event.repeat);
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.clicks.moved(position.x, position.y);
                    let at = (position.x, position.y);
                    self.pointer = Some(at);
                    if self.mouse_touch_down {
                        self.handle_view_touch(events, TouchPhase::Moved, MOUSE_TOUCH_ID, at);
                        return;
                    }
                    if self.dragging {
                        let _ = self.view.drag(super::DragPhase::Move, at);
                        return;
                    }
                    if self.view.custom_decorations()
                        && let Some(video) = &self.video
                    {
                        let edge = (!self.fullscreen && !video.is_maximized())
                            .then(|| resize_edge(at, video.window_pixels()))
                            .flatten();
                        let icon = resize_cursor(edge);
                        if self.last_cursor != Some(icon) {
                            self.last_cursor = Some(icon);
                            video.set_cursor_icon(icon);
                        }
                        if edge.is_none() {
                            let _ = self.view.hover(Some(at));
                        }
                    } else {
                        let _ = self.view.hover(Some(at));
                    }
                }
                WindowEvent::CursorLeft { .. } => {
                    let _ = self.view.hover(None);
                    if self.mouse_touch_down {
                        self.mouse_touch_down = false;
                        let at = self.pointer.unwrap_or((0.0, 0.0));
                        self.handle_view_touch(events, TouchPhase::Cancelled, MOUSE_TOUCH_ID, at);
                    } else if self.dragging {
                        if let Some(at) = self.pointer {
                            let _ = self.view.drag(super::DragPhase::End, at);
                        }
                        self.dragging = false;
                    }
                    self.pointer = None;
                }
                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    button: MouseButton::Left,
                    ..
                } => {
                    if self.mouse_touch_down {
                        self.mouse_touch_down = false;
                        let at = self.pointer.unwrap_or((0.0, 0.0));
                        self.handle_view_touch(events, TouchPhase::Ended, MOUSE_TOUCH_ID, at);
                    } else if self.dragging {
                        if let Some(at) = self.pointer {
                            let _ = self.view.drag(super::DragPhase::End, at);
                        }
                        self.dragging = false;
                    }
                }
                WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } => {
                    self.view.input_source(InputSource::MouseKeyboard);
                    let Some(at) = self.pointer else { return };
                    if button == MouseButton::Left
                        && self.view.custom_decorations()
                        && let Some(video) = &self.video
                        && !self.fullscreen
                        && !video.is_maximized()
                        && let Some(dir) = resize_edge(at, video.window_pixels())
                    {
                        video.drag_resize_window(dir);
                        return;
                    }
                    if button == MouseButton::Left && super::mouse_as_touch() {
                        self.mouse_touch_down = true;
                        self.handle_view_touch(events, TouchPhase::Started, MOUSE_TOUCH_ID, at);
                        return;
                    }
                    if button == MouseButton::Left && self.view.drag(super::DragPhase::Start, at) {
                        self.dragging = true;
                        return;
                    }
                    let how = match button {
                        MouseButton::Left => {
                            if self.clicks.pressed(Instant::now()) {
                                Point::DoubleClick
                            } else {
                                Point::Click
                            }
                        }
                        MouseButton::Right => Point::RightClick,
                        _ => return,
                    };
                    let flow = self.view.point(at, how);
                    self.flow(events, flow);
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let by = match delta {
                        MouseScrollDelta::LineDelta(_, lines) => -f64::from(lines) * 48.0,
                        MouseScrollDelta::PixelDelta(at) => -at.y,
                    };
                    let flow = self.view.scroll(by);
                    self.flow(events, flow);
                }
                WindowEvent::Touch(touch) => {
                    self.handle_view_touch(
                        events,
                        touch.phase,
                        touch.id,
                        (touch.location.x, touch.location.y),
                    );
                }
                _ => {}
            }
        }

        fn about_to_wait(&mut self, events: &ActiveEventLoop) {
            if let Some(app) = &mut self.playing {
                match app.turn() {
                    Turn::End => self.game_ended(),
                    Turn::Until(next) => {
                        self.game_menu();
                        self.sync_game_bar();
                        let bar_next = self.view.game_bar().and_then(|bar| bar.next());
                        // The view's menu looks at the gamepads and animations as the view does.
                        let pads = self.playing.as_ref().map_or(&self.pads, App::gamepads);
                        let pads = if self.menu.open && pads.connected_any() {
                            Some(Instant::now() + PAD_TURN)
                        } else if self.menu.open && pads.any() {
                            Some(Instant::now() + super::PAD_HOTPLUG)
                        } else {
                            None
                        };
                        let menu_anim = self
                            .menu
                            .open
                            .then(|| self.view.game_menu().and_then(|m| m.next()))
                            .flatten();
                        let next = [Some(next), pads, menu_anim, bar_next]
                            .into_iter()
                            .flatten()
                            .min()
                            .unwrap_or(next);
                        events.set_control_flow(ControlFlow::WaitUntil(next));
                        return;
                    }
                    Turn::NoWindow => return,
                }
            }
            self.read_pads(events);
            if self.view.next().is_some_and(|at| Instant::now() >= at) {
                let flow = self.view.woken();
                self.flow(events, flow);
                if self.playing.is_some() {
                    return;
                }
            }
            self.draw(false);
            // Poll at 60 Hz only when a gamepad is actually connected; otherwise check at 2 Hz
            // for hot-plug on desktop/iOS, or sleep indefinitely when no pad subsystem exists.
            let pads = if self.pads.connected_any() {
                Some(Instant::now() + PAD_TURN)
            } else if self.pads.any() {
                Some(Instant::now() + super::PAD_HOTPLUG)
            } else {
                None
            };
            let next = [pads, self.view.next()].into_iter().flatten().min();
            events.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_direction_repeats_after_a_while_and_other_buttons_do_not() {
        let mut held = Held::default();
        let start = Instant::now();
        let down = Button::Down.bit();
        let south = Button::South.bit();
        assert_eq!(held.update(down, start), vec![Button::Down]);
        assert!(held.update(down, start + Duration::from_millis(100)).is_empty());
        assert_eq!(held.update(down, start + DELAY), vec![Button::Down]);
        assert!(held.update(down, start + DELAY + Duration::from_millis(10)).is_empty());
        assert_eq!(held.update(down, start + DELAY + INTERVAL), vec![Button::Down]);
        assert!(held.update(0, start + DELAY * 2).is_empty());
        assert_eq!(held.update(south, start + DELAY * 3), vec![Button::South]);
        assert!(held.update(south, start + DELAY * 5).is_empty());
    }

    #[test]
    fn the_buttons_that_ended_a_game_press_nothing() {
        let (start, mut held) = (Instant::now(), Held::default());
        let at = |ms| start + Duration::from_millis(ms);
        let (select, both) = (Button::Select.bit(), Button::Select.bit() | Button::Start.bit());
        held.rest(start);
        // They are read only a moment later, let go one after the other, and held for long.
        assert!(held.update(0, at(1)).is_empty());
        assert!(held.update(both, at(20)).is_empty());
        assert!(held.update(both | Button::Down.bit(), at(1500)).is_empty());
        assert!(held.update(select, at(1600)).is_empty());
        assert!(held.update(0, at(1700)).is_empty());
        assert_eq!(held.update(Button::Start.bit(), at(1800)), vec![Button::Start]);
    }

    #[test]
    fn a_touch_that_moves_scrolls_and_one_that_does_not_is_a_tap() {
        let mut touch = Touch::default();
        touch.down((100.0, 100.0));
        assert!(matches!(touch.moved((100.0, 110.0)), Touched::Nothing));
        assert!(matches!(touch.up((101.0, 110.0)), Touched::Tap(_)));
        touch.down((100.0, 300.0));
        assert!(matches!(touch.moved((100.0, 250.0)), Touched::Scroll(by) if by == 50.0));
        assert!(matches!(touch.moved((100.0, 240.0)), Touched::Scroll(by) if by == 10.0));
        assert!(matches!(touch.up((100.0, 240.0)), Touched::ScrollEnd));
        touch.down((200.0, 300.0));
        assert!(
            matches!(touch.moved((150.0, 302.0)), Touched::ScrollX(orig, by) if orig == (200.0, 300.0) && by == 50.0)
        );
        assert!(touch.cancel());
    }

    #[test]
    fn mouse_as_touch_and_initial_window_size_round_trip() {
        set_mouse_as_touch(true);
        assert!(mouse_as_touch());
        set_mouse_as_touch(false);
        assert!(!mouse_as_touch());

        set_initial_window_size(Some((412, 915)));
        assert_eq!(initial_window_size(), Some((412, 915)));
        set_initial_window_size(None);
        assert_eq!(initial_window_size(), None);
    }
}
