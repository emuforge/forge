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

use std::time::{Duration, Instant};

use forge_menu::stick_nav;
use gilrs::{Axis, Button as PadButton};

use crate::control::Control;
use crate::standalone::{App, Core, PLAYERS, PortTuning, Waker};

/// How long a button is held before it repeats, and how often it does then.
const DELAY: Duration = Duration::from_millis(400);
const INTERVAL: Duration = Duration::from_millis(90);

/// How often the gamepads are looked at while there are any.
pub(crate) const PAD_TURN: Duration = Duration::from_millis(16);

/// How far a finger moves before a touch is a drag and not a tap, in pixels.
const SLOP: f64 = 24.0;

/// Reads plain text from the OS clipboard, when available (Wayland, X11, macOS, Windows).
#[cfg(not(target_os = "android"))]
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

/// Reads plain text from the OS clipboard (unsupported on Android native shell).
#[cfg(target_os = "android")]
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

    fn bit(self) -> u16 {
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
}

impl Game {
    /// Creates a launch request with default gamepad port settings.
    #[must_use]
    pub fn new(core: Core, args: Vec<std::ffi::OsString>) -> Self {
        Self { core, args, ports: None }
    }

    /// Attaches per-port controller configuration to this launch request.
    #[must_use]
    pub fn with_ports(mut self, ports: [PortTuning; PLAYERS]) -> Self {
        self.ports = Some(ports);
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

    /// Whether it has to be drawn again.
    fn changed(&self) -> bool;

    /// Draws itself over the game: four bytes (red, green, blue and alpha) for each pixel of the
    /// window, which is `size`. They start transparent, and the game is seen through them as far
    /// as they are.
    fn draw(&mut self, rgba: &mut [u8], size: (u32, u32), game: &dyn Control);

    /// A button was pressed, or repeats.
    fn press(&mut self, button: Button, game: &mut dyn Control) -> MenuFlow;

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
    /// is `size`.
    fn draw(&mut self, rgba: &mut [u8], size: (u32, u32));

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

    /// What the folder picker gave, or `None` when nothing was picked.
    fn picked_folder(&mut self, folder: Option<PickedFolder>) {
        let _ = folder;
    }

    /// **Its own menu over its games,** if it has one. Then the core's menu is never shown.
    fn game_menu(&mut self) -> Option<&mut dyn GameMenu> {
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
}

/// Which buttons are held, and when they repeat.
#[derive(Default)]
pub(crate) struct Held {
    held: u16,
    since: Option<Instant>,
    repeated: Option<Instant>,
}

impl Held {
    /// What was pressed or repeats, from what is held now.
    pub(crate) fn update(&mut self, now_held: u16, now: Instant) -> Vec<Button> {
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
#[derive(Default)]
pub(crate) struct MenuHost {
    /// Whether it is open.
    pub(crate) open: bool,
    /// The size that it was last drawn at.
    drawn: (u32, u32),
    pixels: Vec<u8>,
    held: Held,
}

impl MenuHost {
    /// Follows the game's app, which opens and closes the menu with its keys, and says whether
    /// it is open. `held` is what the gamepads hold now ([`pad_held`]), which is no press when
    /// it opens.
    pub(crate) fn follow(&mut self, app: &mut App, menu: &mut dyn GameMenu, held: u16) -> bool {
        if !app.host_menu_open() {
            self.open = false;
            return false;
        }
        if !self.open {
            self.open = true;
            self.drawn = (0, 0);
            menu.open(app);
            let _ = self.held.update(held, Instant::now());
        }
        true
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
        self.pixels.clear();
        self.pixels.resize(size.0 as usize * size.1 as usize * 4, 0);
        menu.draw(&mut self.pixels, size, app);
        app.show_host_menu(&self.pixels, size);
    }
}

/// What a gamepad holds, as [`Button`]s' bits, by position.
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
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn trigger_pressure(
    pad: &(impl crate::basics::PadRead + ?Sized),
    button: PadButton,
) -> f32 {
    let p = pad.pressure(button);
    if p == 0.0 && pad.is_pressed(button) { 1.0 } else { p.clamp(0.0, 1.0) }
}

/// A touch that may become a drag.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Default)]
pub(crate) struct Touch {
    down: Option<(f64, f64)>,
    last: f64,
    dragged: bool,
}

/// What a touch did.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) enum Touched {
    Nothing,
    Scroll(f64),
    Tap((f64, f64)),
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl Touch {
    pub(crate) fn down(&mut self, at: (f64, f64)) {
        *self = Self { down: Some(at), last: at.1, dragged: false };
    }

    pub(crate) fn moved(&mut self, at: (f64, f64)) -> Touched {
        let Some(down) = self.down else { return Touched::Nothing };
        if !self.dragged && ((at.0 - down.0).hypot(at.1 - down.1)) < SLOP {
            return Touched::Nothing;
        }
        self.dragged = true;
        let by = self.last - at.1;
        self.last = at.1;
        Touched::Scroll(by)
    }

    pub(crate) fn up(&mut self, at: (f64, f64)) -> Touched {
        let touched = match self.moved(at) {
            Touched::Scroll(by) if by != 0.0 => Touched::Scroll(by),
            _ if self.dragged => Touched::Nothing,
            _ => Touched::Tap(at),
        };
        self.down = None;
        touched
    }
}

#[cfg(not(target_os = "android"))]
pub use desktop::run;

#[cfg(not(target_os = "android"))]
mod desktop {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use gilrs::{Axis, Gilrs};
    use winit::application::ApplicationHandler;
    use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
    use winit::window::WindowId;

    use super::{
        Button, Ended, Flow, Held, InputSource, MenuFlow, MenuHost, PAD_TURN, PadButton,
        PadSnapshot, Point, View, WindowCommand, pad_held,
    };
    use crate::basics::{self, Action, Clicks};
    use crate::standalone::pads::{Gamepads, PadEvent};
    use crate::standalone::{App, Controls, MenuBy, Source, Turn, Waker, open_for};
    use crate::video::Video;

    /// **Shows a view in a window of its own** until it leaves or the window is closed. It opens
    /// in fullscreen when `fullscreen` says so; F11, Alt with Enter or a double click on nothing
    /// that the view takes change it.
    ///
    /// # Errors
    /// There is no display, or no window could be opened.
    pub fn run(title: &str, fullscreen: bool, view: &mut dyn View) -> Result<(), String> {
        let events = EventLoop::new().map_err(|e| format!("there is no display: {e}"))?;
        let game_proxy = events.create_proxy();
        let proxy = std::sync::Mutex::new(events.create_proxy());
        let (waker, pending) = Waker::once(move || {
            let proxy = proxy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = proxy.send_event(());
        });
        view.shown(waker);
        let gilrs = basics::gamepads_allowed()
            .then(|| Gilrs::new().map_err(|e| log::warn!(target: "app", "no gamepads: {e}")).ok())
            .flatten();
        let mut shell = Shell {
            title: title.to_owned(),
            fullscreen,
            view,
            video: None,
            drawn: (0, 0),
            pads: Gamepads::new(gilrs),
            pad_held: 0,
            keys_held: 0,
            held: Held::default(),
            clicks: Clicks::default(),
            pointer: None,
            modifiers: ModifiersState::empty(),
            pending,
            proxy: game_proxy,
            playing: None,
            woken_meanwhile: false,
            failed: None,
            menu: MenuHost::default(),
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
        pads: Gamepads,
        pad_held: u16,
        keys_held: u16,
        held: Held,
        clicks: Clicks,
        pointer: Option<(f64, f64)>,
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
    }

    impl Shell<'_> {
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
            // There is no picker of the system's here.
            if self.view.pick_folder() {
                self.view.picked_folder(None);
            }
            if let Some(game) = self.view.game() {
                self.play(game);
            }
        }

        /// Plays a game that the view chose, in its window.
        fn play(&mut self, game: super::Game) {
            let proxy = std::sync::Mutex::new(self.proxy.clone());
            let waker = Waker::once(move || {
                let proxy = proxy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = proxy.send_event(());
            });
            let Some(video) = self.video.take() else { return };
            let menu_by = if self.view.game_menu().is_some() { MenuBy::Host } else { MenuBy::Core };
            match open_for(game.core, game.args, waker, menu_by) {
                Ok(mut app) => {
                    if let Some(ports) = game.ports {
                        app.set_ports(ports);
                    }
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
            let capturing = menu.capturing_input();
            let wants_pads = menu.wants_pads();
            let mut captured_pad: Option<&'static str> = None;
            while let Some((_, event)) = self.pads.next_event() {
                if capturing
                    && captured_pad.is_none()
                    && let PadEvent::Pressed(button) = event
                {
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
            let was_open = self.menu.open;
            if !self.menu.follow(app, menu, held) {
                return;
            }
            if wants_pads {
                let mut snaps = Vec::new();
                if let Some(gilrs) = &self.pads.gilrs {
                    for (_, pad) in gilrs.gamepads() {
                        snaps.push(PadSnapshot {
                            name: pad.name().to_owned(),
                            buttons: super::pad_digital_buttons(&pad),
                            sticks: [
                                pad.value(Axis::LeftStickX),
                                pad.value(Axis::LeftStickY),
                                pad.value(Axis::RightStickX),
                                pad.value(Axis::RightStickY),
                            ],
                            triggers: [
                                super::trigger_pressure(&pad, PadButton::LeftTrigger2),
                                super::trigger_pressure(&pad, PadButton::RightTrigger2),
                            ],
                        });
                    }
                }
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
                    self.pointer = Some((position.x, position.y));
                    MenuFlow::Stay
                }
                WindowEvent::CursorLeft { .. } => {
                    self.pointer = None;
                    MenuFlow::Stay
                }
                WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } => {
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
                        (Some(at), MouseButton::Right) => menu.point(at, Point::RightClick, app),
                        _ => MenuFlow::Stay,
                    }
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let by = match delta {
                        MouseScrollDelta::LineDelta(_, lines) => -f64::from(lines) * 48.0,
                        MouseScrollDelta::PixelDelta(at) => -at.y,
                    };
                    menu.scroll(by, app)
                }
                other => {
                    app.on_window(other);
                    MenuFlow::Stay
                }
            };
            self.menu.flow(app, flow);
            self.game_menu();
        }

        /// The game ended: the window is the view's again.
        fn game_ended(&mut self) {
            self.menu.open = false;
            let Some(app) = self.playing.take() else { return };
            let (video, stopped) = app.give_back();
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
            // What is held when the game ends is no press: A that quit the game plays nothing.
            while self.pads.next_event().is_some() {}
            let mut held = 0;
            let before = self.pad_held;
            self.pads.each(|_, pad| held |= pad_held(pad, before));
            self.pad_held = held;
            let _ = self.held.update(held, Instant::now());
            self.keys_held = 0;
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
            let pixels = video.map_pixels(size);
            self.view.draw(pixels, size);
            video.upload_pixels();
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
                if let Some(gilrs) = &self.pads.gilrs {
                    for (_, pad) in gilrs.gamepads() {
                        snaps.push(PadSnapshot {
                            name: pad.name().to_owned(),
                            buttons: super::pad_digital_buttons(&pad),
                            sticks: [
                                pad.value(Axis::LeftStickX),
                                pad.value(Axis::LeftStickY),
                                pad.value(Axis::RightStickX),
                                pad.value(Axis::RightStickY),
                            ],
                            triggers: [
                                super::trigger_pressure(&pad, PadButton::LeftTrigger2),
                                super::trigger_pressure(&pad, PadButton::RightTrigger2),
                            ],
                        });
                    }
                }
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
                    self.woken_meanwhile = true;
                }
                return;
            }
            self.pending.store(false, Ordering::Release);
            let flow = self.view.woken();
            self.flow(events, flow);
        }

        fn resumed(&mut self, events: &ActiveEventLoop) {
            if self.video.is_some() {
                return;
            }
            let decorated = !self.view.custom_decorations();
            match Video::new_decorated(events, &self.title, (1, 1), self.fullscreen, decorated) {
                Ok(video) => {
                    video.set_vsync(true);
                    self.view.maximized_changed(video.is_maximized());
                    self.video = Some(video);
                    self.draw(true);
                }
                Err(e) => {
                    self.failed = Some(format!("cannot open a window: {e}"));
                    events.exit();
                }
            }
        }

        fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            if let Some(app) = &mut self.playing {
                if app.host_menu_open() {
                    return self.menu_event(events, event);
                }
                // The window's close button ends the game, and then the app.
                if !app.on_window(event) {
                    self.game_ended();
                    events.exit();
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
                    }
                }
                WindowEvent::RedrawRequested => self.draw(true),
                WindowEvent::ModifiersChanged(new) => self.modifiers = new.state(),
                WindowEvent::Focused(false) => self.keys_held = 0,
                WindowEvent::KeyboardInput { event, .. } => {
                    if let PhysicalKey::Code(key) = event.physical_key {
                        let down = event.state == ElementState::Pressed;
                        self.key(events, (key, event.text.as_deref()), down, event.repeat);
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.clicks.moved(position.x, position.y);
                    self.pointer = Some((position.x, position.y));
                    if self.view.custom_decorations()
                        && let Some(video) = &self.video
                    {
                        let edge = (!self.fullscreen && !video.is_maximized())
                            .then(|| resize_edge((position.x, position.y), video.window_pixels()))
                            .flatten();
                        video.set_cursor_icon(resize_cursor(edge));
                    }
                }
                WindowEvent::CursorLeft { .. } => self.pointer = None,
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
                _ => {}
            }
        }

        fn about_to_wait(&mut self, events: &ActiveEventLoop) {
            if let Some(app) = &mut self.playing {
                match app.turn() {
                    Turn::End => self.game_ended(),
                    Turn::Until(next) => {
                        self.game_menu();
                        // The view's menu looks at the gamepads as the view does.
                        let pads =
                            (self.menu.open && self.pads.any()).then(|| Instant::now() + PAD_TURN);
                        let next = pads.map_or(next, |pads| pads.min(next));
                        events.set_control_flow(ControlFlow::WaitUntil(next));
                        return;
                    }
                    Turn::NoWindow => return,
                }
            }
            self.read_pads(events);
            self.draw(false);
            // Gamepads are only read, so they are looked at while there are any.
            let pads = self.pads.any().then(|| Instant::now() + PAD_TURN);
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
    fn a_touch_that_moves_scrolls_and_one_that_does_not_is_a_tap() {
        let mut touch = Touch::default();
        touch.down((100.0, 100.0));
        assert!(matches!(touch.moved((100.0, 110.0)), Touched::Nothing));
        assert!(matches!(touch.up((101.0, 110.0)), Touched::Tap(_)));
        touch.down((100.0, 300.0));
        assert!(matches!(touch.moved((100.0, 250.0)), Touched::Scroll(by) if by == 50.0));
        assert!(matches!(touch.moved((100.0, 240.0)), Touched::Scroll(by) if by == 10.0));
        assert!(matches!(touch.up((100.0, 240.0)), Touched::Nothing));
    }
}
