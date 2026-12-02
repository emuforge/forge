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
//! A console with discs calls [`main_with_discs`], which opens them.
//!
//! When the program ends, its status is 0, 1 when the game did not start, 2 when the command
//! line is wrong, or 3 when the game stopped with an error ([`Console::step`]). With `--frames`,
//! such a stop ends it at once.
//!
//! A setting whose values are only known when the program runs, such as the names of the
//! machine's GPUs, has them in a list that `main` makes and leaks once (`Box::leak`), with the
//! [`Emulator`] that names it. A value that is kept is kept by its name, so a list that changes
//! later does not choose another one.

mod args;
mod controls;
mod mouse;
mod rumble;
mod settings;
mod start;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use forge_disc::Disc;
use forge_menu::{Menu, Navigator, Outcome, Press};
use gilrs::{Button as PadButton, EventType, GamepadId, Gilrs};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::WindowId;

use crate::audio::Audio;
use crate::basics::{self, Action, Clicks, Line, Rate};
use crate::files::{self, Battery};
use crate::logger;
use crate::overlay::{Change, Overlay};
use crate::screen::Screen;
use crate::slots::Slots;
use crate::video::Video;
use args::{Command, Options};
use controls::{CHOOSE, Controls, Source};
use mouse::Mouse;
use rumble::Rumble;
use settings::{FULLSCREEN, OWN, QUIT, RESET, SHAPE, SHOW_FPS, Settings, VOLUME, VSYNC};
use start::{Asked, Now};

pub use controls::{Axis, Button, DEAD_ZONE};
pub use forge_menu::Values;
pub use mouse::Pointer;
pub use settings::Setting;
pub use start::Start;

/// The most players that can have a gamepad.
pub const PLAYERS: usize = 4;

/// The most axes that a console's controller can have.
pub const AXES: usize = 4;

/// What one player holds in a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Input {
    /// A bit for each of the console's buttons, in the order of [`Emulator::buttons`].
    pub buttons: u32,
    /// Each of the console's axes ([`Console::axes`]), in their order, from -32767 to 32767,
    /// with up and right above zero. Those that it does not have are 0. The console scales
    /// them to its own controller's.
    pub axes: [i16; AXES],
}

impl Input {
    /// What two give together: the buttons of both, and the axes added, up to their ends.
    fn with(self, other: Self) -> Self {
        let mut axes = self.axes;
        for (axis, other) in axes.iter_mut().zip(other.axes) {
            *axis = axis.saturating_add(other).max(-i16::MAX);
        }
        Self { buttons: self.buttons | other.buttons, axes }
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

    /// A player's controller is plugged in or out. Before the first frame, it is told for each
    /// player, and then for each change, and again after a state is loaded or it is turned on
    /// again. The first player is always plugged in, as the keyboard is that one's. The others are
    /// while they have a gamepad.
    fn plug(&mut self, _player: usize, _plugged: bool) {}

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

/// What the console is turned on with.
enum Game {
    File(Vec<u8>),
    /// It is opened each time.
    Disc(PathBuf, LoadDisc),
}

impl Game {
    fn read(path: &Path, emulator: &Emulator, discs: Option<LoadDisc>) -> Result<Self, String> {
        let end = path.extension().unwrap_or_default();
        match discs {
            Some(load)
                if DISCS.iter().any(|disc| end.eq_ignore_ascii_case(disc))
                    || Disc::is_in_zip(path) =>
            {
                Ok(Self::Disc(path.into(), load))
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

struct App {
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
    gamepads: Option<Gilrs>,
    /// Which gamepad each player has.
    players: [Option<GamepadId>; PLAYERS],
    /// Which players the console was told are plugged in.
    plugged: [bool; PLAYERS],
    /// Whether the console's controllers rumble.
    rumbles: bool,
    rumble: Rumble,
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
}

impl App {
    /// What each player holds.
    fn input(&self) -> [Input; PLAYERS] {
        let mut input = [Input::default(); PLAYERS];
        input[0] = self.controls.keyboard(&self.keys);
        if let Some(gamepads) = &self.gamepads {
            for (input, id) in input.iter_mut().zip(self.players) {
                if let Some(pad) = id.and_then(|id| gamepads.connected_gamepad(id)) {
                    *input = input.with(self.controls.gamepad(&pad));
                }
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
        for _ in 0..if self.fast { FAST } else { 1 } {
            if let Err(why) = self.console.step(&seen) {
                return self.stop(why);
            }
        }
        self.frames += 1;
        self.rumble();
        if let Some(audio) = &mut self.audio {
            audio.play(self.console.sound());
        }
        if !self.take_picture() {
            return;
        }
        if self.rate.frame(Instant::now())
            && let Some(video) = &self.video
        {
            video.window.set_title(&basics::window_title(
                self.emulator.name,
                &self.name,
                self.rate.fps,
            ));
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
        let Some(gamepads) = &mut self.gamepads else { return };
        for (player, id) in self.players.into_iter().enumerate() {
            self.rumble.set(gamepads, player, id, self.console.rumble(player));
        }
    }

    /// The game has stopped with an error. Nothing runs until a state is loaded or it is reset.
    fn stop(&mut self, why: String) {
        log::error!(target: "core", "the game stopped: {why}");
        self.rumble.stop();
        self.say(format!("Stopped: {why}"));
        self.menu.set_status([("Title", self.name.clone()), ("Error", why.clone())]);
        self.stopped = Some(why);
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
    /// and says whether it could.
    fn take_picture(&mut self) -> bool {
        let mut screen = Screen::new(self.video.as_mut(), &mut self.memory, &mut self.scratch);
        let presented = self.console.present(&mut screen);
        let shown = screen.finish();
        match presented {
            Ok(()) => {
                if let Some(shown) = shown {
                    self.set_size(shown.size());
                }
                true
            }
            Err(why) => {
                self.stop(why);
                false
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
        if let Some(gamepads) = &mut self.gamepads {
            while let Some(event) = gamepads.next_event() {
                match event.event {
                    EventType::ButtonPressed(PadButton::Mode, _) => toggle = !toggle,
                    EventType::ButtonPressed(button, _) if listens.is_some() => {
                        pressed = pressed.or(Some(Source::Button(button)));
                    }
                    EventType::AxisChanged(axis, value, _)
                        if listens.is_some() && axis.is_stick() && value.abs() > CHOOSE =>
                    {
                        pressed = pressed.or(Some(Source::Stick(axis, value > 0.0)));
                    }
                    EventType::Disconnected => {
                        for player in self.players.iter_mut().filter(|p| **p == Some(event.id)) {
                            *player = None;
                        }
                    }
                    _ => {}
                }
            }
            for (id, pad) in gamepads.gamepads() {
                held |= basics::gamepad_nav(&pad, self.nav);
                if !self.players.contains(&Some(id))
                    && let Some(free) = self.players.iter_mut().find(|p| p.is_none())
                {
                    *free = Some(id);
                }
            }
        }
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
        let start = Start::new(&own, &self.data_dir, Some(now.clone()));
        let mut console = match self.game.turn_on(self.emulator, &start) {
            Ok(console) => console,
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
        self.console = console;
        self.turned_on_with = own;
        self.rumbles = self.console.rumbles();
        if self.rumbles {
            let on = self.settings.is_on(settings::rumble(self.emulator.settings));
            self.console.set_rumble(on);
        }
        self.stopped = None;
        self.menu.set_status([("Title", self.name.clone()), self.console.about()]);
        self.plug(true);
        if self.console.sound_rate() != rate && self.audio.is_some() {
            self.audio = open_audio(&*self.console, &self.settings);
        }
        if let Some(audio) = &self.audio {
            audio.pause(self.menu.is_open());
        }
    }

    fn save_state(&mut self) {
        let slot = self.slot;
        let state = match &self.stopped {
            Some(_) => Err("the game has stopped".to_owned()),
            None => self.console.save(),
        };
        let saved = state.and_then(|state| {
            let (size, rgba) = self.shown_picture();
            self.slots.save(slot, &state, size, &rgba).map_err(|e| e.to_string())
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
    fn go_on_from(&mut self, state: &[u8]) -> Result<bool, String> {
        let before: Vec<Option<Vec<u8>>> = (self.kept.iter())
            .map(|kept| kept_now(&*self.console, kept.which).map(<[u8]>::to_vec))
            .collect();
        let cannot_keep = |e: std::io::Error| format!("the save cannot be kept: {e}");
        // A console that has stopped may have no state to go back to, so the saves are copied
        // before.
        let undo = match self.stopped {
            None => self.console.save().ok().filter(|undo| !undo.is_empty()),
            Some(_) => None,
        };
        if undo.is_none() {
            for (kept, before) in self.kept.iter().zip(&before) {
                if let Some(before) = before {
                    kept.file.back_up(before).map_err(cannot_keep)?;
                }
            }
        }
        self.console.load_state(state)?;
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
        match self.slots.load(slot).and_then(|state| self.go_on_from(&state)) {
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

impl ApplicationHandler for App {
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
        match event {
            WindowEvent::CloseRequested => events.exit(),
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
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        if self.video.is_none() {
            return;
        }
        let now = Instant::now();
        if now >= self.next {
            let frame = Duration::from_secs_f64(1.0 / self.console.frame_rate());
            self.poll_gamepads();
            if self.menu.is_open() || self.stopped.is_some() {
                // A text that does not fit scrolls.
                self.menu.tick(now.saturating_duration_since(self.ticked));
                self.ticked = now;
                self.refresh();
                let gamepad = self.players.iter().any(Option::is_some);
                self.next = now + if gamepad { frame } else { NO_GAMEPAD };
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
        if self.quit || self.options.frames.is_some_and(|last| self.frames >= last) {
            return events.exit();
        }
        events.set_control_flow(ControlFlow::WaitUntil(self.next));
    }
}

/// Opens the sound device, or says why there is none.
fn open_audio(console: &dyn Console, settings: &Settings) -> Option<Audio> {
    Audio::open_stereo(console.sound_rate(), settings.0[VOLUME] as u8)
        .map_err(|e| log::warn!(target: "app", "no sound: {e}"))
        .ok()
}

/// Turns the console on, with its files, settings and controls. `devices` is whether the sound
/// device and the gamepads are opened.
fn open(
    emulator: &'static Emulator,
    discs: Option<LoadDisc>,
    options: Options,
    devices: bool,
) -> Result<App, String> {
    let data_dir = options.data_dir.clone().or_else(|| files::default_data_dir(emulator.name));
    let data_dir = data_dir.ok_or("there is no home folder: use --data-dir")?;
    let game = Game::read(&options.game, emulator, discs)?;
    let text = std::fs::read_to_string(data_dir.join("settings.txt")).unwrap_or_default();
    let mut saved = Settings::read(emulator.settings, &text);
    let start = Start::new(saved.own(emulator.settings), &data_dir, None);
    let mut console = game.turn_on(emulator, &start)?;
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
    let defaults = Controls::new(emulator.name, emulator.buttons, console.axes());
    if !path.exists()
        && let Err(e) = files::replace(&path, defaults.write().as_bytes())
    {
        log::warn!(target: "app", "cannot write {}: {e}", path.display());
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let controls = defaults.read(&text).map_err(|e| format!("{}, {e}", path.display()))?;
    let rumbles = console.rumbles();
    if rumbles {
        console.set_rumble(saved.is_on(settings::rumble(emulator.settings)));
    }
    if options.fullscreen && !saved.is_on(FULLSCREEN) {
        saved.0[FULLSCREEN] = 1;
        if let Err(e) = files::replace(
            &data_dir.join("settings.txt"),
            saved.write(emulator.settings, rumbles).as_bytes(),
        ) {
            log::warn!(target: "app", "cannot write settings.txt: {e}");
        }
    }
    let mut settings = saved.clone();
    if let Some(volume) = options.volume {
        settings.0[VOLUME] = volume.into();
    }
    let audio = if devices { open_audio(&*console, &settings) } else { None };
    let gamepads = if devices {
        Gilrs::new().map_err(|e| log::warn!(target: "app", "no gamepads: {e}")).ok()
    } else {
        None
    };
    let name = options.game.file_stem().unwrap_or_default().to_string_lossy().into_owned();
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
        options,
    };
    app.plug(true);
    log::info!(target: "app", "{}", args::version(emulator));
    log::info!(target: "core", "running '{}' ({})", app.name, &app.id[..8]);
    if let Some(name) = app.options.state.clone() {
        match app.slots.load_named(&name).and_then(|state| app.go_on_from(&state)) {
            Ok(_) => log::info!(target: "state", "started from the savestate {name}"),
            Err(why) => {
                log::warn!(target: "state", "--state {name}: {why}; starting from the beginning");
            }
        }
    }
    Ok(app)
}

fn start(
    emulator: &'static Emulator,
    discs: Option<LoadDisc>,
    options: Options,
) -> Result<u8, String> {
    let mut app = open(emulator, discs, options, true)?;
    let events = EventLoop::new().map_err(|e| format!("there is no display: {e}"))?;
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
    Ok(app.status())
}

/// Does all that the program does. Its `main` only calls this.
pub fn main(emulator: &'static Emulator) -> ExitCode {
    run(emulator, None)
}

/// [`main`] for a console that has discs too. A game can also be a `.cue` file, with the files
/// that it names beside it, a `.chd` file, or a `.zip` with one of them. `discs` turns the console on with one.
pub fn main_with_discs(emulator: &'static Emulator, discs: LoadDisc) -> ExitCode {
    run(emulator, Some(discs))
}

fn run(emulator: &'static Emulator, discs: Option<LoadDisc>) -> ExitCode {
    let usage = || args::usage(emulator, discs.is_some());
    let result = match args::parse(std::env::args_os().skip(1)) {
        Ok(Command::Help) => {
            print!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("{}", args::version(emulator));
            return ExitCode::SUCCESS;
        }
        Ok(Command::Run(options)) => {
            logger::init(options.log);
            start(emulator, discs, options)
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
