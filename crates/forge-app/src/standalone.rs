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

// The keyboard, the mouse and what they do are not read on Android yet (`android.rs`).
#![cfg_attr(target_os = "android", allow(dead_code))]

#[cfg(target_os = "android")]
mod android;
mod args;
mod controls;
mod mouse;
pub(crate) mod pads;
mod rumble;
mod settings;
mod start;

use std::path::{Path, PathBuf};
#[cfg(not(target_os = "android"))]
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_os = "android"))]
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use forge_disc::Disc;
use forge_menu::{Menu, Navigator, Outcome, Press};
use gilrs::{Button as PadButton, Gilrs};
#[cfg(not(target_os = "android"))]
use winit::application::ApplicationHandler;
#[cfg(not(target_os = "android"))]
use winit::event::{ElementState, MouseButton, WindowEvent};
#[cfg(not(target_os = "android"))]
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
#[cfg(not(target_os = "android"))]
use winit::keyboard::PhysicalKey;
use winit::keyboard::{KeyCode, ModifiersState};
#[cfg(not(target_os = "android"))]
use winit::window::WindowId;

use crate::audio::Audio;
use crate::basics::{self, Action, Clicks, Line, Rate};
use crate::files::{self, Battery};
#[cfg(not(target_os = "android"))]
use crate::logger;
use crate::overlay::{Change, Overlay};
use crate::screen::Screen;
use crate::slots::Slots;
use crate::video::Video;
#[cfg(not(target_os = "android"))]
use args::Command;
use args::{Games, Options};
use controls::{CHOOSE, Controls, Source};
use mouse::Mouse;
use pads::{Gamepads, PadEvent, PadId};
use rumble::Rumble;
use settings::{FULLSCREEN, OWN, QUIT, RESET, SHAPE, SHOW_FPS, Settings, VOLUME, VSYNC};
use start::{Asked, Now};

pub use crate::audio::SoundFeed;
#[cfg(target_os = "android")]
pub use android::{
    Activity, AndroidApp, Ended, Opened, documents, main as android_main,
    main_with_discs as android_main_with_discs, main_with_paths as android_main_with_paths,
};
pub use controls::{Axis, Button, DEAD_ZONE};
pub use forge_menu::Values;
pub use mouse::Pointer;
pub use settings::Setting;
pub use start::Start;

/// The most players that can have a gamepad.
pub const PLAYERS: usize = 4;

/// The most axes that a console's controller can have.
pub const AXES: usize = 4;

/// The most buttons that can say how far they are pressed ([`Console::analog`]).
pub const ANALOG: usize = 16;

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
    fn with(self, other: Self) -> Self {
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

    /// One that wakes nobody: for a console without the app.
    #[must_use]
    pub fn none() -> Self {
        Self(Arc::new(|| {}))
    }

    /// One that sends the app's event loop one event until the app has looked.
    #[cfg(not(target_os = "android"))]
    fn new(proxy: EventLoopProxy<()>) -> (Self, Arc<AtomicBool>) {
        let proxy = Mutex::new(proxy);
        Self::once(move || {
            let proxy = proxy.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = proxy.send_event(());
        })
    }

    /// One that calls `send` once until the app has looked.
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
    /// The console's own settings, which come after those that every app has. There can be any
    /// number of them: the menu scrolls.
    pub settings: &'static [Setting],
    /// What `--help` says of the keys, gamepads and whatever else is the console's own.
    pub help: &'static str,
    /// Turns a console on with a game, and these values of its settings.
    pub load: Load,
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

    /// The last frame's sound, left and right in turn.
    fn sound(&self) -> &[i16];

    /// How many samples a second has for each side. It stays the same while the console is on.
    fn sound_rate(&self) -> f64;

    /// How many frames a second has now.
    fn frame_rate(&self) -> f64;

    /// Changes one of the console's own settings, by its place in their list. It is not called
    /// for those that wait for a reset.
    fn set(&mut self, setting: usize, value: i32);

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

    /// The player's own save for a port as it is now, if the console has one there: what a memory
    /// card or a Controller Pak keeps. It is kept for a port that the console asked
    /// [`Start::card`] for, and is part of a state, as the battery is.
    fn card(&self, _port: usize) -> Option<&[u8]> {
        None
    }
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
const NO_GAMEPAD: Duration = Duration::from_millis(100);
/// How often a save that changed is written, in frames.
const KEEP_EVERY: u64 = 120;
/// How many frames are run for each one shown, when they go fast.
const FAST: u32 = 4;
/// The status of a run that ended after the game stopped with an error.
const STOPPED: u8 = 3;

/// How the names of discs can end.
const DISCS: [&str; 2] = ["cue", "chd"];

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
}

/// One core as a front end takes it: what it is, and how its games are opened.
#[derive(Clone, Copy)]
pub struct Core {
    /// What the core is.
    pub emulator: &'static Emulator,
    /// How its games are opened.
    pub opens: Opens,
}

impl Opens {
    fn games(self) -> Games {
        match self {
            Self::Files => Games::Files,
            Self::Discs(_) => Games::Discs,
            Self::Paths(_) => Games::Paths,
        }
    }
}

/// What the console is turned on with.
enum Game {
    File(Vec<u8>),
    /// It is opened each time.
    Disc(PathBuf, LoadDisc),
    /// The console opens it, each time.
    Path(PathBuf, LoadPath),
}

impl Game {
    fn read(path: &Path, emulator: &Emulator, opens: Opens) -> Result<Self, String> {
        let end = path.extension().unwrap_or_default();
        match opens {
            Opens::Discs(load)
                if DISCS.iter().any(|disc| end.eq_ignore_ascii_case(disc))
                    || Disc::is_in_zip(path) =>
            {
                Ok(Self::Disc(path.into(), load))
            }
            Opens::Paths(load) => {
                if !emulator.files.iter().any(|kind| end.eq_ignore_ascii_case(kind)) {
                    let kinds = emulator.files.join(" or .");
                    return Err(format!("{} is not a .{kinds} file", path.display()));
                }
                forge_disc::opened::open(path)
                    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                Ok(Self::Path(path.into(), load))
            }
            _ => files::read_game(path, emulator.files).map(Self::File),
        }
    }

    fn turn_on(&self, emulator: &Emulator, start: &Start) -> Result<Box<dyn Console>, String> {
        match self {
            Self::File(game) => (emulator.load)(game, start),
            Self::Disc(path, load) => {
                let disc =
                    Disc::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                load(disc, start)
            }
            Self::Path(path, load) => load(path, start),
        }
    }
}

/// Which of the saves that are kept as files it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    /// The game's own.
    Battery,
    /// The player's own for a port.
    Card(usize),
}

/// A save that is kept as a file.
struct Kept {
    which: Which,
    file: Battery,
}

/// What a console has now of a save.
fn kept_now(console: &dyn Console, which: Which) -> Option<&[u8]> {
    match which {
        Which::Battery => console.battery(),
        Which::Card(port) => console.card(port),
    }
}

/// The saves that are kept for a console that was just turned on, with those that were kept
/// before it where it still has them. `save` is where its game's save is.
fn keep_saves(
    console: &mut dyn Console,
    asked: Asked,
    save: PathBuf,
    mut before: Vec<Kept>,
) -> Result<Vec<Kept>, String> {
    let mut take = |which| {
        let at = before.iter().position(|kept| kept.which == which)?;
        Some(before.swap_remove(at).file)
    };
    let mut kept = Vec::new();
    if let Some(now) = console.battery().map(<[u8]>::to_vec) {
        let file = match (take(Which::Battery), asked.battery) {
            (Some(file), _) => file,
            (None, Some((path, given))) => Battery::read_before(path, given.unwrap_or(now)),
            (None, None) => Battery::open(save, &now, |kept| console.load_battery(kept))?,
        };
        kept.push(Kept { which: Which::Battery, file });
    }
    for (port, asked) in asked.cards.into_iter().enumerate() {
        if let (Some((path, given)), Some(now)) = (asked, console.card(port)) {
            let which = Which::Card(port);
            let given = given.unwrap_or_else(|| now.to_vec());
            let file = take(which).unwrap_or_else(|| Battery::read_before(path, given));
            kept.push(Kept { which, file });
        }
    }
    Ok(kept)
}

/// What a player holds that the game does not see.
#[derive(Clone, Copy, Debug, Default)]
struct Hidden {
    buttons: u32,
    /// The ways of the axes, as [`Input::ways`] has them.
    ways: u8,
}

pub(crate) struct App {
    options: Options,
    /// The game's name.
    name: String,
    data_dir: PathBuf,
    game: Game,
    console: Box<dyn Console>,
    emulator: &'static Emulator,
    /// The game's save, and the player's own for the ports.
    kept: Vec<Kept>,
    slots: Slots,
    /// The game's id.
    id: String,
    slot: usize,
    /// What is used now, and what the file has: the command line changes only the first.
    settings: Settings,
    saved: Settings,
    /// The console's own settings when it was turned on.
    turned_on_with: Vec<i32>,
    controls: Controls,
    menu: Menu,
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
    /// Which gamepad each player has.
    players: [Option<PadId>; PLAYERS],
    /// Which players the console was told are plugged in.
    plugged: [bool; PLAYERS],
    /// Whether the console's controllers rumble.
    rumbles: bool,
    rumble: Rumble,
    /// How the console keeps time.
    pace: Pace,
    /// What a console that runs by itself is turned on with, and whether it woke the app.
    waker: Waker,
    woken: bool,
    /// Whether the waker has sent an event that the app has not had.
    pending: Arc<AtomicBool>,
    /// The console's buttons that say how far they are pressed.
    analog: &'static [usize],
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
    next: Instant,
    frames: u64,
    late: u64,
    fast: bool,
    quit: bool,
    failed: bool,
    /// Why the game stopped, if it did. No frames are run then.
    stopped: Option<String>,
    /// Keeps the screen awake while the game runs.
    pub(crate) awake: crate::awake::Awake,
}

impl App {
    /// What each player holds.
    fn input(&self) -> [Input; PLAYERS] {
        let mut input = [Input::default(); PLAYERS];
        input[0] = self.controls.keyboard(&self.keys);
        for (input, id) in input.iter_mut().zip(self.players) {
            if let Some(pad) =
                id.and_then(|id| self.gamepads.with(id, |pad| self.controls.gamepad(pad)))
            {
                *input = input.with(pad);
            }
        }
        input
    }

    /// What the game sees of what is held: not what was the menu's.
    fn seen(&mut self) -> [Input; PLAYERS] {
        let mut input = self.input();
        let axes = self.controls.has_axes();
        if std::mem::take(&mut self.hide) {
            for (hidden, input) in self.hidden.iter_mut().zip(&input) {
                let ways = if axes { input.ways() } else { 0 };
                *hidden = Hidden { buttons: input.buttons, ways };
            }
        }
        for (hidden, input) in self.hidden.iter_mut().zip(&mut input) {
            hidden.buttons &= input.buttons;
            input.buttons &= !hidden.buttons;
            for (pressure, &button) in input.pressure.iter_mut().zip(self.analog) {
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
        if self.stopped.is_some() {
            return;
        }
        let seen = self.seen();
        let dot = self.mouse.at.zip(self.video.as_ref()).map(|(at, video)| video.dot_at(at));
        self.console.set_pointer(self.mouse.frame(dot));
        let keys = self.console.keys();
        if !keys.is_empty() {
            self.console.set_keys(controls::held_keys(keys, &self.keys));
        }
        let fast = self.fast && self.pace == Pace::Steps;
        for _ in 0..if fast { FAST } else { 1 } {
            if let Err(why) = self.console.step(&seen) {
                return self.stop(why);
            }
        }
        let own = self.pace == Pace::Own;
        if !own {
            self.frames += 1;
        }
        self.rumble();
        if let Some(audio) = &mut self.audio {
            audio.play(self.console.sound());
        }
        let Some(new) = self.take_picture() else { return };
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
            self.frames += 1;
        }
        if self.rate.frame(Instant::now()) {
            // For timing runs where nobody sees the picture (`--log debug`).
            log::debug!(target: "video", "{} FPS, {} frames", self.rate.fps, self.frames);
            if let Some(video) = &self.video {
                video.set_title(&basics::window_title(
                    self.emulator.name,
                    &self.name,
                    self.rate.fps,
                ));
            }
        }
        self.update_overlay();
        if let Some(video) = &self.video {
            video.show();
        }
        if self.options.screenshot_at == Some(self.frames) {
            self.screenshot();
        }
        if self.frames.is_multiple_of(KEEP_EVERY) {
            self.keep_saves();
        }
    }

    /// Lets each player's gamepad rumble as the console says, if it does, and nobody turned it
    /// off.
    fn rumble(&mut self) {
        if !self.rumbles || !self.settings.is_on(settings::rumble(self.emulator.settings)) {
            return;
        }
        if !self.gamepads.any() {
            return;
        }
        for (player, id) in self.players.into_iter().enumerate() {
            let motors = self.console.motors(player);
            self.rumble.set(self.gamepads.gilrs(), player, id, motors);
        }
    }

    /// The game has stopped with an error. Nothing runs until a state is loaded or it is reset.
    fn stop(&mut self, why: String) {
        log::error!(target: "core", "the game stopped: {why}");
        self.rumble.stop();
        self.say(format!("Stopped: {why}"));
        self.menu.set_status([("Title", self.name.clone()), ("Error", why.clone())]);
        self.stopped = Some(why);
        self.console.run(false);
        if let Some(audio) = &self.audio {
            audio.pause(true);
        }
        // Nobody is there to see it.
        if self.options.frames.is_some() {
            self.quit = true;
        } else if !self.menu.is_open() {
            self.toggle_menu();
        }
    }

    /// The game can go on again.
    fn go_on(&mut self) {
        if self.stopped.take().is_some() {
            self.menu.set_status([("Title", self.name.clone()), self.console.about()]);
            if let Some(audio) = &self.audio {
                audio.pause(self.menu.is_open());
            }
            if !self.menu.is_open() {
                self.console.run(true);
            }
        }
    }

    /// Tells the console which players are plugged in: all of them, or what changed.
    fn plug(&mut self, all: bool) {
        let now: [bool; PLAYERS] =
            std::array::from_fn(|player| player == 0 || self.players[player].is_some());
        for (player, (&now, before)) in now.iter().zip(self.plugged).enumerate() {
            if all || now != before {
                self.console.plug(player, now);
            }
        }
        self.plugged = now;
    }

    /// Has the console put its picture on the screen, whose size and shape can have changed,
    /// and says whether it put a new one there, or `None` when it could not.
    fn take_picture(&mut self) -> Option<bool> {
        let mut screen = Screen::new(self.video.as_mut(), &mut self.memory, &mut self.scratch);
        let presented = self.console.present(&mut screen);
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

    /// The picture has this size now. Its shape can have changed too.
    fn set_size(&mut self, size: (u32, u32)) {
        if let Some(video) = &mut self.video {
            video.set_shape(self.settings.shape(self.console.square()));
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

    /// Brings what is over the picture up to date, and says whether it changed.
    fn update_overlay(&mut self) -> bool {
        let Some(video) = &mut self.video else { return false };
        let fps = self.settings.is_on(SHOW_FPS).then_some(self.rate.fps);
        let now = Instant::now();
        let line = match &self.stopped {
            Some(why) if !self.line.is_saying(now) => format!("Stopped: {why}"),
            _ => self.line.text(now, fps),
        };
        match self.overlay.update(&mut self.menu, &line, video.overlay_size()) {
            Change::None => return false,
            Change::Hide => video.set_overlay(None),
            Change::Show(pixels, size) => video.set_overlay(Some((pixels, size))),
        }
        true
    }

    /// Shows what has changed while the game is paused.
    fn refresh(&mut self) {
        if (self.menu.is_open() || self.stopped.is_some())
            && self.update_overlay()
            && let Some(video) = &self.video
        {
            video.show();
        }
    }

    /// Shows the last picture again, as the window has changed.
    fn redraw(&mut self) {
        self.update_overlay();
        if let Some(video) = &self.video {
            video.show();
        }
    }

    fn say(&mut self, what: impl Into<String>) {
        self.line.say(what, Instant::now());
    }

    /// Writes the saves that have changed.
    fn keep_saves(&mut self) {
        for kept in &mut self.kept {
            if let Some(now) = kept_now(&*self.console, kept.which) {
                kept.file.keep(now);
            }
        }
    }

    /// Writes one of the app's own files.
    fn keep(&mut self, name: &str, text: &str) {
        if let Err(e) = files::replace(&self.data_dir.join(name), text.as_bytes()) {
            log::warn!(target: "app", "cannot write {name}: {e}");
            self.say(format!("cannot write {name}"));
        }
    }

    fn poll_gamepads(&mut self) {
        let mut toggle = false;
        // A button that was just made one of the console's is not a press in the menu as well.
        let mut taken = false;
        let mut held = 0;
        let listens = self.menu.listens().filter(|&(_, device)| device == 0);
        let mut pressed = None;
        let before = self.players;
        while let Some((id, event)) = self.gamepads.next_event() {
            match event {
                PadEvent::Pressed(PadButton::Mode) => toggle = !toggle,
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
        let (nav, players) = (self.nav, &mut self.players);
        self.gamepads.each(|id, pad| {
            held |= basics::gamepad_nav(pad, nav);
            if !players.contains(&Some(id))
                && let Some(free) = players.iter_mut().find(|p| p.is_none())
            {
                *free = Some(id);
            }
        });
        if self.players != before {
            self.plug(false);
        }
        if let (Some((control, _)), Some(to)) = (listens, pressed) {
            taken = true;
            if self.controls.set_pad(control, to) {
                self.controls_changed();
            }
        }
        // It is told what is held while the menu is closed, too.
        let since = self.navigated.elapsed();
        self.navigated = Instant::now();
        self.nav = held;
        let press = self.navigator.update(held, since);
        if toggle {
            self.toggle_menu();
        } else if let Some(press) = press
            && !taken
        {
            self.press(press);
        }
    }

    fn toggle_menu(&mut self) {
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
        self.keep_saves();
        self.rumble.stop();
        if let Some(audio) = &self.audio {
            audio.pause(true);
        }
        self.console.run(false);
        self.refresh();
    }

    fn show_slots(&mut self) {
        self.menu.set_slots(self.slots.shown(), "");
    }

    /// The menu has closed, and the game goes on.
    fn resume(&mut self) {
        self.hide = true;
        self.mouse.forget();
        self.next = Instant::now();
        self.rate.restart(self.next);
        if let Some(audio) = &self.audio {
            audio.pause(self.stopped.is_some());
        }
        if self.stopped.is_none() {
            self.console.run(true);
        }
    }

    fn press(&mut self, press: Press) {
        let was_open = self.menu.is_open();
        let outcome = self.menu.press(press);
        if was_open && !self.menu.is_open() {
            self.resume();
        }
        match outcome {
            Outcome::None | Outcome::Closed | Outcome::Listen(..) => {}
            Outcome::Changed(setting, value) => self.set(setting, value),
            Outcome::Save(slot) => {
                self.slot = slot;
                self.save_state();
            }
            Outcome::Load(slot) => {
                self.slot = slot;
                self.load_state();
            }
            Outcome::Do(RESET) => self.reset(),
            Outcome::Do(QUIT) => self.quit = true,
            Outcome::Do(_) => {}
            Outcome::DefaultControls => {
                self.controls = self.default_controls();
                self.controls_changed();
            }
        }
        self.refresh();
    }

    fn default_controls(&self) -> Controls {
        Controls::new(self.emulator.name, self.emulator.buttons, self.console.axes())
    }

    fn controls_changed(&mut self) {
        self.menu.heard();
        self.menu.set_controls(self.controls.shown());
        let text = self.controls.write();
        self.keep("controls.txt", &text);
    }

    /// Changes a setting, and keeps it.
    fn set(&mut self, setting: usize, value: i32) {
        // What it excludes goes off first, so that the console never has both
        if value != 0 {
            for other in settings::excluded(self.emulator.settings, setting) {
                if self.settings.0[other] != 0 {
                    self.menu.set_value(other, 0);
                    self.set(other, 0);
                }
            }
        }
        self.settings.0[setting] = value;
        self.apply(setting);
        if self.saved.0[setting] != value {
            self.saved.0[setting] = value;
            let text = self.saved.write(self.emulator.settings, self.rumbles);
            self.keep("settings.txt", &text);
        }
    }

    fn apply(&mut self, setting: usize) {
        let value = self.settings.0[setting];
        let rumble = settings::rumble(self.emulator.settings);
        match (setting, &mut self.video, &mut self.audio) {
            (FULLSCREEN, Some(video), _) => video.set_fullscreen(value != 0),
            (SHAPE, Some(video), _) => {
                video.set_shape(self.settings.shape(self.console.square()));
                self.redraw();
            }
            (VSYNC, Some(video), _) => video.set_vsync(value != 0),
            (VOLUME, _, Some(audio)) => audio.set_volume(value as u8),
            (s, ..) if s == rumble => {
                if value == 0 {
                    self.rumble.stop();
                }
                self.console.set_rumble(value != 0);
            }
            (OWN.., ..) if setting < rumble => self.apply_own(setting - OWN, value),
            _ => {}
        }
    }

    fn apply_own(&mut self, own: usize, value: i32) {
        if self.emulator.settings[own].at_reset {
            self.say("This is used after a reset");
        } else {
            self.console.set(own, value);
        }
    }

    /// Whether a setting that the console cannot change while it runs has another value now.
    fn waits_for_reset(&self) -> bool {
        let own = self.settings.own(self.emulator.settings);
        let changed = own.iter().zip(&self.turned_on_with).map(|(now, then)| now != then);
        let mut settings = self.emulator.settings.iter().zip(changed);
        settings.any(|(setting, changed)| setting.at_reset && changed)
    }

    /// The menu's reset: the console's reset button, or else it is turned off and on.
    fn reset(&mut self) {
        if self.stopped.is_some() || self.waits_for_reset() || !self.console.reset() {
            self.turn_on_again();
        }
    }

    /// The key for the console's reset button. It never turns the console off, as a key can be
    /// pressed by mistake.
    fn press_reset(&mut self) {
        if self.stopped.is_none() && self.console.reset() {
            log::info!(target: "core", "reset");
            self.say("Reset");
        } else {
            self.say("Reset game is in the menu");
        }
    }

    /// Turns the console off and on. What it keeps stays. The sound's rate can be another one,
    /// as the settings that waited are used.
    fn turn_on_again(&mut self) {
        self.keep_saves();
        let now = Now {
            battery: self.console.battery().map(<[u8]>::to_vec),
            cards: std::array::from_fn(|port| self.console.card(port).map(<[u8]>::to_vec)),
        };
        let own = self.settings.own(self.emulator.settings).to_vec();
        let start = Start::new(&own, &self.data_dir, Some(now.clone()), self.waker.clone());
        // A console that runs by itself can be on only once.
        let off = self.pace == Pace::Own;
        if off {
            self.rumble.stop();
            self.console.turn_off();
        }
        let mut console = match self.game.turn_on(self.emulator, &start) {
            Ok(console) => console,
            Err(e) if off => return self.stop(format!("it cannot be turned on again: {e}")),
            Err(e) => return self.say(e),
        };
        let asked = start.asked();
        if asked.battery.is_none()
            && let Some(kept) = &now.battery
        {
            console.load_battery(kept);
        }
        let save = self.data_dir.join("saves").join(format!("{}.sav", self.id));
        let before = std::mem::take(&mut self.kept);
        self.kept = match keep_saves(&mut *console, asked, save, before) {
            Ok(kept) => kept,
            Err(e) => return self.say(e),
        };
        let rate = self.console.sound_rate();
        self.rumble.stop();
        // The old console stops before the new one has the window and the sound.
        drop(std::mem::replace(&mut self.console, console));
        self.turned_on_with = own;
        self.pace = self.console.pace();
        self.analog = self.console.analog();
        self.controls = self.controls.clone().with_analog(self.analog);
        if let Some(title) = self.console.title() {
            self.name = title;
        }
        self.rumbles = self.console.rumbles();
        if self.rumbles {
            let on = self.settings.is_on(settings::rumble(self.emulator.settings));
            self.console.set_rumble(on);
        }
        self.stopped = None;
        self.menu.set_status([("Title", self.name.clone()), self.console.about()]);
        self.plug(true);
        if self.console.sound_rate() != rate && self.audio.is_some() {
            self.audio = open_device(&*self.console, &self.settings);
        }
        if let Some(audio) = &self.audio {
            audio.pause(self.menu.is_open());
            self.console.sound_feed(audio.feed());
        }
        if self.menu.is_open() {
            self.console.run(false);
        }
    }

    fn save_state(&mut self) {
        let slot = self.slot;
        let state = match (&self.stopped, self.slots.files()) {
            (Some(_), _) => Err("the game has stopped".to_owned()),
            (None, Err(e)) => Err(format!("there is no folder for its files: {e}")),
            (None, Ok(files)) => self.console.save_into(&files),
        };
        let saved = state.and_then(|(state, needs)| {
            let (size, rgba) = self.shown_picture();
            let slots = &self.slots;
            slots.save_with(slot, &state, size, &rgba, &needs).map_err(|e| e.to_string())
        });
        match saved {
            Ok(()) => {
                log::info!(target: "state", "state saved to slot {slot}");
                self.say(format!("Saved to slot {slot}"));
            }
            Err(e) => {
                log::warn!(target: "state", "slot {slot} not saved: {e}");
                self.say(format!("Slot {slot} not saved: {e}"));
            }
        }
        // They are read from the disk, so only when they are seen.
        if self.menu.is_open() {
            self.show_slots();
        }
    }

    /// Goes on from a state, and says whether a save that is kept was another. Those are the
    /// state's from now on, as the game works with that memory too, and each one from before
    /// is copied beside itself first.
    fn go_on_from(&mut self, state: &[u8], files: Option<&Path>) -> Result<bool, String> {
        let before: Vec<Option<Vec<u8>>> = (self.kept.iter())
            .map(|kept| kept_now(&*self.console, kept.which).map(<[u8]>::to_vec))
            .collect();
        let cannot_keep = |e: std::io::Error| format!("the save cannot be kept: {e}");
        // A console that has stopped may have no state to go back to, so the saves are copied
        // before. One without saves that are kept needs none.
        let undo = match self.stopped {
            None if !self.kept.is_empty() => {
                self.console.save().ok().filter(|undo| !undo.is_empty())
            }
            _ => None,
        };
        if undo.is_none() {
            for (kept, before) in self.kept.iter().zip(&before) {
                if let Some(before) = before {
                    kept.file.back_up(before).map_err(cannot_keep)?;
                }
            }
        }
        self.console.load_from(state, files)?;
        let mut differs = false;
        for (kept, before) in self.kept.iter().zip(&before) {
            let Some(before) = before else { continue };
            if kept_now(&*self.console, kept.which) == Some(before) {
                continue;
            }
            differs = true;
            if let Some(undo) = &undo
                && let Err(e) = kept.file.back_up(before)
            {
                self.console.load_state(undo)?;
                return Err(cannot_keep(e));
            }
        }
        self.go_on();
        self.plug(true);
        Ok(differs)
    }

    fn load_state(&mut self) {
        let slot = self.slot;
        let files = self.slots.files().ok();
        match self.slots.load(slot).and_then(|state| self.go_on_from(&state, files.as_deref())) {
            Ok(differs) => {
                log::info!(target: "state", "state loaded from slot {slot}");
                let note = if differs { " (saved games differ)" } else { "" };
                self.say(format!("Loaded slot {slot}{note}"));
                // It is seen behind the menu too.
                if let Some((size, rgba)) = self.slots.picture(slot) {
                    match &mut self.video {
                        Some(video) => {
                            video.set_pixels(size, &rgba);
                            video.show();
                        }
                        None => self.memory = rgba,
                    }
                    self.set_size(size);
                }
            }
            Err(why) => {
                log::warn!(target: "state", "slot {slot} not loaded: {why}");
                self.say(format!("Slot {slot}: {why}"));
            }
        }
    }

    fn choose_slot(&mut self, forward: bool) {
        self.slot = basics::step_slot(self.slot, forward);
        self.say(basics::slot_message(self.slot, self.slots.is_used(self.slot)));
    }

    /// Saves what is in the window: the picture, and what is over it.
    fn screenshot(&mut self) {
        let Some((size, rgb)) = self.video.as_ref().and_then(Video::capture) else { return };
        let default = || self.data_dir.join("screenshots");
        let folder = self.options.screenshot_dir.clone().unwrap_or_else(default);
        let name = format!("{}-{}-{:06}", self.emulator.name, &self.id[..8], self.frames);
        match files::screenshot(&folder, &name, size, &rgb) {
            Ok(path) => log::info!(target: "app", "screenshot {}", path.display()),
            Err(e) => {
                log::warn!(target: "app", "no screenshot: {e}");
                self.say("No screenshot");
            }
        }
    }

    fn toggle_fullscreen(&mut self) {
        let full = i32::from(!self.video.as_ref().is_some_and(Video::is_fullscreen));
        self.set(FULLSCREEN, full);
        self.menu.set_value(FULLSCREEN, full);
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
        }
        self.refresh();
    }

    fn key(&mut self, key: KeyCode, pressed: bool, repeat: bool) {
        let listens = self.menu.listens();
        let action = basics::action(key, self.modifiers).filter(|_| listens.is_none());
        // What is held is followed in the menu too, so that it can be hidden after it. The
        // game never sees a press that is the app's.
        if !repeat {
            self.keys.retain(|held| *held != key);
            if pressed && action.is_none() {
                self.keys.push(key);
            }
            if key == KeyCode::Tab {
                self.fast = pressed;
                if pressed && self.pace == Pace::Own {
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
            } else if device == 1 && self.controls.set_key(control, key) {
                self.controls_changed();
            }
            return self.refresh();
        }
        if let Some(action) = action {
            if !repeat {
                self.act(action);
            }
        } else if self.menu.is_open()
            && let Some(press) = basics::menu_press(key)
        {
            let moves = matches!(press, Press::Up | Press::Down | Press::Left | Press::Right);
            if moves || !repeat {
                self.press(press);
            }
        }
    }

    /// The program's status when it ends.
    fn status(&self) -> u8 {
        if self.stopped.is_some() { STOPPED } else { u8::from(self.failed) }
    }
}

/// What the app does next, after a turn of its loop.
#[cfg(not(target_os = "android"))]
pub(crate) enum Turn {
    /// The game ends.
    End,
    /// It waits until then, or an event.
    Until(Instant),
    /// It has no window yet.
    NoWindow,
}

#[cfg(not(target_os = "android"))]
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
            }
            WindowEvent::CursorLeft { .. } => self.mouse.at = None,
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                match button {
                    MouseButton::Left if !self.console.uses_mouse() => {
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
            WindowEvent::ModifiersChanged(new) => self.modifiers = new.state(),
            // Keys that are let go in another window are never heard of here.
            WindowEvent::Focused(false) => {
                self.keys.clear();
                self.mouse.let_go();
                self.fast = false;
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(key) = event.physical_key {
                    self.key(key, event.state == ElementState::Pressed, event.repeat);
                }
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
        Turn::Until(self.next)
    }

    /// **Takes a window that is there already**, a front end's, for the game. It gives it back
    /// with [`App::give_back`].
    pub(crate) fn take_window(&mut self, mut video: Video) {
        video.set_title(&format!("{} - {}", self.name, self.emulator.name));
        video.set_pixels(self.size, &self.memory);
        self.video = Some(video);
        self.apply(SHAPE);
        self.apply(VSYNC);
        self.next = Instant::now();
        // The press that chose the game in the front end is not the game's.
        self.hide = true;
    }

    /// Ends the game: keeps its saves, stops its rumble and gives the window back, and says why
    /// it stopped, if it did.
    pub(crate) fn give_back(mut self) -> (Option<Video>, Option<String>) {
        self.keep_saves();
        self.rumble.stop();
        let stopped = self.stopped.take();
        let mut video = self.video.take();
        if let Some(video) = &mut video {
            video.set_overlay(None);
            video.set_shape(None);
        }
        // The console stops before the sound device that it pushes to.
        drop(self);
        (video, stopped)
    }
}

/// **Opens a game in a core** with the command line's arguments (the game first), for a front
/// end's window ([`App::take_window`]).
#[cfg(not(target_os = "android"))]
pub(crate) fn open_for(
    core: Core,
    args: impl IntoIterator<Item = std::ffi::OsString>,
    waker: (Waker, Arc<AtomicBool>),
) -> Result<App, String> {
    let options = match args::parse(args)? {
        Command::Run(options) => options,
        _ => return Err("no game was given".into()),
    };
    log::set_max_level(options.log.max(log::max_level()));
    open(core.emulator, core.opens, options, true, Some(waker))
}

#[cfg(not(target_os = "android"))]
impl ApplicationHandler for App {
    /// A console that runs by itself has a new picture.
    fn user_event(&mut self, _: &ActiveEventLoop, (): ()) {
        self.woke();
    }

    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.video.is_some() {
            return;
        }
        let title = format!("{} - {}", self.name, self.emulator.name);
        match Video::new(events, &title, self.size, self.settings.is_on(FULLSCREEN)) {
            Ok(mut video) => {
                // The picture that was there before the window.
                video.set_pixels(self.size, &self.memory);
                self.video = Some(video);
                self.apply(SHAPE);
                self.apply(VSYNC);
            }
            Err(e) => {
                eprintln!("{}: cannot open a window: {e}", self.emulator.name);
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

impl App {
    /// Runs what is due now, if there is a window, and says whether the app goes on. The next
    /// turn is due at `next`.
    fn tick(&mut self) -> bool {
        if self.video.is_none() {
            return true;
        }
        let now = Instant::now();
        let woken = std::mem::take(&mut self.woken);
        if now >= self.next || woken {
            let frame = Duration::from_secs_f64(1.0 / self.console.frame_rate());
            self.poll_gamepads();
            if self.menu.is_open() || self.stopped.is_some() {
                // A text that does not fit scrolls.
                self.menu.tick(now.saturating_duration_since(self.ticked));
                self.ticked = now;
                self.refresh();
                let gamepad = self.players.iter().any(Option::is_some);
                self.next = now + if gamepad { frame } else { NO_GAMEPAD };
            } else if self.pace == Pace::Own {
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
        // The screen stays awake while the game runs, and not while it waits in the menu.
        let waits = self.menu.is_open() || self.stopped.is_some() || self.quit;
        self.awake.set(!waits && self.options.frames.is_none());
        !(self.quit || self.options.frames.is_some_and(|last| self.frames >= last))
    }
}

/// Opens the sound device, or says why there is none. A console that runs by itself is given
/// where to push its sound.
fn open_audio(console: &mut dyn Console, settings: &Settings) -> Option<Audio> {
    let audio = open_device(console, settings)?;
    console.sound_feed(audio.feed());
    Some(audio)
}

fn open_device(console: &dyn Console, settings: &Settings) -> Option<Audio> {
    if !crate::basics::sound_allowed() {
        return None;
    }
    Audio::open_stereo(console.sound_rate(), settings.0[VOLUME] as u8)
        .map_err(|e| log::warn!(target: "app", "no sound: {e}"))
        .ok()
}

/// Turns the console on, with its files, settings and controls. `devices` is whether the sound
/// device and the gamepads are opened, and `waker` wakes the app's loop, if there is one, with
/// whether it was sent and not yet seen.
fn open(
    emulator: &'static Emulator,
    opens: Opens,
    options: Options,
    devices: bool,
    waker: Option<(Waker, Arc<AtomicBool>)>,
) -> Result<App, String> {
    let data_dir = options.data_dir.clone().or_else(|| files::default_data_dir(emulator.name));
    let data_dir = data_dir.ok_or("there is no home folder: use --data-dir")?;
    let game = Game::read(&options.game, emulator, opens)?;
    let text = std::fs::read_to_string(data_dir.join("settings.txt")).unwrap_or_default();
    let mut saved = Settings::read(emulator.settings, &text);
    // What the command line says is for this run only.
    let mut settings = saved.clone();
    if let Some(volume) = options.volume {
        settings.0[VOLUME] = volume.into();
    }
    if let Some(cpu) = &options.cpu {
        let (setting, value) = settings::cpu(emulator.settings, cpu)?;
        settings.0[setting] = value;
    }
    let (waker, pending) = waker.unwrap_or_else(|| (Waker::none(), Arc::default()));
    let start = Start::new(settings.own(emulator.settings), &data_dir, None, waker.clone());
    let mut console = game.turn_on(emulator, &start)?;
    let pace = console.pace();
    if pace == Pace::Own {
        // A console that runs by itself is shown in its own shape, which changes with its video
        // mode, unless the player chose another. VSync stays off, as for every console: with it,
        // a window that is hidden on Wayland gets no frames back, and the app would wait there.
        let name = settings::all(emulator.settings).nth(SHAPE).map(|s| s.name);
        if !settings::named(&text).any(|named| Some(named) == name) {
            saved.0[SHAPE] = 1;
            settings.0[SHAPE] = 1;
        }
    }
    let id = files::game_id(&console.data());
    let save = data_dir.join("saves").join(format!("{id}.sav"));
    let asked = start.asked();
    if let Some((path, _)) = &asked.battery
        && *path != save
    {
        log::warn!(target: "app", "the console asked for the save of other data than its own");
    }
    let kept = keep_saves(&mut *console, asked, save, Vec::new())?;
    let path = data_dir.join("controls.txt");
    let analog = console.analog();
    let defaults = Controls::new(emulator.name, emulator.buttons, console.axes());
    if !path.exists()
        && let Err(e) = files::replace(&path, defaults.write().as_bytes())
    {
        log::warn!(target: "app", "cannot write {}: {e}", path.display());
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let controls = defaults.read(&text).map_err(|e| format!("{}, {e}", path.display()))?;
    let controls = controls.with_analog(analog);
    let rumbles = console.rumbles();
    if rumbles {
        console.set_rumble(saved.is_on(settings::rumble(emulator.settings)));
    }
    if options.fullscreen && !saved.is_on(FULLSCREEN) {
        saved.0[FULLSCREEN] = 1;
        settings.0[FULLSCREEN] = 1;
        if let Err(e) = files::replace(
            &data_dir.join("settings.txt"),
            saved.write(emulator.settings, rumbles).as_bytes(),
        ) {
            log::warn!(target: "app", "cannot write settings.txt: {e}");
        }
    }
    let audio = if devices { open_audio(&mut *console, &settings) } else { None };
    // gilrs has no Android: the app reads its gamepads itself there (`android.rs`).
    let gilrs = (devices && !cfg!(target_os = "android") && crate::basics::gamepads_allowed())
        .then(|| Gilrs::new().map_err(|e| log::warn!(target: "app", "no gamepads: {e}")).ok())
        .flatten();
    let gamepads = Gamepads::new(gilrs);
    let stem = || options.game.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let name = console.title().unwrap_or_else(stem);
    let rows = settings::menu(emulator.settings, rumbles);
    let mut menu = Menu::new(emulator.name, &rows, &settings.0);
    menu.set_status([("Title", name.clone()), console.about()]);
    let (mut memory, mut scratch) = (Vec::new(), Vec::new());
    let mut screen = Screen::new(None, &mut memory, &mut scratch);
    console.present(&mut screen).map_err(|why| format!("there is no picture: {why}"))?;
    let size = screen.finish().map_or((0, 0), |shown| shown.size());
    menu.set_controls(controls.shown());
    menu.set_control_settings(settings::controls_rows(emulator.settings));
    let now = Instant::now();
    let mut app = App {
        name,
        slots: Slots::new(&data_dir, emulator.name, &id),
        id,
        data_dir,
        game,
        console,
        emulator,
        kept,
        slot: 0,
        turned_on_with: settings.own(emulator.settings).to_vec(),
        settings,
        saved,
        controls,
        menu,
        navigator: Navigator::default(),
        navigated: now,
        ticked: now,
        nav: 0,
        clicks: Clicks::default(),
        keys: Vec::new(),
        mouse: Mouse::default(),
        modifiers: ModifiersState::empty(),
        gamepads,
        players: [None; PLAYERS],
        plugged: [false; PLAYERS],
        rumbles,
        rumble: Rumble::default(),
        pace,
        waker,
        woken: false,
        pending,
        analog,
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
        next: now,
        frames: 0,
        late: 0,
        fast: false,
        quit: false,
        failed: false,
        stopped: None,
        awake: crate::awake::Awake::new(emulator.name, "Playing a game"),
        options,
    };
    app.plug(true);
    log::info!(target: "app", "{}", args::version(emulator));
    log::info!(target: "core", "running '{}' ({})", app.name, &app.id[..8]);
    if let Some(name) = app.options.state.clone() {
        // A slot's state has its files beside it, and a file's has them in it.
        let files = app.slots.files().ok().filter(|_| name.parse::<usize>().is_ok());
        match app.slots.load_named(&name).and_then(|state| app.go_on_from(&state, files.as_deref()))
        {
            Ok(_) => log::info!(target: "state", "started from the savestate {name}"),
            Err(why) => {
                log::warn!(target: "state", "--state {name}: {why}; starting from the beginning");
            }
        }
    }
    Ok(app)
}

#[cfg(not(target_os = "android"))]
fn start(emulator: &'static Emulator, opens: Opens, options: Options) -> Result<u8, String> {
    let events = EventLoop::new().map_err(|e| format!("there is no display: {e}"))?;
    let mut app = open(emulator, opens, options, true, Some(Waker::new(events.create_proxy())))?;
    let began = Instant::now();
    let result = events.run_app(&mut app);
    app.keep_saves();
    app.rumble.stop();
    if app.options.frames.is_some() {
        let pads = app.players.iter().flatten().count();
        eprintln!(
            "{}: {} frames in {:.2} s, {} late; sound {}, {} gamepad(s), OpenGL error {:?}",
            emulator.name,
            app.frames,
            began.elapsed().as_secs_f64(),
            app.late,
            app.audio.as_ref().map_or("off".into(), |a| format!("short {} times", a.short())),
            pads,
            app.video.as_ref().and_then(Video::error),
        );
    }
    if let Some(why) = &app.stopped {
        eprintln!("{}: the game stopped: {why}", emulator.name);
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
    run(emulator, Opens::Files)
}

/// [`main`] for a console that has discs too. A game can also be a `.cue` file, with the files
/// that it names beside it, a `.chd` file, or a `.zip` with one of them. `discs` turns the console on with one.
#[cfg(not(target_os = "android"))]
pub fn main_with_discs(emulator: &'static Emulator, discs: LoadDisc) -> ExitCode {
    run(emulator, Opens::Discs(discs))
}

/// [`main`] for a console whose games it opens itself, by their paths: those whose names end as
/// [`Emulator::files`] says. `open` turns the console on with one, each time; `Emulator::load` is
/// never called.
#[cfg(not(target_os = "android"))]
pub fn main_with_paths(emulator: &'static Emulator, open: LoadPath) -> ExitCode {
    run(emulator, Opens::Paths(open))
}

/// **Runs a core as its own program does**, with these arguments in place of the command line's
/// (the game first): for a program with several cores in it, such as a front end, which starts
/// itself again for each game.
#[cfg(not(target_os = "android"))]
pub fn main_core(core: Core, args: impl IntoIterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with(core.emulator, core.opens, args)
}

#[cfg(not(target_os = "android"))]
fn run(emulator: &'static Emulator, opens: Opens) -> ExitCode {
    run_with(emulator, opens, std::env::args_os().skip(1))
}

#[cfg(not(target_os = "android"))]
fn run_with(
    emulator: &'static Emulator,
    opens: Opens,
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> ExitCode {
    // An app that did not say what it is has its emulator's name, and no icon.
    crate::desktop::set(crate::desktop::App { id: emulator.name, icon: None, entry: None });
    let usage = || args::usage(emulator, opens.games());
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
        Ok(Command::Run(options)) => {
            logger::init(options.log);
            options.set_env();
            start(emulator, opens, options)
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

#[cfg(test)]
mod tests;
