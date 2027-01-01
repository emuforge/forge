//! The standalone mode: a window, sound, gamepads, the menu and a command line around any stepped
//! console. An emulator describes itself ([`Emulator`]), gives a [`Console`], and calls [`main`].
//! **It writes no app of its own.**
//!
//! Everything but the sound device's callback is on one thread. It wakes once a frame, at the
//! console's own rate. While the menu is open, it does so only to look at gamepads, and draws
//! only what has changed.
//!
//! A console can also have the mouse ([`Console::set_pointer`]) and more keys
//! ([`Console::keys`]), for devices that are not its controller, and sticks
//! ([`Console::axes`]), rumble ([`Console::rumble`]), a reset button ([`Console::reset`]),
//! controllers that are plugged in and out ([`Console::plug`]) and the player's own saves for
//! each port ([`Start::card`]). What they are is the console's to say. **One that has none of
//! them does no work for them in a frame.**
//!
//! A console with discs calls [`main_with_discs`], which opens them. One whose games are too
//! large to read, such as a DVD's images, calls [`main_with_paths`] and opens them itself.
//!
//! **A console that runs by itself** ([`Pace::Own`]), on threads of its own as a console with a
//! dynamic recompiler or a high-level kernel does, is not stepped: [`Console::step`] only gives
//! it what is held, and the app wakes when it has a new picture ([`Start::waker`]), shows that,
//! and draws nothing when nothing is new. Its sound comes from its own threads too
//! ([`Console::sound_feed`]), and the menu stops it ([`Console::run`]). Its buttons can say how
//! far they are pressed ([`Console::analog`]), and its controllers can have two motors
//! ([`Console::motors`]). Its savestates can keep large files beside them, once
//! ([`Console::save_into`]), and it has a folder of its own ([`Start::folder`]).
//!
//! When the program ends, its status is 0, 1 when the game did not start, 2 when the command
//! line is wrong, or 3 when the game stopped with an error ([`Console::step`]). With `--frames`,
//! such a stop ends it at once.
//!
//! A setting whose values are only known when the program runs, such as the names of the
//! machine's GPUs, has them in a list that `main` makes and leaks once (`Box::leak`), with the
//! [`Emulator`] that names it. A value that is kept is kept by its name, so a list that changes
//! later does not choose another one.

// The keyboard, the mouse and the standalone menu are unused on Android / WebAssembly.
#![cfg_attr(any(target_os = "android", target_family = "wasm"), allow(dead_code))]

#[cfg(target_os = "android")]
mod android;
#[cfg(not(target_family = "wasm"))]
mod args;
mod controls;
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
mod core_mode;
mod mouse;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod pads;
#[cfg(not(target_family = "wasm"))]
mod played;
#[cfg(not(target_family = "wasm"))]
mod rumble;
pub mod session;
pub(crate) mod settings;
mod start;

use std::path::Path;
#[cfg(not(target_family = "wasm"))]
use std::path::PathBuf;
#[cfg(not(target_os = "android"))]
use std::process::ExitCode;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
use std::sync::{Mutex, PoisonError};
#[cfg(not(target_family = "wasm"))]
use std::time::{Duration, Instant};

use forge_disc::Disc;
#[cfg(not(target_family = "wasm"))]
use forge_menu::{Menu, Navigator, Outcome, Press};
#[cfg(not(target_family = "wasm"))]
use gilrs::Gilrs;
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
use winit::application::ApplicationHandler;
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
use winit::event::{ElementState, MouseButton, WindowEvent};
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
use winit::keyboard::PhysicalKey;
#[cfg(not(target_family = "wasm"))]
use winit::keyboard::{KeyCode, ModifiersState};
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
use winit::window::WindowId;

#[cfg(not(target_family = "wasm"))]
use crate::audio::Audio;
#[cfg(not(target_family = "wasm"))]
use crate::basics::{self, Action, Clicks, Line, PadRead, Rate};
#[cfg(unix)]
use crate::control::{self, Server};
#[cfg(not(target_family = "wasm"))]
use crate::control::{Control, Event, Target};
#[cfg(not(target_family = "wasm"))]
use crate::files;
#[cfg(not(target_family = "wasm"))]
use crate::hotkeys::{HotkeyTracker, Hotkeys};
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
use crate::logger;
#[cfg(not(target_family = "wasm"))]
use crate::overlay::{Change, Overlay};
use crate::screen::Screen;
#[cfg(not(target_family = "wasm"))]
use crate::video::Video;
#[cfg(not(target_family = "wasm"))]
use args::{Command, Games, Options};
#[cfg(not(target_family = "wasm"))]
use controls::CHOOSE;
#[cfg(not(target_family = "wasm"))]
use mouse::Mouse;
#[cfg(not(target_family = "wasm"))]
use pads::{Gamepads, PadEvent, PadId};
#[cfg(not(target_family = "wasm"))]
use rumble::Rumble;
#[cfg(not(target_family = "wasm"))]
use session::{NotOn, ResetHow, Session};
use settings::Settings;
#[cfg(not(target_family = "wasm"))]
use settings::{FULLSCREEN, INTEGER, QUIT, RESET, SHAPE, SHOW_FPS, VOLUME, VSYNC};

#[cfg(not(target_family = "wasm"))]
pub use crate::audio::{SoundFeed, SoundSink};
pub use crate::screen::ScreenHost;
#[cfg(target_os = "android")]
pub use android::{
    Activity, AndroidApp, Ended, Opened, documents, main as android_main,
    main_with_discs as android_main_with_discs, main_with_paths as android_main_with_paths,
    room_camera,
};
pub use controls::{Axis, Button, DEAD_ZONE, without_dead_zone, without_dead_zone_and_range};
pub use controls::{Controls, Source};
pub use forge_menu::{Files, Values};
pub use mouse::Pointer;
pub use settings::{MOST_FILES, Setting, find_files};
pub use start::{CompanionFiles, Start};

/// Placeholder sound feed on WebAssembly, where consoles are stepped and return sound per frame.
#[cfg(target_family = "wasm")]
#[derive(Clone, Debug)]
pub struct SoundFeed(());

#[cfg(target_family = "wasm")]
impl SoundFeed {
    /// Discards samples pushed from a live core's thread (unused on WebAssembly).
    pub fn push(&self, _samples: &[i16]) {}

    /// Always zero on WebAssembly.
    #[must_use]
    pub fn queued(&self) -> usize {
        0
    }
}

/// The most players that can have a gamepad.
pub const PLAYERS: usize = 4;

/// The most axes that a console's controller can have.
pub const AXES: usize = 4;

/// The most buttons that can say how far they are pressed ([`Console::analog`]).
pub const ANALOG: usize = 16;

/// Per-port physical gamepad assignment, analog tuning, and rumble configuration passed from
/// a front end into [`crate::shell::Game`].
#[derive(Clone, Debug, PartialEq)]
pub struct PortTuning {
    /// Whether this controller port is enabled/connected.
    pub connected: bool,
    /// Optional physical gamepad name to prefer on this port (`None` = auto-assign).
    pub device_name: Option<String>,
    /// Circular stick deadzone (`0.0..=0.5`, default `0.15`).
    pub deadzone: f32,
    /// Outer stick range scaling (`0.5..=1.5`, default `1.0`).
    pub range: f32,
    /// Whether rumble is enabled for this port.
    pub rumble: bool,
    /// Rumble motor gain multiplier (`0.0..=1.0`, default `1.0`).
    pub rumble_strength: f32,
}

impl Default for PortTuning {
    fn default() -> Self {
        Self {
            connected: true,
            device_name: None,
            deadzone: DEAD_ZONE,
            range: 1.0,
            rumble: true,
            rumble_strength: 1.0,
        }
    }
}

/// What one player holds in a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Input {
    /// A bit for each of the console's buttons, in the order of [`Emulator::buttons`].
    pub buttons: u32,
    /// Each of the console's axes ([`Console::axes`]), in their order, from -32767 to 32767,
    /// with up and right above zero. Those that it does not have are 0. The console scales
    /// them to its own controller's.
    pub axes: [i16; AXES],
    /// How far each of the buttons in [`Console::analog`] is pressed, in that order, from 0 to
    /// 255. A key or a button that has only on and off gives 255. A button's bit is set too when
    /// it is pressed more than half of the way.
    pub pressure: [u8; ANALOG],
}

impl Input {
    /// What two give together: the buttons of both, the axes added, up to their ends, and the
    /// more of each pressure.
    #[must_use]
    pub fn with(self, other: Self) -> Self {
        let mut axes = self.axes;
        for (axis, other) in axes.iter_mut().zip(other.axes) {
            *axis = axis.saturating_add(other).max(-i16::MAX);
        }
        let mut pressure = self.pressure;
        for (pressure, other) in pressure.iter_mut().zip(other.pressure) {
            *pressure = (*pressure).max(other);
        }
        Self { buttons: self.buttons | other.buttons, axes, pressure }
    }

    /// Which ways of each axis are held: bit 2n for below zero, and 2n + 1 for above.
    fn ways(&self) -> u8 {
        self.axes.iter().enumerate().fold(0, |all, (n, &axis)| {
            all | u8::from(axis < 0) << (2 * n) | u8::from(axis > 0) << (2 * n + 1)
        })
    }
}

/// Turns a console on with a game. The console asks [`Start`] for the values of its settings
/// and for its saves.
///
/// It was given only the settings' values before, and `Start` is still those
/// (`|game, settings| Game::load(game, settings)` turns a console on as it did).
pub type Load = fn(game: &[u8], start: &Start) -> Result<Box<dyn Console>, String>;

/// The same with a disc. It is never read as a whole: the console asks it for sectors.
pub type LoadDisc = fn(disc: Disc, start: &Start) -> Result<Box<dyn Console>, String>;

/// The same with the path of a game that the console opens and reads itself, with the files that
/// it names beside it: a disc image of gigabytes, or one in parts.
pub type LoadPath = fn(path: &Path, start: &Start) -> Result<Box<dyn Console>, String>;

/// How a console keeps time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    /// The app runs it a frame at a time, at its [`Console::frame_rate`]. A console that is not
    /// stepped does not run.
    Steps,
    /// It runs by itself, on its own threads. [`Console::step`] only gives it what is held, and
    /// returns at once. The app wakes when it says that it has a new picture ([`Start::waker`]),
    /// and at the latest after a frame of its [`Console::frame_rate`], to read the controllers.
    /// The menu stops it with [`Console::run`]. There is no fast forward, and the FPS and
    /// `--frames` count its pictures.
    Own,
}

/// **What wakes the app** when a console that runs by itself has a new picture
/// ([`Start::waker`]). It can be called from any thread, and costs nothing when the app was
/// woken already and has not looked yet.
#[derive(Clone)]
pub struct Waker(Arc<dyn Fn() + Send + Sync>);

impl Waker {
    /// Wakes the app.
    pub fn wake(&self) {
        (self.0)();
    }

    /// Creates a [`Waker`] backed by any thread-safe callback.
    #[must_use]
    pub fn from_fn(f: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// One that wakes nobody: for a console without the app.
    #[must_use]
    pub fn none() -> Self {
        Self(Arc::new(|| {}))
    }

    /// One that sends the app's event loop one event until the app has looked.
    #[cfg(not(any(target_os = "android", target_family = "wasm")))]
    fn new(proxy: EventLoopProxy<()>) -> (Self, Arc<AtomicBool>) {
        let proxy = Mutex::new(proxy);
        Self::once(move || {
            let proxy = proxy.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = proxy.send_event(());
        })
    }

    /// One that calls `send` once until the app has looked.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn once(send: impl Fn() + Send + Sync + 'static) -> (Self, Arc<AtomicBool>) {
        let pending = Arc::new(AtomicBool::new(false));
        let sent = pending.clone();
        let wake = move || {
            if !sent.swap(true, Ordering::AcqRel) {
                send();
            }
        };
        (Self(Arc::new(wake)), pending)
    }
}

impl std::fmt::Debug for Waker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Waker")
    }
}

/// What an emulator is, as data.
#[derive(Clone, Copy)]
pub struct Emulator {
    /// Its name, in lower case. Its files are in a folder with this name.
    pub name: &'static str,
    /// Its version: `env!("CARGO_PKG_VERSION")`.
    pub version: &'static str,
    /// The commit of a build that was told it: `option_env!("EMUFORGE_BUILD_COMMIT")`.
    pub commit: Option<&'static str>,
    /// How the names of its games' files can end, without the dot.
    pub files: &'static [&'static str],
    /// The controller's buttons. At most 32.
    pub buttons: &'static [Button],
    /// **Whether the console has a screen of its own,** as a handheld such as the Game Boy or the
    /// Game Gear does, and is not shown on a television. The aspect is then "Console" (the shape
    /// of [`Console::square`]) until the player chooses another, and 4:3 otherwise: in the app,
    /// `--core` and the control messages alike, and libretro is given that shape.
    pub own_screen: bool,
    /// The console's own settings, which come after those that every app has. There can be any
    /// number of them: the menu scrolls.
    pub settings: &'static [Setting],
    /// What `--help` says of the keys, gamepads and whatever else is the console's own.
    pub help: &'static str,
    /// Turns a console on with a game, and these values of its settings.
    pub load: Load,
}

impl Emulator {
    /// **The picture's width for its height before a player chooses an aspect,** when dots that
    /// are as wide as they are high make it `square`: the default of the setting "aspect", which
    /// is the console's own shape for a console with a screen of its own
    /// ([`Emulator::own_screen`]) and 4:3 for others. A host without the app's settings, such as
    /// libretro's front end, shows the picture in this shape.
    #[must_use]
    pub fn first_shape(&self, square: f64) -> f64 {
        self.first_shape_for(square, None)
    }

    /// Like [`Emulator::first_shape`], honoring a console-requested aspect override (`preferred`).
    #[must_use]
    pub fn first_shape_for(&self, square: f64, preferred: Option<f64>) -> f64 {
        Settings(settings::defaults(self)).shape_for(square, preferred).unwrap_or(square)
    }
}

/// **A region of a console's memory** ([`Console::memory`]), for tools and scripts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    /// Its name, in lower case, such as `ram`.
    pub name: &'static str,
    /// How many bytes it has.
    pub size: u64,
    /// What it is, for a person.
    pub about: &'static str,
}

/// A console that is on. It is a stepped core with a thin wrapper.
///
/// **A console implements [`Console::step`], [`Console::draw`] and [`Console::save`]**, which
/// can fail. `run_frame`, `picture` and `save_state` are the older forms of them, which cannot,
/// and are only for the apps that were written before. Each new one calls its older one unless
/// it is implemented, and an older one that is not implemented either stops the program at its
/// first call, with a message that names what is missing. (`draw` is first called when the
/// console is turned on.)
///
/// What is new has a default that is nothing: axes, rumble, a reset button, plugs and the
/// player's own saves for each port. A console that has none of them gets no calls for them in
/// a frame.
pub trait Console {
    /// The data of the game that its id is made from: all of it, without what a dumper added. For
    /// a disc, it is enough of it to tell discs apart, and the same from each kind of image.
    fn data(&self) -> Vec<u8>;

    /// Canonical game id when the console already computed it (for example, a dynamically loaded
    /// `forge-c` core). When `None`, `forge-app` computes SHA-1 over [`Console::data`].
    fn game_id(&self) -> Option<String> {
        None
    }

    /// What the menu says about the game: a name of at most six letters, and what it is.
    fn about(&self) -> (&'static str, String);

    /// Runs for one frame, with what each player holds.
    ///
    /// # Errors
    /// Why the console cannot go on, in words for the player. The app says so, opens the menu,
    /// and runs no more frames, saves no state and lets no gamepad rumble, until a state is
    /// loaded or the game is reset.
    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        // The older consoles have at most 16 buttons.
        self.run_frame(input.map(|input| input.buttons as u16));
        Ok(())
    }

    /// The older form of [`Console::step`]: `held` has a bit for each of the buttons, for each
    /// player.
    fn run_frame(&mut self, _held: [u16; PLAYERS]) {
        missing("step", "run_frame");
    }

    /// Whether the mouse is a device now. Then two quick clicks are not a double click, in the
    /// menu either.
    fn uses_mouse(&self) -> bool {
        false
    }

    /// What the mouse does in the frames that are run next. It comes before them.
    fn set_pointer(&mut self, _pointer: Pointer) {}

    /// More keys that devices have: at most 128, by the names that the file of controls has for
    /// them. The menu does not change them, and a key can be a button of the controller too.
    fn keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// Which of those keys are held, with the first one in bit 0. It comes before the frames
    /// that are run with them, if there are any keys.
    fn set_keys(&mut self, _held: u128) {}

    /// The axes of the controller, such as those of a stick: at most [`AXES`]. They are mapped
    /// like its buttons, and their values are in [`Input::axes`]. It is asked when the console
    /// is turned on.
    fn axes(&self) -> &'static [Axis] {
        &[]
    }

    /// **How it keeps time:** a frame at a time, or by itself. It is asked when the console is
    /// turned on.
    fn pace(&self) -> Pace {
        Pace::Steps
    }

    /// **Whether the console is still preparing to start the game** (for example, opening the
    /// graphics device or pre-caching shaders) rather than showing gameplay frames.
    ///
    /// While `true`, pictures written by [`Console::present`] are still shown in the window so the
    /// player sees live startup progress, but they are not counted toward `--frames`, FPS window
    /// titles, `--screenshot-at`, or `--play-record`.
    fn loading(&self) -> bool {
        false
    }

    /// **For a console that runs by itself:** whether it runs. It is told `false` when the menu
    /// opens and when the game stops with an error, and `true` when it goes on. A stepped console
    /// does not need it, as it is not stepped then.
    fn run(&mut self, running: bool) {
        let _ = running;
    }

    /// **For a console that runs by itself: where it pushes its sound,** from its own threads,
    /// after the app has opened the sound device, and again for each one that it opens. Its
    /// [`Console::sound`] gives nothing then. Without a device, it is never told, and its sound
    /// goes nowhere.
    fn sound_feed(&mut self, feed: SoundFeed) {
        let _ = feed;
    }

    /// **The name of the game,** for the window and the menu, when the console knows it better
    /// than the name of its file does. It is asked when the console is turned on.
    fn title(&self) -> Option<String> {
        None
    }

    /// Whether another disc can be put in while the game runs ([`Console::insert_disc`]).
    fn changes_discs(&self) -> bool {
        false
    }

    /// **Puts another disc in**, as a player does: the drive opens, the disc is changed, and the
    /// drive closes after about two seconds of the console's own time, so that the game sees it.
    /// From now on the [`Console::data`] is the new disc's.
    ///
    /// # Errors
    /// Why not, in words for the player. Nothing changed then.
    fn insert_disc(&mut self, _disc: Disc) -> Result<(), String> {
        Err("this console does not change discs".into())
    }

    /// The same, for a disc by its path. A console opens it, unless it passes the path on.
    ///
    /// # Errors
    /// As [`Console::insert_disc`], or the disc cannot be read.
    fn insert_disc_at(&mut self, path: &Path) -> Result<(), String> {
        if !self.changes_discs() {
            return Err("this console does not change discs".into());
        }
        self.insert_disc(Disc::open(path)?)
    }

    /// **How the game is played,** for the menu: each control on a gamepad and what it does in
    /// this game, a line each, such as `("R2 or A", "gas")`. It is asked when the console is
    /// turned on. With none (the default), the menu has no page of them.
    fn hints(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// **The controller that the game reads now,** for a system that has several, by its name
    /// ([`crate::touch_controls::pads`]): the controls on a touch screen are its. It is asked again
    /// and again while the game runs, so a game can go from one to another. By default, the console
    /// does not say.
    fn controller(&self) -> Option<String> {
        None
    }

    /// Which of its buttons, by their places in [`Emulator::buttons`], say how far they are
    /// pressed ([`Input::pressure`], in this order): at most [`ANALOG`]. It is asked when the
    /// console is turned on.
    fn analog(&self) -> &'static [usize] {
        &[]
    }

    /// Whether its controllers can rumble. It is asked when the console is turned on. Only then
    /// is [`Console::rumble`] read, and the app has a setting that turns rumble off.
    fn rumbles(&self) -> bool {
        false
    }

    /// **The app's Rumble setting,** for a console that rumbles: whether it is on, after the console
    /// is turned on and whenever it changes. A console can follow it, as with what is plugged into
    /// its controllers. The default does nothing.
    fn set_rumble(&mut self, on: bool) {
        let _ = on;
    }

    /// How strongly a player's controller rumbles now, from 0 to 1. It is read after each frame,
    /// when the console rumbles. The app stops the gamepads while the menu is open, after an
    /// error, and when it ends.
    fn rumble(&self, _player: usize) -> f32 {
        0.0
    }

    /// How strongly a player's controller's two motors rumble now, from 0 to 1: the strong (low)
    /// one and the weak (high) one. By default, both are [`Console::rumble`].
    fn motors(&self, player: usize) -> [f32; 2] {
        let rumble = self.rumble(player);
        [rumble, rumble]
    }

    /// A player's controller is plugged in or out. Before the first frame, it is told for each
    /// player, and then for each change, and again after a state is loaded or it is turned on
    /// again. The first player is always plugged in, as the keyboard is that one's. The others are
    /// while they have a gamepad.
    fn plug(&mut self, _player: usize, _plugged: bool) {}

    /// **For a console that can be on only once at a time:** it is turned off, before it is
    /// turned on again from its game. Nothing is asked of it after this but to be dropped. By
    /// default, the new console is turned on first, and this one is dropped only when that
    /// worked.
    fn turn_off(&mut self) {}

    /// Presses the console's reset button, and says whether it has one. Then the game sees it.
    /// Without one, the menu turns the console off and on, as it does when a setting waits for a
    /// reset.
    fn reset(&mut self) -> bool {
        false
    }

    /// Puts the last picture into `rgba`, with four bytes for each dot, and gives its size.
    ///
    /// # Errors
    /// Why there is none, as for [`Console::step`].
    fn draw(&mut self, rgba: &mut Vec<u8>) -> Result<(u32, u32), String> {
        Ok(self.picture(rgba))
    }

    /// The older form of [`Console::draw`].
    fn picture(&self, _rgba: &mut Vec<u8>) -> (u32, u32) {
        missing("draw", "picture")
    }

    /// **Puts the picture of the frames that were run on the screen,** after them, or nothing
    /// there for "the same as before". A console writes its pixels once, into
    /// [`Screen::pixels`], or shares a picture that is on the GPU ([`Screen::shared`]). The
    /// default takes the picture from [`Console::draw`], and copies it there.
    ///
    /// # Errors
    /// Why there is none, as for [`Console::step`].
    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        let mut rgba = std::mem::take(screen.scratch);
        let drawn = self.draw(&mut rgba);
        let shown = drawn.and_then(|(width, height)| {
            let into = screen.pixels(width, height);
            if into.len() != rgba.len() {
                return Err(format!("a picture of {width} by {height} has {} bytes", rgba.len()));
            }
            into.copy_from_slice(&rgba);
            Ok(())
        });
        *screen.scratch = rgba;
        shown
    }

    /// The picture's width for its height when its dots are square. A console whose dots
    /// are drawn at half their height says so here.
    fn square(&self) -> f64;

    /// Optional display aspect ratio requested by an active console mode (such as a 16:9
    /// widescreen extra or native widescreen video mode). When `Some(ratio)`, hosts use `ratio`
    /// instead of defaulting TV consoles to 4:3, while still respecting explicit `Stretch` or
    /// `16:9` overrides.
    fn preferred_shape(&self) -> Option<f64> {
        None
    }

    /// The last frame's sound, left and right in turn.
    fn sound(&self) -> &[i16];

    /// How many samples a second has for each side. It stays the same while the console is on.
    fn sound_rate(&self) -> f64;

    /// How many frames a second has now.
    fn frame_rate(&self) -> f64;

    /// Changes one of the console's own settings, by its place in their list. It is not called
    /// for those that wait for a reset.
    fn set(&mut self, setting: usize, value: i32);

    /// Whether one of the console's own settings, by its place in their list, applies to this game
    /// and is shown in the menu. Settings that are hidden here are still kept in the settings file.
    fn shows_setting(&self, _setting: usize) -> bool {
        true
    }

    /// Its whole state.
    ///
    /// # Errors
    /// Why it cannot be saved. Nothing is written then. (An empty state is never written either.)
    fn save(&mut self) -> Result<Vec<u8>, String> {
        Ok(self.save_state())
    }

    /// The older form of [`Console::save`].
    fn save_state(&mut self) -> Vec<u8> {
        missing("save", "save_state")
    }

    /// **Its state for a slot,** whose large files, such as a hard disk's that change seldom,
    /// are kept beside it in `files`, once each, under names of the console's own: it gives the
    /// state, and the names of the files there that it needs. The app deletes those that no slot
    /// needs. By default, it is [`Console::save`], whose state has all of it.
    ///
    /// # Errors
    /// As for [`Console::save`].
    fn save_into(&mut self, files: &Path) -> Result<(Vec<u8>, Vec<String>), String> {
        let _ = files;
        Ok((self.save()?, Vec::new()))
    }

    /// Goes on from a state, whose files are in `files` when it is a slot's, or in it when it is
    /// one of [`Console::save`] (then `files` is `None`). By default, it is
    /// [`Console::load_state`].
    ///
    /// # Errors
    /// As for [`Console::load_state`].
    fn load_from(&mut self, state: &[u8], files: Option<&Path>) -> Result<(), String> {
        let _ = files;
        self.load_state(state)
    }

    /// Goes on from a state. One that cannot be used changes nothing.
    ///
    /// # Errors
    /// Why it cannot be used.
    fn load_state(&mut self, state: &[u8]) -> Result<(), String>;

    /// What has to be kept of the game when the console is off, if there is anything: its
    /// battery.
    fn battery(&self) -> Option<&[u8]>;

    /// Puts that back, and says whether it fits. It is only for a console that did not ask
    /// [`Start::battery`] for it.
    fn load_battery(&mut self, _kept: &[u8]) -> bool {
        false
    }

    /// Monotonic generation counter for [`Console::battery`], when the console tracks save
    /// writes. When `Some(gen)` is unchanged since the last persisted save, periodic save ticks
    /// skip comparing the full battery buffer.
    fn battery_generation(&self) -> Option<u64> {
        None
    }

    /// Whether this console already read and validated its own battery and port saves from
    /// `data_dir` when it was turned on (for example, a dynamically loaded `forge-c` core that
    /// runs its own inner [`Session`]). When `true`, the outer [`Session`] attaches to those
    /// save files without re-invoking [`Console::load_battery`].
    fn loads_own_saves(&self) -> bool {
        false
    }

    /// **The console's memory, by name,** for tools and scripts ([`crate::control`]): its work
    /// RAM, a cartridge's RAM and so on. By default it has none.
    fn memory(&self) -> &'static [Memory] {
        &[]
    }

    /// Reads from a region of [`Console::memory`], by its place in that list, from `at`.
    ///
    /// # Errors
    /// The region does not have so much, in words for whoever asked.
    fn read_memory(&mut self, region: usize, at: u64, into: &mut [u8]) -> Result<(), String> {
        let _ = (region, at, into);
        Err("this console has no memory to read".into())
    }

    /// Writes into a region of [`Console::memory`], by its place in that list, from `at`.
    ///
    /// # Errors
    /// The region does not have so much, or cannot be written.
    fn write_memory(&mut self, region: usize, at: u64, from: &[u8]) -> Result<(), String> {
        let _ = (region, at, from);
        Err("this console has no memory to write".into())
    }

    /// Receives an optional asynchronous binary feedback payload from a host GPU packet renderer
    /// (for example, a 1x downsampled framebuffer readback for games whose CPU reads rendered
    /// pixels back from RAM). Default: ignored.
    fn gpu_feedback(&mut self, _format: [u8; 4], _data: &[u8]) {}

    /// The player's own save for a port as it is now, if the console has one there: what a memory
    /// card or a Controller Pak keeps. It is kept for a port that the console asked
    /// [`Start::card`] for, and is part of a state, as the battery is.
    fn card(&self, _port: usize) -> Option<&[u8]> {
        None
    }

    /// Monotonic generation counter for [`Console::card`], when the console tracks memory card
    /// writes. When `Some(gen)` is unchanged since the last persisted save, periodic save ticks
    /// skip comparing the full card buffer.
    fn card_generation(&self, _port: usize) -> Option<u64> {
        None
    }

    /// Live mutable pointer to the console's primary system RAM, when contiguous in memory.
    /// Used by `forge-libretro` for `RETRO_MEMORY_SYSTEM_RAM` (enabling RetroArch cheats and
    /// RetroAchievements). Returns `None` by default.
    fn system_ram(&mut self) -> Option<&mut [u8]> {
        None
    }

    /// Whether this console supports packet-based link-cable / wireless netplay via libretro's
    /// `RETRO_ENVIRONMENT_SET_NETPACKET_INTERFACE` (e.g., GB/GBC/GBA/GG link cable or DS Wi-Fi).
    fn uses_netpacket(&self) -> bool {
        false
    }

    /// Delivers one incoming link/network packet from peer `client_id`.
    fn netpacket_receive(&mut self, _client_id: u16, _data: &[u8]) {}

    /// Drains any outgoing link/network packets `(dest_client_id, payload)` to send to peers.
    /// `dest_client_id == 0xFFFF` broadcasts to all connected peers.
    fn netpacket_poll(&mut self, _out: &mut Vec<(u16, Vec<u8>)>) {}
}

/// What a console that has neither form of a method does.
#[track_caller]
fn missing(new: &str, old: &str) -> ! {
    panic!(
        "the console implements neither Console::{new} nor the older Console::{old}: \
         implement {new}"
    )
}

/// How often the menu looks for new gamepads while there are none.
#[cfg(not(target_family = "wasm"))]
const NO_GAMEPAD: Duration = Duration::from_millis(100);

/// How long something of the host's over the game waits for the game's next picture: longer than
/// a frame of a console, and too short to be seen.
#[cfg(not(target_family = "wasm"))]
const HOST_WAIT: Duration = Duration::from_millis(30);

/// The least time between two drawings of the window for the host's pictures alone: cameras that
/// are not in step share one.
#[cfg(not(target_family = "wasm"))]
const PICTURES_EVERY: Duration = Duration::from_millis(50);

/// How often a save that changed is written, in frames.
#[cfg(not(target_family = "wasm"))]
const KEEP_EVERY: u64 = 120;
/// How many frames are run for each one shown, when they go fast.
#[cfg(not(target_family = "wasm"))]
const FAST: u32 = 4;
/// The status of a run that ended after the game stopped with an error.
#[cfg(not(target_family = "wasm"))]
const STOPPED: u8 = 3;

/// How the names of discs can end.
const DISCS: [&str; 3] = ["cue", "chd", "m3u"];

/// How an emulator's games are opened. An emulator's library says which (its `OPENS`), so that
/// a front end with several cores in it can open a game in each the way its own app does.
#[derive(Clone, Copy)]
pub enum Opens {
    /// As files that are read whole, by [`Emulator::load`] ([`main`]).
    Files,
    /// As files or discs ([`main_with_discs`]).
    Discs(LoadDisc),
    /// By their paths, by the console itself ([`main_with_paths`]).
    Paths(LoadPath),
    /// By their paths, by a core that the program found when it ran, such as one that a front
    /// end loaded from a file: the same as [`Opens::Paths`], with what it found.
    Loaded(&'static dyn LoadPaths),
}

/// **A core that opens its games by their paths, and was found when the program ran**
/// ([`Opens::Loaded`]): a front end makes one for each core that it loads from a file, and keeps
/// it for as long as it runs (`Box::leak`).
pub trait LoadPaths: Sync {
    /// Turns the console on with a game, as a [`LoadPath`] does.
    ///
    /// # Errors
    /// Why it cannot, in words for the player.
    fn load(&self, path: &Path, start: &Start) -> Result<Box<dyn Console>, String>;

    /// Whether its games are elsewhere, such as on a server that runs them: then a game's path
    /// only names it, and no file is looked for there. By default they are files here.
    fn elsewhere(&self) -> bool {
        false
    }
}

/// One core as a front end takes it: what it is, and how its games are opened.
#[derive(Clone, Copy)]
pub struct Core {
    /// What the core is.
    pub emulator: &'static Emulator,
    /// How its games are opened.
    pub opens: Opens,
}

#[cfg(not(target_family = "wasm"))]
impl Opens {
    fn games(self) -> Games {
        match self {
            Self::Files => Games::Files,
            Self::Discs(_) => Games::Discs,
            Self::Paths(_) | Self::Loaded(_) => Games::Paths,
        }
    }
}

/// What a player holds that the game does not see.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, Default)]
struct Hidden {
    buttons: u32,
    /// The ways of the axes, as [`Input::ways`] has them.
    ways: u8,
}

/// Whose menu is over the game.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuBy {
    /// forge's own, `forge-menu`: standalone.
    Core,
    /// The front end's, which it draws itself from the session's data ([`crate::shell::GameMenu`]).
    /// The menu's keys ask for it.
    Host,
    /// None: `--core`, where the front end is in charge. The app's keys do nothing either.
    None,
}

/// Synthetic controller input injected through the control channel (`--control` / `--core`).
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Default)]
struct ControlInput {
    input: Input,
    until_frame: Option<u64>,
    until_time: Option<Instant>,
}

#[cfg(not(target_family = "wasm"))]
pub(crate) struct App {
    options: Options,
    /// The game that runs, with its saves, slots, settings and controls.
    pub(crate) session: Session,
    slot: usize,
    menu: Menu,
    /// Whose menu is over the game.
    menu_by: MenuBy,
    /// Whether the host's own menu is open ([`MenuBy::Host`]).
    host_menu: bool,
    /// Whether the desktop shell is currently showing its hover titlebar overlay.
    host_chrome: bool,
    /// Whether the GPU draws a view's bar over the game ([`App::set_host_bar`]).
    host_bar_on_gpu: bool,
    /// Until when something of the host's over the game waits for the game's next picture, and when
    /// the window was drawn last ([`App::host_changed`]).
    host_due: Option<Instant>,
    drawn_at: Option<Instant>,
    /// Whether the mobile touch controller overlay owns the video overlay texture.
    pub(crate) touch_overlay: bool,
    /// Whether a call paused the game.
    paused: bool,
    /// Whether the console was last told that it runs.
    running: bool,
    navigator: Navigator,
    navigated: Instant,
    /// When the menu was last told how much time passed.
    ticked: Instant,
    /// What gamepads held for the menu, when it was last looked at.
    nav: u8,
    clicks: Clicks,
    keys: Vec<KeyCode>,
    mouse: Mouse,
    modifiers: ModifiersState,
    gamepads: Gamepads,
    /// Gamepad button presses seen while `host_menu` is open, forwarded to the host menu's
    /// input-capture handler so `App::poll_gamepads` never drops a press before the host reads it.
    host_menu_pressed: Vec<gilrs::Button>,
    /// Which gamepad each player has.
    players: [Option<PadId>; PLAYERS],
    /// Optional per-port tuning from a front end (`shell::Game::ports`).
    ports: Option<[PortTuning; PLAYERS]>,
    /// Live on-screen multi-touch controller state (Android, iOS, PC touchscreens, and
    /// `--mouse-touch` emulation).
    touch_pad: crate::touch_controls::TouchPadState,
    /// Winit window touch controller layout and overlay renderer (iOS, PC touchscreens, and
    /// desktop `--mouse-touch`).
    #[cfg(not(target_os = "android"))]
    win_touch: WindowTouch,
    rumble: Rumble,
    /// Whether the console woke the app.
    woken: bool,
    /// Whether the waker has sent an event that the app has not had.
    pending: Arc<AtomicBool>,
    /// What the game does not see until it is let go, as it was the menu's. It is taken when
    /// the next frame begins.
    hidden: [Hidden; PLAYERS],
    hide: bool,
    audio: Option<Audio>,
    video: Option<Video>,
    /// The picture's pixels while there is no window.
    memory: Vec<u8>,
    /// What [`Console::draw`] writes into, for [`Console::present`].
    scratch: Vec<u8>,
    size: (u32, u32),
    line: Line,
    overlay: Overlay,
    rate: Rate,
    was_loading: bool,
    next: Instant,
    frames: u64,
    late: u64,
    fast: bool,
    fast_toggle: bool,
    fast_pad: bool,
    hotkeys: Hotkeys,
    hotkey_tracker: HotkeyTracker,
    hotkey_block: bool,
    /// The hotkeys that are the host's to act on (the co-op bar's), since the last look.
    host_hotkeys: Vec<crate::hotkeys::HotkeyAction>,
    /// Whether the host's bar over the game is open: the controllers' presses are then its.
    host_bar_open: bool,
    /// Those presses, for the host.
    host_presses: Vec<Press>,
    quit: bool,
    failed: bool,
    /// Keeps the screen awake while the game runs.
    pub(crate) awake: crate::awake::Awake,
    /// What Android is told about the frames of a console that is stepped.
    #[cfg(target_os = "android")]
    hints: crate::android_perf::Stepped,
    /// What happened, for those that are told ([`App::listened`]).
    events: Vec<Event>,
    /// Whether anybody is told what happens.
    listened: bool,
    /// Synthetic controller state injected via `--control` / `--core` (`input` / `press`).
    control_input: [ControlInput; PLAYERS],
    /// The socket that programs control the game through (`--control`).
    #[cfg(unix)]
    server: Option<Server>,
    /// What a person's session did, when it is recorded (`--play-record`).
    played: Option<played::Played>,
}

#[cfg(not(target_family = "wasm"))]
impl App {
    /// Applies per-port gamepad tuning from a front end.
    pub(crate) fn set_ports(&mut self, ports: [PortTuning; PLAYERS]) {
        self.ports = Some(ports);
    }

    /// What each player holds.
    fn input(&self) -> [Input; PLAYERS] {
        let controls = &self.session.controls;
        let mut input = [Input::default(); PLAYERS];
        let p0_connected = self.ports.as_ref().is_none_or(|p| p[0].connected);
        if p0_connected {
            input[0] = controls.keyboard(&self.keys);
            input[0] = input[0].with(controls.gamepad(&self.touch_pad));
            for (bit, button) in self.session.emulator.buttons.iter().enumerate() {
                if self.touch_pad.holds(button.name) {
                    input[0].buttons |= 1 << bit;
                }
            }
        }
        for (slot, (input, id)) in input.iter_mut().zip(self.players).enumerate() {
            if let Some(ports) = &self.ports
                && !ports[slot].connected
            {
                continue;
            }
            if !self.hotkey_block
                && let Some(pad) = id.and_then(|id| {
                    self.gamepads.with(id, |pad| match &self.ports {
                        Some(ports) => {
                            controls.gamepad_tuned(pad, ports[slot].deadzone, ports[slot].range)
                        }
                        None => controls.gamepad(pad),
                    })
                })
            {
                *input = input.with(pad);
            }
            let synthetic = self.control_input[slot].input;
            if synthetic != Input::default() {
                *input = input.with(synthetic);
            }
        }
        input
    }

    /// Releases any timed synthetic control-channel inputs whose frame or wall-clock deadline has
    /// elapsed.
    fn expire_control_input(&mut self, now: Instant) {
        for slot in &mut self.control_input {
            let expired = slot.until_frame.is_some_and(|frame| self.frames >= frame)
                || slot.until_time.is_some_and(|deadline| now >= deadline);
            if expired {
                *slot = ControlInput::default();
            }
        }
    }

    /// Whether any timed synthetic control-channel input is due to be released now.
    fn has_expired_control_input(&self, now: Instant) -> bool {
        self.control_input.iter().any(|slot| {
            slot.until_frame.is_some_and(|frame| self.frames >= frame)
                || slot.until_time.is_some_and(|deadline| now >= deadline)
        })
    }

    /// Earliest wall-clock release deadline among active timed control-channel inputs.
    fn next_control_input_deadline(&self) -> Option<Instant> {
        self.control_input.iter().filter_map(|slot| slot.until_time).min()
    }

    /// What the game sees of what is held: not what was the menu's.
    fn seen(&mut self) -> [Input; PLAYERS] {
        let mut input = self.input();
        let axes = self.session.controls.has_axes();
        if std::mem::take(&mut self.hide) {
            for (hidden, input) in self.hidden.iter_mut().zip(&input) {
                let ways = if axes { input.ways() } else { 0 };
                *hidden = Hidden { buttons: input.buttons, ways };
            }
        }
        for (hidden, input) in self.hidden.iter_mut().zip(&mut input) {
            hidden.buttons &= input.buttons;
            input.buttons &= !hidden.buttons;
            for (pressure, &button) in input.pressure.iter_mut().zip(self.session.analog) {
                if hidden.buttons >> button & 1 != 0 {
                    *pressure = 0;
                }
            }
            if axes {
                hidden.ways &= input.ways();
                for (n, axis) in input.axes.iter_mut().enumerate() {
                    if hidden.ways >> (2 * n) & 3 != 0 {
                        *axis = 0;
                    }
                }
            }
        }
        input
    }

    fn run_frame(&mut self) {
        if self.session.stopped.is_some() {
            return;
        }
        #[cfg(target_os = "android")]
        let began = Instant::now();
        self.expire_control_input(Instant::now());
        let seen = self.seen();
        let dot = self.mouse.at.zip(self.video.as_ref()).map(|(at, video)| video.dot_at(at));
        let mut pointer = self.mouse.frame(dot);
        // A finger on the picture is the mouse there.
        if let Some(((x, y), pressed)) = self.touch_pad.tapped() {
            let (width, height) = (self.size.0 as f32, self.size.1 as f32);
            pointer = Pointer {
                dot: Some(((x * width) as i32, (y * height) as i32)),
                buttons: [pressed, false],
            };
        }
        self.session.console.set_pointer(pointer);
        let keys = self.session.console.keys();
        if !keys.is_empty() {
            self.session.console.set_keys(controls::held_keys(keys, &self.keys));
        }
        if let Some(played) = &mut self.played {
            played.frame(&seen);
        }
        let own = self.session.pace == Pace::Own;
        let fast = (self.fast || self.fast_toggle || self.fast_pad) && !own;
        for _ in 0..if fast { FAST } else { 1 } {
            if let Err(why) = self.session.step(&seen) {
                return self.stopped_now(why);
            }
        }
        if !own {
            self.frames += 1;
        }
        self.rumble();
        if let Some(audio) = &mut self.audio {
            audio.play(self.session.console.sound());
        }
        let Some(new) = self.take_picture() else { return };
        let loading = self.session.console.loading();
        if own {
            // Nothing new is drawn again, unless what is over it changed.
            if !new {
                if self.update_overlay()
                    && let Some(video) = &self.video
                {
                    video.show();
                }
                return;
            }
            if !loading {
                self.frames += 1;
            }
        } else if loading {
            self.frames = self.frames.saturating_sub(1);
        }
        if loading {
            self.was_loading = true;
            self.update_overlay();
            self.show();
            return;
        }
        if std::mem::take(&mut self.was_loading) {
            self.rate = Rate::new(Instant::now());
        }
        if self.rate.frame(Instant::now()) {
            // For timing runs where nobody sees the picture (`--log debug`).
            log::debug!(target: "video", "{} FPS, {} frames", self.rate.fps, self.frames);
            #[cfg(target_os = "android")]
            if !own {
                log::debug!(target: "video", "{:?} of work a frame", self.hints.work());
            }
            if let Some(video) = &self.video {
                let title = basics::window_title(
                    self.session.emulator.name,
                    &self.session.name,
                    self.rate.fps,
                );
                video.set_title(&title);
            }
        }
        self.update_overlay();
        // Showing the picture can wait for the screen, which is no work.
        #[cfg(target_os = "android")]
        if !own {
            let frame = Duration::from_secs_f64(1.0 / self.session.console.frame_rate());
            self.hints.frame(began.elapsed(), frame);
        }
        self.show();
        if self.options.screenshot_at == Some(self.frames) {
            self.screenshot();
        }
        self.look_for_picture();
        if self.frames.is_multiple_of(KEEP_EVERY) {
            self.session.keep_saves_async();
        }
    }

    /// For a session that is recorded, about once a second until it is there: whether the
    /// picture has more than one colour.
    fn look_for_picture(&mut self) {
        let rate = self.session.console.frame_rate();
        if !self.played.as_ref().is_some_and(|played| played.looks(self.frames, rate)) {
            return;
        }
        let (_, rgba) = self.shown_picture();
        let seconds = self.played_seconds();
        if let Some(played) = &mut self.played {
            played.picture(&rgba, seconds);
        }
    }

    /// How long the console has run, in its own seconds.
    fn played_seconds(&self) -> f64 {
        let rate = self.session.console.frame_rate();
        if rate > 0.0 { self.frames as f64 / rate } else { 0.0 }
    }

    /// Writes what a person's session did, when it is recorded.
    fn write_played(&self) {
        let (Some(played), Some(path)) = (&self.played, &self.options.play_record) else {
            return;
        };
        let version = args::version(self.session.emulator);
        let stopped = self.session.stopped.as_deref();
        if let Err(why) =
            played.write(path, &version, &self.session.id, self.played_seconds(), stopped)
        {
            log::error!(target: "app", "the session's record was not written: {why}");
        }
    }

    /// Lets each player's gamepad rumble as the console says, if it does, and nobody turned it
    /// off.
    fn rumble(&mut self) {
        let session = &self.session;
        if !session.rumbles || !session.settings.is_on(settings::rumble(session.emulator.settings))
        {
            return;
        }
        if !self.gamepads.any() {
            return;
        }
        for (player, id) in self.players.into_iter().enumerate() {
            let mut motors = self.session.console.motors(player);
            if let Some(ports) = &self.ports {
                let cfg = &ports[player];
                if !cfg.connected || !cfg.rumble {
                    motors = [0.0, 0.0];
                } else {
                    let gain = cfg.rumble_strength.clamp(0.0, 1.0);
                    motors = [motors[0] * gain, motors[1] * gain];
                }
            }
            self.rumble.set(self.gamepads.gilrs(), player, id, motors);
        }
    }

    /// Whether the game is held now: by a menu, a call, or an error.
    fn halted(&self) -> bool {
        self.menu.is_open() || self.host_menu || self.paused || self.session.stopped.is_some()
    }

    /// Tells the console, the sound and the gamepads whether the game runs now, after a change.
    fn sync_running(&mut self) {
        let run = !self.halted();
        if let Some(audio) = &self.audio {
            audio.pause(!run);
        }
        if !run {
            self.rumble.stop();
            #[cfg(target_os = "android")]
            self.hints.rest();
        }
        if run != self.running {
            self.running = run;
            self.session.console.run(run);
            self.event(if run { Event::Resumed } else { Event::Paused });
        }
    }

    /// Something happened, which those that listen are told.
    fn event(&mut self, event: Event) {
        if self.listened {
            self.events.push(event);
        }
    }

    /// The game stops with an error. Nothing runs until a state is loaded or it is reset.
    fn stop(&mut self, why: String) {
        self.session.stop(why.clone());
        self.stopped_now(why);
    }

    /// The game has stopped with an error (the session has it).
    fn stopped_now(&mut self, why: String) {
        self.say(format!("Stopped: {why}"));
        self.menu.set_status([("Title", self.session.name.clone()), ("Error", why.clone())]);
        self.event(Event::Stopped(why));
        self.sync_running();
        // Nobody is there to see it.
        if self.options.frames.is_some() {
            self.quit = true;
        } else if self.menu_by == MenuBy::Core && !self.menu.is_open() {
            self.toggle_menu();
        }
    }

    /// The game can go on again.
    fn go_on(&mut self) {
        if self.session.stopped.take().is_some() {
            let about = self.session.console.about();
            self.menu.set_status([("Title", self.session.name.clone()), about]);
            self.sync_running();
        }
    }

    /// Tells the console which players are plugged in: all of them, or what changed.
    fn plug(&mut self, all: bool) {
        let now: [bool; PLAYERS] =
            std::array::from_fn(|player| player == 0 || self.players[player].is_some());
        self.session.plug(now, all);
    }

    /// Has the console put its picture on the screen, whose size and shape can have changed,
    /// and says whether it put a new one there, or `None` when it could not.
    fn take_picture(&mut self) -> Option<bool> {
        let mut screen = Screen::new(self.video.as_mut(), &mut self.memory, &mut self.scratch);
        let presented = self.session.console.present(&mut screen);
        let shown = screen.finish();
        match presented {
            Ok(()) => {
                if let Some(shown) = shown {
                    self.set_size(shown.size());
                }
                Some(shown.is_some())
            }
            Err(why) => {
                self.stop(why);
                None
            }
        }
    }

    /// Shows the touch controls that the game is played with: its controller's, for a picture of its
    /// shape. `true` when they are others than before.
    fn suit(&self, layout: &mut crate::touch_controls::TouchLayout) -> bool {
        let console = &self.session.console;
        let shape = console.preferred_shape().unwrap_or_else(|| console.square());
        let fits = layout.fit(shape as f32);
        layout.follow(console.controller().as_deref()) | fits
    }

    /// The picture's current display aspect ratio for the active console and app settings.
    pub(crate) fn current_shape(&self) -> Option<f64> {
        self.session
            .settings
            .shape_for(self.session.console.square(), self.session.console.preferred_shape())
    }

    /// The picture has this size now. Its shape can have changed too.
    fn set_size(&mut self, size: (u32, u32)) {
        let shape = self.current_shape();
        if let Some(video) = &mut self.video {
            video.set_shape(shape);
        }
        self.size = size;
    }

    /// The picture that is shown, at its own size, for the picture of a saved state.
    fn shown_picture(&self) -> ((u32, u32), Vec<u8>) {
        match &self.video {
            Some(video) => video.picture().unwrap_or_default(),
            None => (self.size, self.memory.clone()),
        }
    }

    /// Brings what is over the picture up to date, and says whether it changed. The host's own
    /// menu is the host's to draw.
    fn update_overlay(&mut self) -> bool {
        if self.host_menu || self.host_chrome || self.host_bar_on_gpu || self.touch_overlay {
            return false;
        }
        let Some(video) = &mut self.video else { return false };
        let fps =
            (!self.was_loading && self.session.settings.is_on(SHOW_FPS)).then_some(self.rate.fps);
        let now = Instant::now();
        // Fast stack-formatted FPS path avoids two heap String allocations every single frame.
        let mut stack_buf = [0u8; 24];
        let owned_line: String;
        let line: &str = match &self.session.stopped {
            Some(why) if !self.line.is_saying(now) => {
                owned_line = format!("Stopped: {why}");
                &owned_line
            }
            _ => match (self.line.is_saying(now), fps) {
                (true, _) => {
                    owned_line = self.line.text(now, fps);
                    &owned_line
                }
                (false, Some(fps)) => {
                    use std::io::Write;
                    let mut cur = std::io::Cursor::new(&mut stack_buf[..]);
                    let _ = write!(cur, "{fps} FPS");
                    let len = cur.position() as usize;
                    std::str::from_utf8(&stack_buf[..len]).unwrap_or("")
                }
                (false, None) => "",
            },
        };
        match self.overlay.update(&mut self.menu, line, video.overlay_size()) {
            Change::None => return false,
            Change::Hide => video.set_overlay(None),
            Change::Show(pixels, size) => video.set_overlay(Some((pixels, size))),
        }
        true
    }

    /// Shows what has changed while the game is paused.
    fn refresh(&mut self) {
        if self.halted()
            && self.update_overlay()
            && let Some(video) = &self.video
        {
            video.show();
        }
    }

    /// Shows the last picture again, as the window has changed.
    ///
    /// While the host's own pause menu is open (`self.host_menu`), redraws belong to the host's
    /// GPU/CPU menu composite (`MenuHost::draw`), so `redraw()` must not overwrite it with the raw
    /// game frame.
    pub(crate) fn redraw(&mut self) {
        if self.host_menu {
            return;
        }
        self.update_overlay();
        self.show();
    }

    /// Draws the window: the game's picture, and what is over it.
    fn show(&mut self) {
        if let Some(video) = &self.video {
            video.show();
        }
        self.host_due = None;
        self.drawn_at = Some(Instant::now());
    }

    /// Something of the host's over the game changed. While the game draws, its next picture shows
    /// it: a drawing waits for the screen, so one more for each change would take the game's turn.
    fn host_changed(&mut self) {
        let now = Instant::now();
        let draws = self.drawn_at.is_some_and(|at| now.duration_since(at) < HOST_WAIT);
        if self.halted() || !draws {
            self.redraw();
        } else {
            self.host_waits(now + HOST_WAIT);
        }
    }

    fn host_waits(&mut self, until: Instant) {
        self.host_due = Some(self.host_due.map_or(until, |due| due.min(until)));
    }

    fn say(&mut self, what: impl Into<String>) {
        self.line.say(what, Instant::now());
    }

    fn poll_gamepads(&mut self) {
        // A button that was just made one of the console's is not a press in the menu as well.
        let mut taken = false;
        let mut held = 0;
        let listens = self.menu.listens().filter(|&(_, device)| device == 0);
        let mut pressed = None;
        let before = self.players;
        self.gamepads.poll();
        while let Some((id, event)) = self.gamepads.next_event() {
            match event {
                PadEvent::Pressed(button) if self.host_menu => {
                    self.host_menu_pressed.push(button);
                }
                PadEvent::Pressed(button) if listens.is_some() => {
                    pressed = pressed.or(Some(Source::Button(button)));
                }
                PadEvent::Axis(axis, value)
                    if listens.is_some() && axis.is_stick() && value.abs() > CHOOSE =>
                {
                    pressed = pressed.or(Some(Source::Stick(axis, value > 0.0)));
                }
                PadEvent::Gone => {
                    for player in self.players.iter_mut().filter(|p| **p == Some(id)) {
                        *player = None;
                    }
                }
                _ => {}
            }
        }
        let (nav, players, ports) = (self.nav, &mut self.players, &self.ports);
        let mut hotkey_actions = Vec::new();
        let mut hotkey_ff = false;
        let mut hotkey_block = false;
        let mut connected_ids = Vec::new();
        self.gamepads.each(|id, pad| {
            held |= basics::gamepad_nav(pad, nav);
            connected_ids.push(id);
        });
        for id in connected_ids {
            if players.contains(&Some(id)) {
                continue;
            }
            let name = self.gamepads.name(id);
            let preferred = ports.as_ref().and_then(|ports| {
                ports.iter().enumerate().find_map(|(i, p)| {
                    (p.connected
                        && players[i].is_none()
                        && p.device_name.is_some()
                        && p.device_name == name)
                        .then_some(i)
                })
            });
            if let Some(slot) = preferred {
                players[slot] = Some(id);
            } else if let Some(slot) = (0..PLAYERS).find(|&i| {
                players[i].is_none()
                    && ports.as_ref().is_none_or(|p| p[i].connected && p[i].device_name.is_none())
            }) {
                players[slot] = Some(id);
            }
        }
        if listens.is_none() && self.menu_by != MenuBy::None {
            let gilrs_owned: Vec<_> = self
                .gamepads
                .gilrs
                .as_ref()
                .map(|g| g.gamepads().map(|(_, p)| p).collect())
                .unwrap_or_default();
            let mut pad_refs: Vec<&dyn PadRead> = Vec::new();
            for p in &gilrs_owned {
                pad_refs.push(p);
            }
            #[cfg(target_os = "android")]
            for (_, p) in &self.gamepads.android.pads {
                pad_refs.push(p);
            }
            #[cfg(target_os = "ios")]
            for (_, _, p) in &self.gamepads.ios.pads {
                pad_refs.push(p);
            }
            if !pad_refs.is_empty() {
                let poll = self.hotkey_tracker.poll(&self.hotkeys, &pad_refs, Instant::now());
                hotkey_actions = poll.triggered;
                hotkey_ff = poll.fast_forward_held;
                hotkey_block = poll.block_game;
            }
        }
        self.fast_pad = hotkey_ff;
        self.hotkey_block = hotkey_block || self.host_bar_open;
        if self.players != before {
            self.plug(false);
        }
        if let (Some((control, _)), Some(to)) = (listens, pressed) {
            taken = true;
            if self.session.controls.set_pad(control, to) {
                self.controls_changed();
            }
        }
        // It is told what is held while the menu is closed, too.
        let since = self.navigated.elapsed();
        self.navigated = Instant::now();
        self.nav = held;
        let press = self.navigator.update(held, since);
        if !hotkey_actions.is_empty() {
            for act in hotkey_actions {
                if let Some(action) = act.to_action() {
                    self.act(action);
                } else if matches!(
                    act,
                    crate::hotkeys::HotkeyAction::CoopBar
                        | crate::hotkeys::HotkeyAction::StatsOverlay
                ) {
                    self.host_hotkeys.push(act);
                }
            }
        } else if let Some(press) = press.filter(|_| self.host_bar_open && !taken) {
            self.host_presses.push(press);
        } else if let Some(press) = press
            && !taken
            && self.menu_by == MenuBy::Core
        {
            self.press(press);
        }
    }

    /// A key by its name, for a host without a window: whether it is one of the host's hotkeys,
    /// which is then kept for it as a press of it would be.
    pub(crate) fn host_hotkey_named(&mut self, name: &str) -> bool {
        let found =
            [crate::hotkeys::HotkeyAction::CoopBar, crate::hotkeys::HotkeyAction::StatsOverlay]
                .into_iter()
                .find(|&action| self.hotkeys.key_for(action).eq_ignore_ascii_case(name));
        if let Some(action) = found {
            self.host_hotkeys.push(action);
        }
        found.is_some()
    }

    /// The hotkeys that the host acts on, since the last call.
    pub(crate) fn take_host_hotkeys(&mut self) -> Vec<crate::hotkeys::HotkeyAction> {
        std::mem::take(&mut self.host_hotkeys)
    }

    /// Whether the host's bar is open: the controllers then drive it, and the game sees nothing held.
    pub(crate) fn set_host_bar_open(&mut self, open: bool) {
        self.host_bar_open = open;
    }

    /// The controllers' presses for the host's bar, since the last call.
    pub(crate) fn take_host_presses(&mut self) -> Vec<Press> {
        std::mem::take(&mut self.host_presses)
    }

    /// Whether the app has been asked to quit.
    pub(crate) fn is_quit(&self) -> bool {
        self.quit
    }

    /// Why the game stopped, if it stopped with an error.
    pub(crate) fn stopped_reason(&self) -> Option<&str> {
        self.session.stopped.as_deref()
    }

    /// Steps one frame headlessly with explicit player inputs and updates the internal RGBA buffer.
    pub(crate) fn step_headless(&mut self, inputs: [Input; PLAYERS]) -> Result<bool, String> {
        if self.quit {
            return Ok(false);
        }
        if let Some(why) = &self.session.stopped {
            return Err(why.clone());
        }
        if self.halted() {
            return Ok(true);
        }
        self.session.step(&inputs)?;
        self.frames += 1;
        let _ = self.session.console.sound();
        let _ = self.take_picture();
        if self.frames.is_multiple_of(KEEP_EVERY) {
            self.session.keep_saves_async();
        }
        Ok(!self.quit && self.session.stopped.is_none())
    }

    /// The menu's keys and buttons: forge's menu opens or closes, or the host's, or nothing.
    pub(crate) fn toggle_menu(&mut self) {
        match self.menu_by {
            MenuBy::None => return,
            MenuBy::Host => {
                if self.host_menu {
                    return self.close_host_menu();
                }
                self.host_menu = true;
                self.host_menu_pressed.clear();
                self.host_chrome = false;
                self.session.keep_saves();
                self.sync_running();
                return;
            }
            MenuBy::Core => {}
        }
        if self.menu.listens().is_some() {
            return self.menu.heard();
        }
        if self.menu.is_open() {
            return self.press(Press::Close);
        }
        self.show_slots();
        self.menu.set_fps(self.rate.fps);
        self.menu.open();
        self.ticked = Instant::now();
        self.session.keep_saves();
        self.sync_running();
        self.refresh();
    }

    /// Whether the host's own menu is open over the game.
    pub(crate) fn host_menu_open(&self) -> bool {
        self.host_menu
    }

    /// The host's menu has closed: the game goes on, with nothing over it.
    pub(crate) fn close_host_menu(&mut self) {
        if !std::mem::take(&mut self.host_menu) {
            return;
        }
        self.host_menu_pressed.clear();
        if let Some(video) = &mut self.video {
            video.set_overlay_whole(false);
            video.set_overlay(None);
        }
        self.overlay = Overlay::default();
        self.resume();
        #[cfg(not(target_os = "android"))]
        if !self.win_touch.using_touch {
            self.redraw();
        }
    }

    /// Whether the active game window has hardware GPU acceleration for UI display lists.
    pub(crate) fn is_gpu_accelerated(&self) -> bool {
        self.video.as_ref().is_some_and(Video::is_gpu_accelerated)
    }

    /// Monotonic GPU context epoch of the active game window.
    pub(crate) fn gpu_epoch(&self) -> u64 {
        self.video.as_ref().map_or(0, Video::gpu_epoch)
    }

    /// Composites a GPU-accelerated host menu display list directly over the paused game frame.
    pub(crate) fn show_host_menu_gpu(&mut self, frame: &crate::ui_gpu::UiFrame) -> bool {
        let Some(video) = &mut self.video else { return false };
        video.set_overlay_whole(false);
        video.set_overlay(None);
        video.draw_ui_over(frame)
    }

    /// Shows the host's menu over the whole window: four bytes for each of the window's pixels,
    /// which it sees through where they are not opaque.
    pub(crate) fn show_host_menu(&mut self, rgba: &[u8], size: (u32, u32)) {
        if let Some(video) = &mut self.video {
            video.set_overlay_whole(true);
            video.set_overlay(Some((rgba, size)));
            video.show();
        }
    }

    /// The window's size in pixels, or nothing without a window.
    pub(crate) fn window_pixels(&self) -> (u32, u32) {
        self.video.as_ref().map_or((0, 0), Video::window_pixels)
    }

    /// **A part of the window that a view's bar draws on the GPU** ([`crate::video::Video::set_ui_layer`]),
    /// or none. Whether the GPU draws it.
    pub(crate) fn set_host_layer(
        &mut self,
        frame: Option<&crate::ui_gpu::UiFrame>,
        place: [i32; 4],
    ) -> bool {
        let Some(video) = &mut self.video else { return false };
        let drawn = video.set_ui_layer(frame, place);
        self.host_changed();
        drawn
    }

    /// **A view's bar, which the GPU draws over every picture of the game** from now on, in a part
    /// of the window, or none ([`crate::video::Video::set_ui_over`]). Whether the GPU draws it.
    pub(crate) fn set_host_bar(
        &mut self,
        frame: Option<&crate::ui_gpu::UiFrame>,
        place: [i32; 4],
    ) -> bool {
        let Some(video) = &mut self.video else { return false };
        let on = frame.is_some();
        let drawn = video.set_ui_over(frame, place) && on;
        // The app's own line has the image over the picture, and does not show with a bar.
        if self.host_bar_on_gpu != drawn
            && !(self.host_menu || self.host_chrome || self.touch_overlay)
        {
            video.set_overlay(None);
            self.overlay = Overlay::default();
        }
        self.host_bar_on_gpu = drawn;
        self.host_changed();
        drawn || !on
    }

    /// New pictures in the bar of [`App::set_host_bar`]: the frame's uploads alone.
    pub(crate) fn set_host_pictures(&mut self, frame: &crate::ui_gpu::UiFrame) {
        if let Some(video) = &mut self.video {
            video.update_ui_textures(frame);
        }
        match self.drawn_at.map(|at| at + PICTURES_EVERY) {
            Some(until) if !self.halted() && Instant::now() < until => self.host_waits(until),
            _ => self.redraw(),
        }
    }

    /// The pixels at the window's bottom that a view's bar takes: the game is fitted above them.
    pub(crate) fn set_host_inset(&mut self, bottom: u32) {
        let Some(video) = &mut self.video else { return };
        let (w, h) = video.window_pixels();
        if bottom == 0 || bottom >= h {
            video.set_picture_bounds(None);
        } else {
            video.set_picture_bounds(Some([0, 0, w as i32, (h - bottom) as i32]));
        }
        self.host_changed();
    }

    /// The window's pixels for one of its points.
    pub(crate) fn scale_factor(&self) -> f64 {
        self.video.as_ref().map_or(1.0, Video::scale_factor)
    }

    /// The window's display density, safe-area insets, and touch/theme preference.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn display_metrics(&self) -> crate::shell::DisplayMetrics {
        self.video
            .as_ref()
            .map_or_else(crate::shell::DisplayMetrics::default, Video::display_metrics)
    }

    /// Shows or clears the desktop shell's floating in-game hover titlebar overlay.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn set_host_chrome(&mut self, overlay: Option<(&[u8], (u32, u32))>) {
        match overlay {
            Some((rgba, size)) => {
                self.host_chrome = true;
                if let Some(video) = &mut self.video {
                    video.set_overlay_whole(true);
                    video.set_overlay_top(true);
                    video.set_overlay(Some((rgba, size)));
                }
                self.host_changed();
            }
            None => {
                if std::mem::take(&mut self.host_chrome) {
                    if let Some(video) = &mut self.video {
                        video.set_overlay_whole(false);
                        video.set_overlay_top(false);
                        video.set_overlay(None);
                    }
                    self.overlay = Overlay::default();
                    self.host_changed();
                }
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn is_fullscreen(&self) -> bool {
        self.video.as_ref().is_some_and(Video::is_fullscreen)
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn is_maximized(&self) -> bool {
        self.video.as_ref().is_some_and(Video::is_maximized)
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn minimize(&self) {
        if let Some(video) = &self.video {
            video.minimize();
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn toggle_maximize(&self) -> bool {
        self.video.as_ref().is_some_and(Video::toggle_maximize)
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn drag_window(&self) {
        if let Some(video) = &self.video {
            video.drag_window();
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn drag_resize_window(&self, dir: winit::window::ResizeDirection) {
        if let Some(video) = &self.video {
            video.drag_resize_window(dir);
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn set_cursor_icon(&self, icon: winit::window::CursorIcon) {
        if let Some(video) = &self.video {
            video.set_cursor_icon(icon);
        }
    }

    fn show_slots(&mut self) {
        self.menu.set_slots_shape(self.current_shape());
        self.menu.set_slots(self.session.shown_slots(), "");
    }

    /// A menu has closed, or a pause ended, and the game goes on.
    fn resume(&mut self) {
        self.hide = true;
        self.mouse.forget();
        self.next = Instant::now();
        self.rate.restart(self.next);
        self.sync_running();
    }

    fn press(&mut self, press: Press) {
        let was_open = self.menu.is_open();
        let outcome = self.menu.press(press);
        if was_open && !self.menu.is_open() {
            self.resume();
        }
        match outcome {
            Outcome::None | Outcome::Closed | Outcome::Listen(..) => {}
            Outcome::Changed(setting, value) => self.change(setting, value),
            Outcome::Save(slot) => {
                self.slot = slot;
                self.save_state();
            }
            Outcome::Load(slot) => {
                self.slot = slot;
                self.load_state();
            }
            Outcome::Do(RESET) => {
                let _ = self.reset();
            }
            Outcome::Do(QUIT) => self.quit = true,
            Outcome::Do(_) => {}
            Outcome::DefaultControls => {
                self.session.default_controls();
                self.controls_changed();
            }
        }
        self.refresh();
    }

    fn controls_changed(&mut self) {
        self.menu.heard();
        self.menu.set_controls(self.session.controls.shown());
        self.session.keep_controls();
    }

    /// **Changes a setting,** keeps it, and uses it: the app's here, and the console's in the
    /// session.
    fn change(&mut self, setting: usize, value: i32) {
        for changed in self.session.set(setting, value) {
            self.menu.set_value(changed.index, changed.value);
            self.apply(changed.index);
            if changed.waits {
                self.say("This is used after a reset");
            }
            if self.listened
                && let Some(now) =
                    self.session.settings().into_iter().find(|s| s.index == changed.index)
            {
                self.event(Event::SettingChanged(now, changed.waits));
            }
        }
    }

    /// Uses one of the app's settings (and refreshes video shape after console setting changes).
    fn apply(&mut self, setting: usize) {
        let value = self.session.settings.0[setting];
        let rumble = settings::rumble(self.session.emulator.settings);
        let shape = self.current_shape();
        match (setting, &mut self.video, &mut self.audio) {
            (FULLSCREEN, Some(video), _) => video.set_fullscreen(value != 0),
            (SHAPE, Some(video), _) => {
                video.set_shape(shape);
                self.redraw();
            }
            (INTEGER, Some(video), _) => {
                video.set_integer(value != 0);
                self.redraw();
            }
            (VSYNC, Some(video), _) => video.set_vsync(value != 0),
            (VOLUME, _, Some(audio)) => audio.set_volume(value as u8),
            (s, ..) if s == rumble && value == 0 => self.rumble.stop(),
            (s, Some(video), _) if s >= settings::OWN && s < rumble => {
                video.set_shape(shape);
                self.redraw();
            }
            _ => {}
        }
    }

    /// The menu's reset: the console's reset button, or else it is turned off and on.
    fn reset(&mut self) -> Result<ResetHow, String> {
        let how = if self.session.press_reset() {
            ResetHow::Button
        } else {
            self.turn_on_again()?;
            ResetHow::Power
        };
        self.event(Event::Reset(how));
        Ok(how)
    }

    /// The key for the console's reset button. It never turns the console off, as a key can be
    /// pressed by mistake.
    fn press_reset(&mut self) {
        if self.session.stopped.is_none() && self.session.console.reset() {
            log::info!(target: "core", "reset");
            self.say("Reset");
            self.event(Event::Reset(ResetHow::Button));
        } else {
            self.say("Reset game is in the menu");
        }
    }

    /// Turns the console off and on. What it keeps stays. The sound's rate can be another one,
    /// as the settings that waited are used.
    fn turn_on_again(&mut self) -> Result<(), String> {
        let rate = self.session.console.sound_rate();
        self.rumble.stop();
        match self.session.turn_on_again() {
            Ok(()) => {}
            Err(NotOn::Still(why)) => {
                self.say(why.clone());
                return Err(why);
            }
            Err(NotOn::Gone(why)) => {
                self.stopped_now(why.clone());
                return Err(why);
            }
        }
        // A console runs when it is turned on.
        self.running = true;
        self.menu.set_hints(self.session.console.hints());
        let about = self.session.console.about();
        self.menu.set_status([("Title", self.session.name.clone()), about]);
        if self.session.console.sound_rate() != rate && self.audio.is_some() {
            self.audio = open_device(&*self.session.console, &self.session.settings);
        }
        if let Some(audio) = &self.audio {
            self.session.console.sound_feed(audio.feed());
        }
        self.sync_running();
        Ok(())
    }

    /// F2, and the menu: saves in the chosen slot.
    fn save_state(&mut self) {
        let _ = self.save_to(&Target::Slot(self.slot));
    }

    /// Saves the state in a slot, with the picture that is shown, or in a file.
    fn save_to(&mut self, to: &Target) -> Result<(), String> {
        let saved = match to {
            Target::Slot(slot) => {
                let (size, rgba) = self.shown_picture();
                self.session.save_slot(*slot, (size, &rgba))
            }
            Target::Path(path) => self.session.save_file(path),
        };
        match (&saved, to) {
            (Ok(()), Target::Slot(slot)) => self.say(format!("Saved to slot {slot}")),
            (Ok(()), Target::Path(_)) => self.say("Saved to a file"),
            (Err(e), Target::Slot(slot)) => self.say(format!("Slot {slot} not saved: {e}")),
            (Err(e), Target::Path(_)) => self.say(format!("Not saved: {e}")),
        }
        if saved.is_ok() {
            self.event(Event::StateSaved(to.clone()));
        }
        // They are read from the disk, so only when they are seen.
        if self.menu.is_open() {
            self.show_slots();
        }
        saved
    }

    /// F4, and the menu: loads the chosen slot.
    fn load_state(&mut self) {
        let _ = self.load_from(&Target::Slot(self.slot));
    }

    /// Goes on from a slot's state or a file's, and says whether the game's saves differ.
    fn load_from(&mut self, from: &Target) -> Result<bool, String> {
        let loaded = match from {
            Target::Slot(slot) => self.session.load_slot(*slot),
            Target::Path(path) => self.session.load_file(path),
        };
        let differs = match loaded {
            Ok(differs) => differs,
            Err(why) => {
                match from {
                    Target::Slot(slot) => self.say(format!("Slot {slot}: {why}")),
                    Target::Path(_) => self.say(format!("Not loaded: {why}")),
                }
                return Err(why);
            }
        };
        self.go_on();
        self.plug(true);
        let note = if differs { " (saved games differ)" } else { "" };
        match from {
            Target::Slot(slot) => self.say(format!("Loaded slot {slot}{note}")),
            Target::Path(_) => self.say(format!("Loaded a file{note}")),
        }
        // It is seen behind the menu too.
        if let Target::Slot(slot) = from
            && let Some((size, rgba)) = self.session.slot_picture(*slot)
        {
            match &mut self.video {
                Some(video) => {
                    video.set_pixels(size, &rgba);
                    video.show();
                }
                None => self.memory = rgba,
            }
            self.set_size(size);
        }
        self.event(Event::StateLoaded(from.clone()));
        Ok(differs)
    }

    fn choose_slot(&mut self, forward: bool) {
        self.slot = basics::step_slot(self.slot, forward);
        self.say(basics::slot_message(self.slot, self.session.is_used(self.slot)));
    }

    /// Saves what is in the window: the picture, and what is over it.
    fn screenshot(&mut self) {
        let Some((size, rgb)) = self.video.as_ref().and_then(Video::capture) else { return };
        let folder = self.screenshot_folder();
        match files::screenshot(&folder, &self.screenshot_name(), size, &rgb) {
            Ok(path) => log::info!(target: "app", "screenshot {}", path.display()),
            Err(e) => {
                log::warn!(target: "app", "no screenshot: {e}");
                self.say("No screenshot");
            }
        }
    }

    fn screenshot_folder(&self) -> PathBuf {
        let default = || self.session.data_dir.join("screenshots");
        self.options.screenshot_dir.clone().unwrap_or_else(default)
    }

    fn screenshot_name(&self) -> String {
        format!("{}-{}-{:06}", self.session.emulator.name, self.session.short_id(), self.frames)
    }

    pub(crate) fn toggle_fullscreen(&mut self) {
        let full = i32::from(!self.video.as_ref().is_some_and(Video::is_fullscreen));
        self.change(FULLSCREEN, full);
    }

    /// The app's own keys work while the menu is open, too.
    fn act(&mut self, action: Action) {
        match action {
            Action::Menu => self.toggle_menu(),
            Action::SaveState => self.save_state(),
            Action::LoadState => self.load_state(),
            Action::SlotBefore => self.choose_slot(false),
            Action::NextSlot => self.choose_slot(true),
            Action::Reset => self.press_reset(),
            Action::Fullscreen => self.toggle_fullscreen(),
            Action::Screenshot => self.screenshot(),
            Action::FastForwardToggle => {
                if self.session.pace == Pace::Own {
                    self.say("No fast forward");
                } else {
                    self.fast_toggle = !self.fast_toggle;
                    self.say(if self.fast_toggle { "Fast forward on" } else { "Fast forward off" });
                }
            }
            Action::Quit => self.quit = true,
        }
        self.refresh();
    }

    fn key(&mut self, key: KeyCode, pressed: bool, repeat: bool) {
        let listens = self.menu.listens();
        // With `--core`, the front end is in charge, and the app has no keys.
        let action = self
            .hotkeys
            .match_key(key, self.modifiers)
            .filter(|_| listens.is_none() && self.menu_by != MenuBy::None);
        // What is held is followed in the menu too, so that it can be hidden after it. The
        // game never sees a press that is the app's.
        if !repeat {
            self.keys.retain(|held| *held != key);
            if pressed && action.is_none() {
                self.keys.push(key);
            }
            if self.hotkeys.is_fast_forward_hold_key(key) && self.menu_by != MenuBy::None {
                self.fast = pressed;
                if pressed && self.session.pace == Pace::Own {
                    self.say("No fast forward");
                }
            }
        }
        if !pressed {
            return;
        }
        if let Some((control, device)) = listens {
            if repeat {
                return;
            }
            if matches!(key, KeyCode::Escape | KeyCode::F1) {
                self.menu.heard();
            } else if device == 1 && self.session.controls.set_key(control, key) {
                self.controls_changed();
            }
            return self.refresh();
        }
        if let Some(action) = action {
            if !repeat {
                self.act(action);
            }
        } else if let Some(host) =
            self.hotkeys.host_key(key).filter(|_| listens.is_none() && !repeat)
        {
            self.host_hotkeys.push(host);
        } else if self.menu.is_open()
            && let Some(press) = basics::menu_press(key)
        {
            let moves = matches!(press, Press::Up | Press::Down | Press::Left | Press::Right);
            if moves || !repeat {
                self.press(press);
            }
        }
    }

    /// Answers the calls that came through the socket, and tells it what happened.
    fn serve(&mut self) {
        #[cfg(unix)]
        if let Some(server) = self.server.take() {
            for (client, line) in server.calls() {
                let answer = control::respond(&line, |call| control::answer(self, call));
                server.answer(client, &answer);
            }
            server.tell(&std::mem::take(&mut self.events));
            self.server = Some(server);
        }
    }

    /// The program's status when it ends.
    fn status(&self) -> u8 {
        if self.session.stopped.is_some() { STOPPED } else { u8::from(self.failed) }
    }
}

#[cfg(not(target_family = "wasm"))]
impl Control for App {
    fn session(&self) -> &Session {
        &self.session
    }

    fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    fn has_app_settings(&self) -> bool {
        true
    }

    fn paused(&self) -> bool {
        self.halted()
    }

    fn frame(&self) -> u64 {
        self.frames
    }

    fn slot(&self) -> usize {
        self.slot
    }

    fn pause(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        if paused {
            self.session.keep_saves();
            self.sync_running();
        } else {
            self.resume();
        }
        self.refresh();
    }

    fn set(&mut self, setting: usize, value: i32) {
        self.change(setting, value);
        self.refresh();
    }

    fn save_state(&mut self, to: &Target) -> Result<(), String> {
        let saved = self.save_to(to);
        self.refresh();
        saved
    }

    fn load_state(&mut self, from: &Target) -> Result<bool, String> {
        let loaded = self.load_from(from);
        self.refresh();
        loaded
    }

    fn reset(&mut self, hard: bool) -> Result<ResetHow, String> {
        let how = if hard {
            self.turn_on_again()?;
            self.event(Event::Reset(ResetHow::Power));
            ResetHow::Power
        } else {
            App::reset(self)?
        };
        self.refresh();
        Ok(how)
    }

    fn default_controls(&mut self) {
        self.session.default_controls();
        self.controls_changed();
    }

    fn set_input(
        &mut self,
        player: usize,
        input: Input,
        release: crate::control::InputRelease,
    ) -> Result<(), crate::control::Error> {
        if player >= PLAYERS {
            return Err(crate::control::Error::new(
                crate::control::Code::BadRequest,
                format!("players are 0 to {}", PLAYERS - 1),
            ));
        }
        let now = Instant::now();
        let (until_frame, until_time) = match release {
            crate::control::InputRelease::Hold => (None, None),
            crate::control::InputRelease::Frames(n) => (Some(self.frames.saturating_add(n)), None),
            crate::control::InputRelease::Millis(ms) => {
                (None, Some(now + Duration::from_millis(ms)))
            }
        };
        self.control_input[player] = ControlInput { input, until_frame, until_time };
        // Wake the next frame turn immediately so both stepped and live (`Pace::Own`) cores
        // observe the updated controller state without waiting for the next frame tick.
        self.next = now;
        Ok(())
    }

    fn reload_controls(&mut self) {
        self.session.reload_controls();
        self.controls_changed();
    }

    fn say(&mut self, text: &str) {
        App::say(self, text);
    }

    fn picture(&self) -> ((u32, u32), Vec<u8>) {
        self.shown_picture()
    }

    fn screenshot_file(&self) -> PathBuf {
        self.screenshot_folder().join(format!("{}.png", self.screenshot_name()))
    }

    fn quit(&mut self) {
        self.quit = true;
    }
}

/// What the app does next, after a turn of its loop.
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
pub(crate) enum Turn {
    /// The game ends.
    End,
    /// It waits until then, or an event.
    Until(Instant),
    /// It has no window yet.
    NoWindow,
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
impl App {
    /// The console woke the app: it has a new picture.
    pub(crate) fn woke(&mut self) {
        self.pending.store(false, Ordering::Release);
        self.woken = true;
    }

    /// What the window says, and whether the app goes on: not after its close button.
    pub(crate) fn on_window(&mut self, event: WindowEvent) -> bool {
        match event {
            WindowEvent::CloseRequested => return false,
            WindowEvent::Resized(size) => {
                if let Some(video) = &self.video {
                    video.resize(size.width, size.height);
                }
                self.redraw();
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::CursorMoved { position, .. } => {
                self.clicks.moved(position.x, position.y);
                self.mouse.at = Some((position.x, position.y));
                if self.win_touch.mouse_down {
                    self.on_window_touch(
                        winit::event::TouchPhase::Moved,
                        0,
                        (position.x as f32, position.y as f32),
                    );
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.mouse.at = None;
                if self.win_touch.mouse_down {
                    self.win_touch.mouse_down = false;
                    self.on_window_touch(winit::event::TouchPhase::Cancelled, 0, (0.0, 0.0));
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                if button == MouseButton::Left && crate::shell::mouse_as_touch() {
                    if pressed {
                        if let Some((x, y)) = self.mouse.at {
                            self.win_touch.mouse_down = true;
                            self.on_window_touch(
                                winit::event::TouchPhase::Started,
                                0,
                                (x as f32, y as f32),
                            );
                        }
                    } else if self.win_touch.mouse_down {
                        self.win_touch.mouse_down = false;
                        let pos = self.mouse.at.map_or((0.0, 0.0), |(x, y)| (x as f32, y as f32));
                        self.on_window_touch(winit::event::TouchPhase::Ended, 0, pos);
                    }
                } else {
                    match button {
                        MouseButton::Left if !self.session.console.uses_mouse() => {
                            if pressed && self.clicks.pressed(Instant::now()) {
                                self.act(Action::Fullscreen);
                            }
                        }
                        // A press in the menu is forgotten when it closes.
                        MouseButton::Left => self.mouse.button(0, pressed),
                        MouseButton::Right => self.mouse.button(1, pressed),
                        _ => {}
                    }
                }
            }
            WindowEvent::ModifiersChanged(new) => self.modifiers = new.state(),
            // Keys that are let go in another window are never heard of here.
            WindowEvent::Focused(false) => {
                self.keys.clear();
                self.mouse.let_go();
                self.fast = false;
                if self.win_touch.mouse_down {
                    self.win_touch.mouse_down = false;
                    self.touch_pad.clear();
                }
                #[cfg(target_os = "ios")]
                {
                    self.touch_pad.clear();
                    self.pause(true);
                }
            }
            #[cfg(target_os = "ios")]
            WindowEvent::Focused(true) => {
                self.pause(false);
                self.redraw();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(key) = event.physical_key {
                    self.key(key, event.state == ElementState::Pressed, event.repeat);
                }
            }
            WindowEvent::Touch(touch) => {
                self.on_window_touch(
                    touch.phase,
                    (touch.id & 0x7FFF_FFFF) as i32,
                    (touch.location.x as f32, touch.location.y as f32),
                );
            }
            _ => {}
        }
        true
    }

    /// A turn of the loop, before it waits.
    pub(crate) fn turn(&mut self) -> Turn {
        if self.video.is_none() {
            return Turn::NoWindow;
        }
        if !self.tick() {
            return Turn::End;
        }
        let mut until = self.next;
        if let Some(deadline) = self.next_control_input_deadline() {
            until = until.min(deadline);
        }
        let Some(shown) = self.host_due else {
            return Turn::Until(until);
        };
        if Instant::now() >= shown {
            self.redraw();
            return Turn::Until(until);
        }
        Turn::Until(until.min(shown))
    }

    /// **Takes a window that is there already**, a front end's, for the game. It gives it back
    /// with [`App::give_back`].
    pub(crate) fn take_window(&mut self, mut video: Video) {
        video.set_title(&format!("{} - {}", self.session.name, self.session.emulator.name));
        video.set_pixels(self.size, &self.memory);
        self.video = Some(video);
        self.apply(SHAPE);
        self.apply(INTEGER);
        self.apply(VSYNC);
        self.next = Instant::now();
        // The press that chose the game in the front end is not the game's.
        self.hide = true;
    }

    /// Hands the host's long-lived gamepad subsystem into the game so `gilrs` is never
    /// recreated (or leaked) per game session.
    pub(crate) fn take_gamepads(&mut self, pads: Gamepads) {
        self.gamepads = pads;
    }

    /// The active gamepad subsystem, shared with the host's pause menu while a game runs.
    pub(crate) fn gamepads(&self) -> &Gamepads {
        &self.gamepads
    }

    /// Mutable access to the active gamepad subsystem for the host's pause menu.
    pub(crate) fn gamepads_mut(&mut self) -> &mut Gamepads {
        &mut self.gamepads
    }

    /// Drains any gamepad button presses buffered by [`App::poll_gamepads`] while `host_menu`
    /// was open, so host input capture never misses a press.
    pub(crate) fn take_host_menu_pressed(&mut self) -> Vec<gilrs::Button> {
        std::mem::take(&mut self.host_menu_pressed)
    }

    /// Ends the game: keeps its saves, stops its rumble, releases imported GPU objects, and
    /// gives the window and gamepad subsystem back, plus why it stopped if it did.
    pub(crate) fn give_back(mut self) -> (Option<Video>, Gamepads, Option<String>) {
        self.session.keep_saves();
        self.rumble.stop();
        self.event(Event::GameEnded);
        self.serve();
        let stopped = self.session.stopped.take();
        let mut video = self.video.take();
        if let Some(video) = &mut video {
            video.set_ui_layer(None, [0; 4]);
            video.set_picture_bounds(None);
            video.set_overlay_whole(false);
            video.set_overlay(None);
            video.set_shape(None);
            // Release all shared GPU buffers, semaphores, DMA-BUF frames, and IOSurface/Metal
            // handles before the core's Vulkan/GPU device shuts down in `drop(self)`.
            video.clear_shared();
            #[cfg(any(target_os = "android", target_os = "linux"))]
            video.set_pixels((1, 1), &[0, 0, 0, 255]);
        }
        let gamepads = std::mem::replace(&mut self.gamepads, Gamepads::new(None));
        // The console stops before the sound device that it pushes to.
        drop(self);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        trim_allocator();
        (video, gamepads, stopped)
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
fn trim_allocator() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    // SAFETY: glibc's `malloc_trim(0)` is thread-safe and returns freed pages
    // from all malloc arenas back to the OS without affecting live allocations.
    unsafe {
        malloc_trim(0);
    }
}

/// Winit window on-screen multi-touch controller state (iOS, PC touchscreens, and desktop
/// `--mouse-touch`), mirroring `standalone::android`.
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
struct WindowTouch {
    home: PathBuf,
    layout: crate::touch_controls::TouchLayout,
    renderer: crate::touch_controls::TouchOverlayRenderer,
    vp: Option<crate::touch_controls::ViewportLayout>,
    overlay_on: bool,
    using_touch: bool,
    was_host_menu: bool,
    mouse_down: bool,
    /// When the game was asked which controller it reads.
    asked: Option<Instant>,
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn window_touch_home(session_data_dir: &Path, emulator: &str) -> PathBuf {
    if crate::touch_controls::TouchLayout::path(session_data_dir, emulator).exists() {
        return session_data_dir.to_path_buf();
    }
    files::default_data_dir(emulator).unwrap_or_else(|| session_data_dir.to_path_buf())
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
impl WindowTouch {
    fn new(
        session_data_dir: &Path,
        emulator: &str,
        override_layout: Option<&crate::touch_controls::TouchLayout>,
    ) -> Self {
        let home = window_touch_home(session_data_dir, emulator);
        let layout = override_layout
            .cloned()
            .unwrap_or_else(|| crate::touch_controls::TouchLayout::read(&home, emulator));
        Self {
            home,
            layout,
            renderer: crate::touch_controls::TouchOverlayRenderer::default(),
            vp: None,
            overlay_on: false,
            using_touch: cfg!(target_os = "ios") || crate::shell::mouse_as_touch(),
            was_host_menu: false,
            mouse_down: false,
            asked: None,
        }
    }
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
impl App {
    /// Routes a winit multi-touch event (or desktop mouse-to-touch press/drag) into the on-screen
    /// touch controller, or wakes touch mode when a hardware gamepad was active.
    fn on_window_touch(&mut self, phase: winit::event::TouchPhase, id: i32, pos: (f32, f32)) {
        use winit::event::TouchPhase;

        if self.host_menu || !self.win_touch.layout.enabled {
            return;
        }
        if !self.win_touch.using_touch {
            if phase == TouchPhase::Started {
                self.win_touch.using_touch = true;
                self.touch_pad.mark_dirty();
            }
            return;
        }
        let Some(vp) = self.win_touch.vp.as_ref() else { return };
        match phase {
            TouchPhase::Started => {
                if self.touch_pad.pointer_down(id, pos, &self.win_touch.layout, vp) {
                    self.touch_pad.clear();
                    self.win_touch.mouse_down = false;
                    self.toggle_menu();
                }
            }
            TouchPhase::Moved => {
                self.touch_pad.pointer_move(id, pos, &self.win_touch.layout, vp);
            }
            TouchPhase::Ended => {
                self.touch_pad.pointer_up(id, &self.win_touch.layout, vp);
            }
            TouchPhase::Cancelled => {
                self.touch_pad.clear();
            }
        }
    }

    /// Synchronizes the on-screen touch controller overlay texture and Bezel game viewport.
    fn sync_window_touch(&mut self, woken: bool, now: Instant) {
        use crate::touch_controls::{OverlayUpdate, compute_viewport_for, console_theme};

        if self.win_touch.was_host_menu && !self.host_menu {
            self.win_touch.home =
                window_touch_home(&self.session.data_dir, self.session.emulator.name);
            self.win_touch.layout = self.session.touch_override.clone().unwrap_or_else(|| {
                crate::touch_controls::TouchLayout::read(
                    &self.win_touch.home,
                    self.session.emulator.name,
                )
            });
            self.win_touch.vp = None;
            self.win_touch.overlay_on = false;
            self.win_touch.asked = None;
            self.touch_pad.mark_dirty();
        }
        self.win_touch.was_host_menu = self.host_menu;
        // A game that goes over to another controller gets its controls.
        if self.win_touch.asked.is_none_or(|at| at + crate::touch_controls::ASK_AGAIN <= now) {
            self.win_touch.asked = Some(now);
            let mut layout = self.win_touch.layout.clone();
            if self.suit(&mut layout) {
                self.win_touch.layout = layout;
                self.touch_pad.clear();
                self.touch_pad.mark_dirty();
                self.win_touch.vp = None;
            }
        }

        if self.win_touch.using_touch && !self.host_menu && !self.menu.is_open() {
            let mut active_pad = 0u16;
            self.gamepads.each(|_, pad| active_pad |= crate::shell::pad_held(pad, 0));
            if active_pad != 0 {
                self.win_touch.using_touch = false;
            }
        }

        let show_touch = !self.host_menu
            && !self.menu.is_open()
            && self.win_touch.layout.enabled
            && self.win_touch.using_touch;
        if show_touch {
            let aspect = match self.current_shape() {
                Some(shape) if shape.is_finite() && shape > 0.2 && shape < 5.0 => shape as f32,
                _ => console_theme(&self.win_touch.layout.system).aspect,
            };
            let frame_due = self.halted() || woken || now >= self.next;
            let mut redraw_now = false;
            if let Some(video) = &mut self.video {
                let win = video.window_pixels();
                if win.0 > 0 && win.1 > 0 {
                    let insets = video.display_metrics().insets;
                    let vp = compute_viewport_for(win, insets, aspect, &self.win_touch.layout);
                    let vp_changed = self.win_touch.vp != Some(vp);
                    let need_sync = vp_changed
                        || !self.win_touch.overlay_on
                        || (frame_due && self.touch_pad.is_dirty());
                    if need_sync {
                        let _ = self.touch_pad.take_dirty();
                        let was_off = !self.win_touch.overlay_on;
                        if vp_changed || was_off {
                            video.set_picture_bounds(vp.game_bounds);
                            video.set_overlay_whole(true);
                            if was_off {
                                self.win_touch.renderer.invalidate();
                            }
                        }
                        let uploaded = match self.win_touch.renderer.update(
                            &self.win_touch.layout,
                            &vp,
                            &self.touch_pad,
                        ) {
                            OverlayUpdate::None => false,
                            OverlayUpdate::Full(rgba, size) => {
                                video.set_overlay(Some((rgba, size)));
                                true
                            }
                            OverlayUpdate::Regions(regions) => {
                                for r in regions {
                                    video.update_overlay_region(
                                        r.x, r.y, r.width, r.height, &r.rgba,
                                    );
                                }
                                true
                            }
                        };
                        self.win_touch.vp = Some(vp);
                        self.win_touch.overlay_on = true;
                        self.touch_overlay = true;
                        redraw_now =
                            (uploaded || vp_changed || was_off) && (self.halted() || was_off);
                    }
                }
            }
            if redraw_now {
                self.redraw();
            }
        } else if self.win_touch.overlay_on {
            self.touch_pad.clear();
            self.touch_overlay = false;
            self.win_touch.renderer.invalidate();
            if let Some(video) = &mut self.video
                && !self.host_menu
            {
                video.set_picture_bounds(None);
                video.set_overlay_whole(false);
                video.set_overlay(None);
            }
            self.win_touch.overlay_on = false;
            self.touch_pad.mark_dirty();
        }
    }
}

/// **Opens a game in a core** from a [`crate::shell::Game`] request for a front end's window
/// ([`App::take_window`]), forwarding front-end-managed settings, controls, and touch layouts.
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
pub(crate) fn open_game(
    game: crate::shell::Game,
    waker: (Waker, Arc<AtomicBool>),
    menu_by: MenuBy,
) -> Result<App, String> {
    let mut options = match args::parse(game.args)? {
        Command::Run(options) => options,
        _ => return Err("no game was given".into()),
    };
    options.settings.extend(game.settings);
    options.managed_settings = game.managed_settings;
    options.controls = game.controls;
    options.touch_layout = game.touch_layout.map(|l| l.to_text());
    log::set_max_level(options.log.max(log::max_level()));
    open(game.core, options, Devices::AudioOnly, menu_by, Some(waker))
}

/// Opens a [`crate::shell::Game`] headlessly with no audio, gamepad, or window devices,
/// for automated UI and game-loop verification (`crate::agent`).
#[cfg(not(target_family = "wasm"))]
pub(crate) fn open_game_headless(game: crate::shell::Game, menu_by: MenuBy) -> Result<App, String> {
    let mut options = match args::parse(game.args)? {
        Command::Run(options) => options,
        _ => return Err("no game was given".into()),
    };
    options.settings.extend(game.settings);
    options.managed_settings = game.managed_settings;
    options.controls = game.controls;
    options.touch_layout = game.touch_layout.map(|l| l.to_text());
    open(game.core, options, Devices::None, menu_by, None)
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
impl ApplicationHandler for App {
    /// A console that runs by itself has a new picture.
    fn user_event(&mut self, _: &ActiveEventLoop, (): ()) {
        self.woke();
    }

    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.video.is_some() {
            return;
        }
        let title = format!("{} - {}", self.session.name, self.session.emulator.name);
        let fullscreen = self.session.settings.is_on(FULLSCREEN);
        match Video::new(events, &title, self.size, fullscreen) {
            Ok(mut video) => {
                // The picture that was there before the window.
                video.set_pixels(self.size, &self.memory);
                self.video = Some(video);
                self.apply(SHAPE);
                self.apply(INTEGER);
                self.apply(VSYNC);
                self.redraw();
            }
            Err(e) => {
                eprintln!("{}: cannot open a window: {e}", self.session.emulator.name);
                self.failed = true;
                events.exit();
            }
        }
        self.next = Instant::now();
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if !self.on_window(event) {
            events.exit();
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        match self.turn() {
            Turn::End => events.exit(),
            Turn::Until(next) => events.set_control_flow(ControlFlow::WaitUntil(next)),
            Turn::NoWindow => {}
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl App {
    /// Runs what is due now, if there is a window, and says whether the app goes on. The next
    /// turn is due at `next`. Calls are answered first, whatever is due.
    fn tick(&mut self) -> bool {
        self.serve();
        if self.video.is_none() {
            return true;
        }
        let now = Instant::now();
        let woken = std::mem::take(&mut self.woken);
        let own = self.session.pace == Pace::Own;
        #[cfg(not(target_os = "android"))]
        self.sync_window_touch(woken, now);
        // A call wakes the app too, which is no frame of a stepped console's.
        if now >= self.next || (woken && own) || self.has_expired_control_input(now) {
            let frame = Duration::from_secs_f64(1.0 / self.session.console.frame_rate());
            self.poll_gamepads();
            if self.halted() {
                // A text that does not fit scrolls.
                self.menu.tick(now.saturating_duration_since(self.ticked));
                self.ticked = now;
                self.refresh();
                let gamepad = self.players.iter().any(Option::is_some);
                self.next = now + if gamepad { frame } else { NO_GAMEPAD };
            } else if own {
                // It is woken by a picture, or reads the controllers after a frame without one.
                self.run_frame();
                self.next = now + frame;
            } else {
                self.run_frame();
                self.next += frame;
                // After a long stop, it does not run fast to catch up.
                if now > self.next + 2 * frame {
                    self.late += 1;
                    self.next = now + frame;
                }
            }
        }
        // The screen stays awake while the game runs, and not while it waits in a menu.
        let waits = self.halted() || self.quit;
        self.awake.set(!waits && self.options.frames.is_none());
        self.serve();
        !(self.quit || self.options.frames.is_some_and(|last| self.frames >= last))
    }
}

/// Opens the sound device, or says why there is none. A console that runs by itself is given
/// where to push its sound.
#[cfg(not(target_family = "wasm"))]
fn open_audio(console: &mut dyn Console, settings: &Settings) -> Option<Audio> {
    let audio = open_device(console, settings)?;
    console.sound_feed(audio.feed());
    Some(audio)
}

#[cfg(not(target_family = "wasm"))]
fn open_device(console: &dyn Console, settings: &Settings) -> Option<Audio> {
    if !crate::basics::sound_allowed() {
        return None;
    }
    Audio::open_stereo(console.sound_rate(), settings.0[VOLUME] as u8)
        .map_err(|e| log::warn!(target: "app", "no sound: {e}"))
        .ok()
}

/// Which devices a game has.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Devices {
    /// The sound device and a fresh gamepad subsystem.
    All,
    /// The sound device only; the caller supplies its long-lived gamepads via
    /// [`App::take_gamepads`] (avoids recreating/leaking `gilrs` per game).
    AudioOnly,
    /// None: for tests.
    #[cfg_attr(not(test), allow(dead_code))]
    None,
}

/// Turns the console on, with its files, settings and controls, and the devices. `waker` wakes
/// the app's loop, if there is one, with whether it was sent and not yet seen.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn open(
    core: Core,
    options: Options,
    devices: Devices,
    menu_by: MenuBy,
    waker: Option<(Waker, Arc<AtomicBool>)>,
) -> Result<App, String> {
    let emulator = core.emulator;
    let data_dir = options.data_dir.clone().or_else(|| files::default_data_dir(emulator.name));
    let data_dir = data_dir.ok_or("there is no home folder: use --data-dir")?;
    // What the command line says is for this run only.
    let mut given = options.settings.clone();
    if let Some(volume) = options.volume {
        given.push((VOLUME, volume.into()));
    }
    if let Some(cpu) = &options.cpu {
        given.push(settings::cpu(emulator.settings, cpu)?);
    }
    let (waker, pending) = waker.unwrap_or_else(|| (Waker::none(), Arc::default()));
    // `--core` and front-end-managed sessions keep no file of settings or controls: the front end
    // owns them.
    let files = menu_by != MenuBy::None && !options.managed_settings;
    let mut session = Session::open(core, &options.game, &data_dir, files, &given, waker.clone())?;
    if let Some(ref controls_text) = options.controls {
        session.set_controls_text(controls_text);
    }
    if let Some(ref touch_text) = options.touch_layout {
        session.set_touch_layout(Some(crate::touch_controls::TouchLayout::parse(
            emulator.name,
            touch_text,
        )));
    }
    if options.fullscreen && !session.saved.is_on(FULLSCREEN) {
        session.set(FULLSCREEN, 1);
    }
    let want_audio = matches!(devices, Devices::All | Devices::AudioOnly);
    let want_pads = devices == Devices::All;
    let audio =
        if want_audio { open_audio(&mut *session.console, &session.settings) } else { None };
    // gilrs has no Android or iOS: mobile reads platform gamepads itself (`android.rs`, `pads.rs`).
    let gilrs = (want_pads
        && !cfg!(any(target_os = "android", target_os = "ios"))
        && crate::basics::gamepads_allowed())
    .then(|| Gilrs::new().map_err(|e| log::warn!(target: "app", "no gamepads: {e}")).ok())
    .flatten();
    let gamepads = Gamepads::new(gilrs);
    // With the player's files that it found
    let emulator = session.emulator;
    let rows =
        settings::menu(emulator.settings, session.rumbles, |i| session.console.shows_setting(i));
    let mut menu = Menu::new(emulator.name, &rows, &session.settings.0);
    menu.set_hints(session.console.hints());
    menu.set_status([("Title", session.name.clone()), session.console.about()]);
    let (mut memory, mut scratch) = (Vec::new(), Vec::new());
    let mut screen = Screen::new(None, &mut memory, &mut scratch);
    session.console.present(&mut screen).map_err(|why| format!("there is no picture: {why}"))?;
    let size = screen.finish().map_or((0, 0), |shown| shown.size());
    menu.set_controls(session.controls.shown());
    menu.set_control_settings(settings::controls_rows(emulator.settings, |i| {
        session.console.shows_setting(i)
    }));
    #[cfg(unix)]
    let server = match &options.control {
        Some(path) => Some(Server::open(path.as_deref(), emulator.name, waker.clone())?),
        None => None,
    };
    #[cfg(unix)]
    let listened = server.is_some();
    #[cfg(not(unix))]
    let listened = false;
    let now = Instant::now();
    let hotkeys = Hotkeys::load(&session.data_dir);
    #[cfg(not(target_os = "android"))]
    let win_touch =
        WindowTouch::new(&session.data_dir, emulator.name, session.touch_override.as_ref());
    let was_loading = session.console.loading();
    let mut app = App {
        session,
        slot: 0,
        menu,
        menu_by,
        host_menu: false,
        host_chrome: false,
        host_bar_on_gpu: false,
        host_due: None,
        drawn_at: None,
        touch_overlay: false,
        paused: false,
        running: true,
        navigator: Navigator::default(),
        navigated: now,
        ticked: now,
        nav: 0,
        clicks: Clicks::default(),
        keys: Vec::new(),
        mouse: Mouse::default(),
        modifiers: ModifiersState::empty(),
        gamepads,
        host_menu_pressed: Vec::new(),
        players: [None; PLAYERS],
        ports: None,
        touch_pad: crate::touch_controls::TouchPadState::default(),
        #[cfg(not(target_os = "android"))]
        win_touch,
        rumble: Rumble::default(),
        woken: false,
        pending,
        hidden: [Hidden::default(); PLAYERS],
        hide: false,
        audio,
        video: None,
        memory,
        scratch,
        size,
        line: Line::default(),
        overlay: Overlay::default(),
        rate: Rate::new(now),
        was_loading,
        next: now,
        frames: 0,
        late: 0,
        fast: false,
        fast_toggle: false,
        fast_pad: false,
        hotkeys,
        hotkey_tracker: HotkeyTracker::default(),
        hotkey_block: false,
        host_hotkeys: Vec::new(),
        host_bar_open: false,
        host_presses: Vec::new(),
        quit: false,
        failed: false,
        awake: crate::awake::Awake::new(emulator.name, "Playing a game"),
        #[cfg(target_os = "android")]
        hints: crate::android_perf::Stepped::default(),
        events: Vec::new(),
        listened,
        control_input: [ControlInput::default(); PLAYERS],
        #[cfg(unix)]
        server,
        played: options.play_record.is_some().then(played::Played::default),
        options,
    };
    // The session told the console who is plugged in: no gamepad is there yet.
    log::info!(target: "app", "{}", args::version(emulator));
    if let Some(name) = app.options.state.clone() {
        match app.session.load_named(&name) {
            Ok(_) => log::info!(target: "state", "started from the savestate {name}"),
            Err(why) => {
                log::warn!(target: "state", "--state {name}: {why}; starting from the beginning");
            }
        }
    }
    let (title, id) = (app.session.name.clone(), app.session.id.clone());
    app.event(Event::GameStarted { title, id });
    Ok(app)
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn start(core: Core, options: Options) -> Result<u8, String> {
    #[cfg(target_os = "ios")]
    crate::ios_scene::register();
    let events = EventLoop::new().map_err(|e| format!("there is no display: {e}"))?;
    start_in(events, core, options)
}

/// **Starts without a game:** the player picks one ([`crate::picker`]), and the app plays it. It
/// ends quietly when none is picked.
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn pick_and_start(core: Core) -> Result<u8, String> {
    #[cfg(target_os = "ios")]
    crate::ios_scene::register();
    let events = EventLoop::new().map_err(|e| format!("there is no display: {e}"))?;
    #[cfg(target_os = "ios")]
    let proxy = events.create_proxy();
    let waker = Some(Waker::new(events.create_proxy()));
    let mut picking = Picking {
        core,
        waker,
        app: None,
        failed: None,
        done: false,
        #[cfg(target_os = "ios")]
        proxy,
        #[cfg(target_os = "ios")]
        video: None,
        #[cfg(target_os = "ios")]
        picking_active: false,
    };
    let began = Instant::now();
    let result = events.run_app(&mut picking);
    if let Some(why) = picking.failed {
        return Err(why);
    }
    match picking.app {
        Some(host) => finish(host.into_app(), core, began, result),
        None => {
            log::info!(target: "app", "no game was picked");
            result.map_err(|e| e.to_string())?;
            Ok(0)
        }
    }
}

/// The app before it has a game: the window for picking one opens once the event loop runs,
/// when the system has finished starting the app (on macOS, winit makes its menu then, and only
/// then can a window come to the front). From the game on, it is that game's [`App`].
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
struct Picking {
    core: Core,
    waker: Option<(Waker, Arc<AtomicBool>)>,
    app: Option<crate::shell::StandaloneHost>,
    failed: Option<String>,
    done: bool,
    #[cfg(target_os = "ios")]
    proxy: winit::event_loop::EventLoopProxy<()>,
    #[cfg(target_os = "ios")]
    video: Option<Video>,
    #[cfg(target_os = "ios")]
    picking_active: bool,
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
impl Picking {
    /// Opens a picked game file into a running [`crate::shell::StandaloneHost`].
    fn open_picked(&mut self, game: PathBuf) -> Result<crate::shell::StandaloneHost, String> {
        let core = self.core;
        log::info!(target: "app", "picked {}", game.display());
        let Command::Run(options) =
            args::parse([std::ffi::OsString::from("--"), game.into_os_string()])?
        else {
            return Err("the game that was picked cannot be opened".into());
        };
        let classic =
            options.frames.is_some() || std::env::var_os("EMUFORGE_CLASSIC_MENU").is_some();
        let menu_by = if classic { MenuBy::Core } else { MenuBy::Host };
        let app = open(core, options, Devices::All, menu_by, self.waker.take())?;
        Ok(crate::shell::StandaloneHost::new(app))
    }

    /// Lets the player pick a game, and opens it.
    #[cfg(not(target_os = "ios"))]
    fn pick(&mut self) -> Result<Option<crate::shell::StandaloneHost>, String> {
        let core = self.core;
        let kinds = args::game_kinds(core.emulator, core.opens.games());
        let Some(game) = crate::picker::pick_game(core.emulator.name, &kinds)? else {
            return Ok(None);
        };
        self.open_picked(game).map(Some)
    }

    /// Presents iOS's asynchronous document picker over the active window.
    #[cfg(target_os = "ios")]
    fn start_ios_pick(&mut self) {
        if self.picking_active {
            return;
        }
        let kinds = args::game_kinds(self.core.emulator, self.core.opens.games());
        let proxy = std::sync::Mutex::new(self.proxy.clone());
        self.picking_active = crate::picker::ios::start_pick_game(&kinds, move || {
            let proxy = proxy.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = proxy.send_event(());
        });
    }
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
impl ApplicationHandler for Picking {
    fn user_event(&mut self, events: &ActiveEventLoop, (): ()) {
        if let Some(app) = &mut self.app {
            app.user_event(events, ());
        } else {
            #[cfg(target_os = "ios")]
            if let Some(picked) = crate::picker::ios::take_picked() {
                self.picking_active = false;
                if let Some(game) = picked {
                    match self.open_picked(game) {
                        Ok(mut host) => {
                            if let Some(video) = self.video.take() {
                                host.take_window(video);
                            } else {
                                host.resumed(events);
                            }
                            self.app = Some(host);
                        }
                        Err(why) => {
                            log::error!(target: "app", "cannot open picked game: {why}");
                            self.failed = Some(why);
                        }
                    }
                }
            }
        }
    }

    fn resumed(&mut self, events: &ActiveEventLoop) {
        if let Some(app) = &mut self.app {
            return app.resumed(events);
        }
        #[cfg(target_os = "ios")]
        {
            if self.video.is_none() {
                match Video::new(events, self.core.emulator.name, (256, 240), true) {
                    Ok(video) => self.video = Some(video),
                    Err(why) => {
                        self.failed = Some(format!("cannot open a window: {why}"));
                        events.exit();
                        return;
                    }
                }
            }
            if !self.done {
                self.done = true;
                self.start_ios_pick();
            }
        }
        #[cfg(not(target_os = "ios"))]
        {
            if self.done {
                return;
            }
            self.done = true;
            match self.pick() {
                Ok(Some(mut app)) => {
                    app.resumed(events);
                    self.app = Some(app);
                }
                Ok(None) => events.exit(),
                Err(why) => {
                    self.failed = Some(why);
                    events.exit();
                }
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, window: WindowId, event: WindowEvent) {
        if let Some(app) = &mut self.app {
            app.window_event(events, window, event);
        } else {
            #[cfg(target_os = "ios")]
            if let WindowEvent::Touch(touch) = event
                && touch.phase == winit::event::TouchPhase::Started
                && !self.picking_active
            {
                self.start_ios_pick();
            }
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        if let Some(app) = &mut self.app {
            app.about_to_wait(events);
        }
    }
}

/// Plays a game with this event loop.
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn start_in(events: EventLoop<()>, core: Core, options: Options) -> Result<u8, String> {
    let waker = Waker::new(events.create_proxy());
    let classic = options.frames.is_some() || std::env::var_os("EMUFORGE_CLASSIC_MENU").is_some();
    let menu_by = if classic { MenuBy::Core } else { MenuBy::Host };
    let app = open(core, options, Devices::All, menu_by, Some(waker))?;
    let began = Instant::now();
    if classic {
        let mut app = app;
        let result = events.run_app(&mut app);
        finish(app, core, began, result)
    } else {
        let mut host = crate::shell::StandaloneHost::new(app);
        let result = events.run_app(&mut host);
        finish(host.into_app(), core, began, result)
    }
}

/// After the event loop: keeps the game's saves, says how it went, and gives the exit status.
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn finish(
    mut app: App,
    core: Core,
    began: Instant,
    result: Result<(), winit::error::EventLoopError>,
) -> Result<u8, String> {
    app.session.keep_saves();
    app.rumble.stop();
    app.write_played();
    app.event(Event::GameEnded);
    app.serve();
    if app.options.frames.is_some() {
        let pads = app.players.iter().flatten().count();
        eprintln!(
            "{}: {} frames in {:.2} s, {} late; sound {}, {} gamepad(s), video error {:?}",
            core.emulator.name,
            app.frames,
            began.elapsed().as_secs_f64(),
            app.late,
            app.audio.as_ref().map_or("off".into(), |a| format!("short {} times", a.short())),
            pads,
            app.video.as_ref().and_then(Video::error),
        );
    }
    if let Some(why) = &app.session.stopped {
        eprintln!("{}: the game stopped: {why}", core.emulator.name);
    }
    result.map_err(|e| e.to_string())?;
    let status = app.status();
    // The console stops before the sound device that it pushes to and the window that shows its
    // pictures (the fields of App are dropped in their order).
    drop(app);
    Ok(status)
}

/// Does all that the program does. Its `main` only calls this.
#[cfg(not(target_os = "android"))]
pub fn main(emulator: &'static Emulator) -> ExitCode {
    #[cfg(not(target_family = "wasm"))]
    {
        run(Core { emulator, opens: Opens::Files })
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = emulator;
        ExitCode::FAILURE
    }
}

/// [`main`] for a console that has discs too. A game can also be a `.cue` file, with the files
/// that it names beside it, a `.chd` file, or a `.zip` with one of them. `discs` turns the console on with one.
#[cfg(not(target_os = "android"))]
pub fn main_with_discs(emulator: &'static Emulator, discs: LoadDisc) -> ExitCode {
    #[cfg(not(target_family = "wasm"))]
    {
        run(Core { emulator, opens: Opens::Discs(discs) })
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (emulator, discs);
        ExitCode::FAILURE
    }
}

/// [`main`] for a console whose games it opens itself, by their paths: those whose names end as
/// [`Emulator::files`] says. `open` turns the console on with one, each time; `Emulator::load` is
/// never called.
#[cfg(not(target_os = "android"))]
pub fn main_with_paths(emulator: &'static Emulator, open: LoadPath) -> ExitCode {
    #[cfg(not(target_family = "wasm"))]
    {
        run(Core { emulator, opens: Opens::Paths(open) })
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (emulator, open);
        ExitCode::FAILURE
    }
}

/// **Runs a core as its own program does**, with these arguments in place of the command line's
/// (the game first): for a program with several cores in it, such as a front end, which starts
/// itself again for each game.
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
pub fn main_core(core: Core, args: impl IntoIterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with(core, args)
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn run(core: Core) -> ExitCode {
    run_with(core, std::env::args_os().skip(1))
}

#[cfg(not(any(target_os = "android", target_family = "wasm")))]
fn run_with(core: Core, args: impl IntoIterator<Item = std::ffi::OsString>) -> ExitCode {
    #[cfg(windows)]
    windows_console::attach_parent();
    let (emulator, opens) = (core.emulator, core.opens);
    // An app that did not say what it is has its emulator's name, and no icon.
    crate::desktop::set(crate::desktop::App { id: emulator.name, icon: None, entry: None });
    let usage = || args::usage(emulator, opens.games());
    let args: Vec<std::ffi::OsString> = args.into_iter().collect();
    // Opened from the Finder, the Dock or Launchpad, the app has no arguments.
    let launched = args.is_empty();
    let result = match args::parse(args) {
        Ok(Command::Help) => {
            print!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("{}", args::version(emulator));
            return ExitCode::SUCCESS;
        }
        Ok(Command::InstallDesktop) => {
            return match crate::desktop::install() {
                Ok(written) => {
                    for path in written {
                        println!("{}", path.display());
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{}: {e}", emulator.name);
                    ExitCode::FAILURE
                }
            };
        }
        Ok(Command::InstallLibretro(folder)) => {
            return match crate::libretro::install(Core { emulator, opens }, &folder, None) {
                Ok(written) => {
                    for path in written {
                        println!("{}", path.display());
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{}: {e}", emulator.name);
                    ExitCode::FAILURE
                }
            };
        }
        Ok(Command::Run(options)) => {
            logger::init(options.log);
            options.set_env();
            start(core, options)
        }
        Ok(Command::Core(options)) => {
            logger::init(options.log);
            options.set_env();
            core_mode::run(core, options)
        }
        // No game: the player picks one, where the system has a window for that.
        Err(_) if launched && crate::picker::AVAILABLE => {
            logger::init(log::LevelFilter::Info);
            pick_and_start(core)
        }
        Err(e) => {
            eprintln!("{}: {e}\n\n{}", emulator.name, usage());
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(status) => ExitCode::from(status),
        Err(e) => {
            eprintln!("{}: {e}", emulator.name);
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "calls to Windows' kernel32")]
mod windows_console {
    use std::ffi::c_void;

    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn AttachConsole(dw_process_id: u32) -> i32;
    }

    /// Re-attaches to the parent console when built with `/SUBSYSTEM:WINDOWS` and started from a
    /// terminal without redirected stdout (leaving double-click launches with no console window
    /// and piped invocations such as `--core` with their inherited handles intact).
    pub(super) fn attach_parent() {
        // SAFETY: Win32 handle query and console attach take integer constants and touch no
        // memory of ours.
        unsafe {
            let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            if stdout.is_null() || stdout == INVALID_HANDLE_VALUE {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
