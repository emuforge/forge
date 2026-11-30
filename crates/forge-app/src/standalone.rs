//! The standalone mode: a window, sound, gamepads, the menu and a command line around any stepped
//! console. An emulator describes itself ([`Emulator`]), gives a [`Console`], and calls [`main`].
//! **It writes no app of its own.**
//!
//! Everything but the sound device's callback is on one thread. It wakes once a frame, at the
//! console's own rate. While the menu is open, it does so only to look at gamepads, and draws
//! only what has changed.
//!
//! A console can also have the mouse ([`Console::set_pointer`]) and more keys
//! ([`Console::keys`]), for devices that are not its controller. What they are is the console's
//! to say. One that has none of them needs nothing for it.
//!
//! A console with discs calls [`main_with_discs`], which opens them.

mod args;
mod controls;
mod mouse;
mod settings;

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
use crate::slots::Slots;
use crate::video::Video;
use args::{Command, Options};
use controls::Controls;
use mouse::Mouse;
use settings::{FULLSCREEN, OWN, QUIT, RESET, SHAPE, SHOW_FPS, Settings, VOLUME, VSYNC};

pub use controls::Button;
pub use forge_menu::Values;
pub use mouse::Pointer;
pub use settings::Setting;

/// The most players that can have a gamepad.
pub const PLAYERS: usize = 4;

/// Turns a console on with a game, and the values of its own settings.
pub type Load = fn(game: &[u8], settings: &[i32]) -> Result<Box<dyn Console>, String>;

/// The same with a disc. It is never read as a whole: the console asks it for sectors.
pub type LoadDisc = fn(disc: Disc, settings: &[i32]) -> Result<Box<dyn Console>, String>;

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
    /// The controller's buttons. At most 16.
    pub buttons: &'static [Button],
    /// The console's own settings, which come after those that every app has.
    pub settings: &'static [Setting],
    /// What `--help` says of the keys, gamepads and whatever else is the console's own.
    pub help: &'static str,
    /// Turns a console on with a game, and these values of its settings.
    pub load: Load,
}

/// A console that is on. It is a stepped core with a thin wrapper.
pub trait Console {
    /// The data of the game that its id is made from: all of it, without what a dumper added. For
    /// a disc, it is enough of it to tell discs apart, and the same from each kind of image.
    fn data(&self) -> Vec<u8>;

    /// What the menu says about the game: a name of at most six letters, and what it is.
    fn about(&self) -> (&'static str, String);

    /// Runs for one frame. `held` has a bit for each of the buttons, for each player.
    fn run_frame(&mut self, held: [u16; PLAYERS]);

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

    /// Puts the last picture into `rgba`, with four bytes for each dot, and gives its size.
    fn picture(&self, rgba: &mut Vec<u8>) -> (u32, u32);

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
    fn save_state(&mut self) -> Vec<u8>;

    /// Goes on from a state. One that cannot be used changes nothing.
    ///
    /// # Errors
    /// Why it cannot be used.
    fn load_state(&mut self, state: &[u8]) -> Result<(), String>;

    /// What has to be kept when the console is off, if there is anything.
    fn battery(&self) -> Option<&[u8]>;

    /// Puts that back, and says whether it fits.
    fn load_battery(&mut self, kept: &[u8]) -> bool;
}

/// How often the menu looks for new gamepads while there are none.
const NO_GAMEPAD: Duration = Duration::from_millis(100);
/// How often a save that changed is written, in frames.
const KEEP_EVERY: u64 = 120;
/// How many frames are run for each one shown, when they go fast.
const FAST: u32 = 4;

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

    fn turn_on(&self, emulator: &Emulator, settings: &[i32]) -> Result<Box<dyn Console>, String> {
        match self {
            Self::File(game) => (emulator.load)(game, settings),
            Self::Disc(path, load) => {
                let disc =
                    Disc::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                load(disc, settings)
            }
        }
    }
}

struct App {
    options: Options,
    /// The game's name.
    name: String,
    data_dir: PathBuf,
    game: Game,
    console: Box<dyn Console>,
    emulator: &'static Emulator,
    battery: Option<Battery>,
    slots: Slots,
    /// The game's id.
    id: String,
    slot: usize,
    /// What is used now, and what the file has: the command line changes only the first.
    settings: Settings,
    saved: Settings,
    controls: Controls,
    menu: Menu,
    navigator: Navigator,
    navigated: Instant,
    /// What gamepads held for the menu, when it was last looked at.
    nav: u8,
    clicks: Clicks,
    keys: Vec<KeyCode>,
    mouse: Mouse,
    modifiers: ModifiersState,
    gamepads: Option<Gilrs>,
    /// Which gamepad each player has.
    players: [Option<GamepadId>; PLAYERS],
    /// The buttons that the game does not see until they are let go, as they were the menu's.
    /// They are taken when the next frame begins.
    hidden: [u16; PLAYERS],
    hide: bool,
    audio: Option<Audio>,
    video: Option<Video>,
    rgba: Vec<u8>,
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
}

impl App {
    /// What each player holds.
    fn buttons(&self) -> [u16; PLAYERS] {
        let keys = self.keys.iter().fold(0, |all, &key| all | self.controls.key(key));
        let mut buttons = [keys, 0, 0, 0];
        if let Some(gamepads) = &self.gamepads {
            for (buttons, id) in buttons.iter_mut().zip(self.players) {
                if let Some(pad) = id.and_then(|id| gamepads.connected_gamepad(id)) {
                    *buttons |= self.controls.gamepad(&pad);
                }
            }
        }
        buttons
    }

    fn run_frame(&mut self) {
        let held = self.buttons();
        if std::mem::take(&mut self.hide) {
            self.hidden = held;
        }
        let mut seen = [0; PLAYERS];
        for i in 0..PLAYERS {
            self.hidden[i] &= held[i];
            seen[i] = held[i] & !self.hidden[i];
        }
        let dot = self.mouse.at.zip(self.video.as_ref()).map(|(at, video)| video.dot_at(at));
        self.console.set_pointer(self.mouse.frame(dot));
        let keys = self.console.keys();
        if !keys.is_empty() {
            self.console.set_keys(controls::held_keys(keys, &self.keys));
        }
        for _ in 0..if self.fast { FAST } else { 1 } {
            self.console.run_frame(seen);
        }
        self.frames += 1;
        if let Some(audio) = &mut self.audio {
            audio.play(self.console.sound());
        }
        self.take_picture();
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
            video.show(Some(&self.rgba));
        }
        if self.options.screenshot_at == Some(self.frames) {
            self.screenshot();
        }
        if self.frames.is_multiple_of(KEEP_EVERY) {
            self.keep_battery();
        }
    }

    /// Takes the console's picture, whose size and shape can have changed.
    fn take_picture(&mut self) {
        let size = self.console.picture(&mut self.rgba);
        self.set_size(size);
    }

    fn set_size(&mut self, size: (u32, u32)) {
        if let Some(video) = &mut self.video {
            video.set_size(size);
            video.set_shape(self.settings.shape(self.console.square()));
        }
        self.size = size;
    }

    /// Brings what is over the picture up to date, and says whether it changed.
    fn update_overlay(&mut self) -> bool {
        let Some(video) = &mut self.video else { return false };
        let fps = self.settings.is_on(SHOW_FPS).then_some(self.rate.fps);
        let line = self.line.text(Instant::now(), fps);
        match self.overlay.update(&mut self.menu, &line, video.overlay_size()) {
            Change::None => return false,
            Change::Hide => video.set_overlay(None),
            Change::Show(pixels, size) => video.set_overlay(Some((pixels, size))),
        }
        true
    }

    /// Shows what has changed while the game is paused.
    fn refresh(&mut self) {
        if self.menu.is_open()
            && self.update_overlay()
            && let Some(video) = &self.video
        {
            video.show(None);
        }
    }

    /// Shows the last picture again, as the window has changed.
    fn redraw(&mut self) {
        self.update_overlay();
        if let Some(video) = &self.video {
            video.show(None);
        }
    }

    fn say(&mut self, what: impl Into<String>) {
        self.line.say(what, Instant::now());
    }

    fn keep_battery(&mut self) {
        if let (Some(battery), Some(now)) = (&mut self.battery, self.console.battery()) {
            battery.keep(now);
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
        let mut pressed = Vec::new();
        if let Some(gamepads) = &mut self.gamepads {
            while let Some(event) = gamepads.next_event() {
                match event.event {
                    EventType::ButtonPressed(PadButton::Mode, _) => toggle = !toggle,
                    EventType::ButtonPressed(button, _) => pressed.push(button),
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
        if let Some((button, 0)) = self.menu.listens()
            && let Some(&to) = pressed.first()
        {
            taken = true;
            if self.controls.set_pad(button, to) {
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
        self.keep_battery();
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
            audio.pause(false);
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
                self.controls = Controls::new(self.emulator.name, self.emulator.buttons);
                self.controls_changed();
            }
        }
        self.refresh();
    }

    fn controls_changed(&mut self) {
        self.menu.heard();
        self.menu.set_controls(self.controls.shown());
        let text = self.controls.write();
        self.keep("controls.txt", &text);
    }

    /// Changes a setting, and keeps it.
    fn set(&mut self, setting: usize, value: i32) {
        self.settings.0[setting] = value;
        self.apply(setting);
        if self.saved.0[setting] != value {
            self.saved.0[setting] = value;
            let text = self.saved.write(self.emulator.settings);
            self.keep("settings.txt", &text);
        }
    }

    fn apply(&mut self, setting: usize) {
        let value = self.settings.0[setting];
        match (setting, &mut self.video, &mut self.audio) {
            (FULLSCREEN, Some(video), _) => video.set_fullscreen(value != 0),
            (SHAPE, Some(video), _) => {
                video.set_shape(self.settings.shape(self.console.square()));
                self.redraw();
            }
            (VSYNC, Some(video), _) => video.set_vsync(value != 0),
            (VOLUME, _, Some(audio)) => audio.set_volume(value as u8),
            (OWN.., ..) => self.apply_own(setting - OWN, value),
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

    /// Turns the console off and on. What the battery keeps stays. The sound's rate can be
    /// another one, as the settings that waited are used.
    fn reset(&mut self) {
        let mut console = match self.game.turn_on(self.emulator, self.settings.own()) {
            Ok(console) => console,
            Err(e) => return self.say(e),
        };
        if let Some(kept) = self.console.battery() {
            console.load_battery(kept);
        }
        let rate = self.console.sound_rate();
        self.console = console;
        self.menu.set_status([("Title", self.name.clone()), self.console.about()]);
        if self.console.sound_rate() != rate && self.audio.is_some() {
            self.audio = open_audio(&*self.console, &self.settings);
            if let Some(audio) = &self.audio {
                audio.pause(self.menu.is_open());
            }
        }
    }

    fn save_state(&mut self) {
        let (slot, state) = (self.slot, self.console.save_state());
        match self.slots.save(slot, &state, self.size, &self.rgba) {
            Ok(()) => {
                log::info!(target: "state", "state saved to slot {slot}");
                self.say(format!("Saved to slot {slot}"));
            }
            Err(e) => {
                log::warn!(target: "state", "slot {slot} not saved: {e}");
                self.say(format!("Slot {slot} not saved"));
            }
        }
        // They are read from the disk, so only when they are seen.
        if self.menu.is_open() {
            self.show_slots();
        }
    }

    /// Goes on from a state, and says whether the battery had another save. It is the state's
    /// from now on, as the game works with that memory too, and the one before is kept.
    fn go_on_from(&mut self, state: &[u8]) -> Result<bool, String> {
        let before = self.console.battery().map(<[u8]>::to_vec);
        let undo = self.console.save_state();
        self.console.load_state(state)?;
        let (Some(before), Some(battery)) = (before, &self.battery) else { return Ok(false) };
        if self.console.battery() == Some(&*before) {
            return Ok(false);
        }
        if let Err(e) = battery.back_up(&before) {
            self.console.load_state(&undo)?;
            return Err(format!("the save cannot be kept: {e}"));
        }
        Ok(true)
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
                    self.rgba = rgba;
                    self.set_size(size);
                    if let Some(video) = &self.video {
                        video.show(Some(&self.rgba));
                    }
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
        if let Some((button, device)) = listens {
            if repeat {
                return;
            }
            if matches!(key, KeyCode::Escape | KeyCode::F1) {
                self.menu.heard();
            } else if device == 1 && self.controls.set_key(button, key) {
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
}

impl ApplicationHandler for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.video.is_some() {
            return;
        }
        let title = format!("{} - {}", self.name, self.emulator.name);
        match Video::new(events, &title, self.size, self.settings.is_on(FULLSCREEN)) {
            Ok(video) => {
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
            if self.menu.is_open() {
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

fn start(
    emulator: &'static Emulator,
    discs: Option<LoadDisc>,
    options: Options,
) -> Result<bool, String> {
    let data_dir = options.data_dir.clone().or_else(|| files::default_data_dir(emulator.name));
    let data_dir = data_dir.ok_or("there is no home folder: use --data-dir")?;
    let game = Game::read(&options.game, emulator, discs)?;
    let text = std::fs::read_to_string(data_dir.join("settings.txt")).unwrap_or_default();
    let mut saved = Settings::read(emulator.settings, &text);
    let mut console = game.turn_on(emulator, saved.own())?;
    let id = files::game_id(&console.data());
    let save = data_dir.join("saves").join(format!("{id}.sav"));
    let battery = match console.battery().map(<[u8]>::to_vec) {
        Some(now) => Some(Battery::open(save, &now, |kept| console.load_battery(kept))?),
        None => None,
    };
    let path = data_dir.join("controls.txt");
    let defaults = Controls::new(emulator.name, emulator.buttons);
    if !path.exists()
        && let Err(e) = files::replace(&path, defaults.write().as_bytes())
    {
        log::warn!(target: "app", "cannot write {}: {e}", path.display());
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let controls = defaults.read(&text).map_err(|e| format!("{}, {e}", path.display()))?;
    if options.fullscreen && !saved.is_on(FULLSCREEN) {
        saved.0[FULLSCREEN] = 1;
        if let Err(e) = files::replace(
            &data_dir.join("settings.txt"),
            saved.write(emulator.settings).as_bytes(),
        ) {
            log::warn!(target: "app", "cannot write settings.txt: {e}");
        }
    }
    let mut settings = saved.clone();
    if let Some(volume) = options.volume {
        settings.0[VOLUME] = volume.into();
    }
    let audio = open_audio(&*console, &settings);
    let gamepads = Gilrs::new().map_err(|e| log::warn!(target: "app", "no gamepads: {e}")).ok();
    let name = options.game.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let mut menu = Menu::new(emulator.name, &settings::menu(emulator.settings), &settings.0);
    menu.set_status([("Title", name.clone()), console.about()]);
    let mut rgba = Vec::new();
    let size = console.picture(&mut rgba);
    menu.set_controls(controls.shown());
    let events = EventLoop::new().map_err(|e| format!("there is no display: {e}"))?;
    let now = Instant::now();
    let mut app = App {
        name,
        slots: Slots::new(&data_dir, emulator.name, &id),
        id,
        data_dir,
        game,
        console,
        emulator,
        battery,
        slot: 0,
        settings,
        saved,
        controls,
        menu,
        navigator: Navigator::default(),
        navigated: now,
        nav: 0,
        clicks: Clicks::default(),
        keys: Vec::new(),
        mouse: Mouse::default(),
        modifiers: ModifiersState::empty(),
        gamepads,
        players: [None; PLAYERS],
        hidden: [0; PLAYERS],
        hide: false,
        audio,
        video: None,
        rgba,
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
        options,
    };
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
    let began = Instant::now();
    let result = events.run_app(&mut app);
    app.keep_battery();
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
    result.map_err(|e| e.to_string())?;
    Ok(!app.failed)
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
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{}: {e}", emulator.name);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static EMULATOR: Emulator = Emulator {
        name: "test",
        version: "1",
        commit: None,
        files: &["bin"],
        buttons: &[],
        settings: &[],
        help: "",
        load: |_, _| Err("a file".into()),
    };

    #[test]
    fn a_disc_is_opened_each_time_and_only_when_the_console_has_them() {
        let folder = std::env::temp_dir().join(format!("forge-app-{}-disc", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let sheet = folder.join("a.CUE");
        let text = "FILE \"a.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
        std::fs::write(&sheet, text).unwrap();
        std::fs::write(folder.join("a.bin"), vec![0; 4 * 2352]).unwrap();
        let load: LoadDisc = |disc, _| Err(format!("a disc of {} sectors", disc.sectors()));

        let turn_on = |path: &Path, discs| {
            Game::read(path, &EMULATOR, discs)?.turn_on(&EMULATOR, &[]).map(|_| ())
        };
        assert_eq!(turn_on(&sheet, Some(load)), Err("a disc of 4 sectors".into()));
        assert_eq!(turn_on(&sheet, None), Err("a file".into()));
        assert_eq!(turn_on(&folder.join("a.bin"), Some(load)), Err("a file".into()));

        // A zip with a disc is one, and a zip with a cartridge is not
        let zip = |name, files: &[(&str, &[u8])]| {
            let path = folder.join(name);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for (name, data) in files {
                zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut zip, data).unwrap();
            }
            zip.finish().unwrap();
            path
        };
        let disc = zip("disc.zip", &[("a.bin", &[0; 5 * 2352]), ("a.cue", text.as_bytes())]);
        assert_eq!(turn_on(&disc, Some(load)), Err("a disc of 5 sectors".into()));
        assert_eq!(turn_on(&disc, None), Err("a file".into()));
        let cartridge = zip("cartridge.ZIP", &[("a.bin", &[0; 100])]);
        assert_eq!(turn_on(&cartridge, Some(load)), Err("a file".into()));

        let game = Game::read(&sheet, &EMULATOR, Some(load)).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        let gone = game.turn_on(&EMULATOR, &[]).map(|_| ()).unwrap_err();
        assert!(gone.starts_with("cannot read"), "{gone}");

        assert!(args::usage(&EMULATOR, true).contains(".chd"));
        assert!(!args::usage(&EMULATOR, false).contains(".chd"));
    }
}
