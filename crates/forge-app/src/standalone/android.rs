//! **The app on Android**: the same app, in a NativeActivity that it drives itself. winit's
//! event loop is not used there, as it gives no gamepad sticks or triggers; the activity's own
//! events are read here instead, and the rest is what the desktop has ([`App::tick`]).
//!
//! - **The run's arguments** are the command line's, given to the activity as a string array
//!   named `args` (`am start ... --esa args <game>,--log,debug`). Without a game, the system's
//!   file picker asks for one ([`Activity::open_file`]), which needs forge's activity
//!   (`tools/android/ForgeActivity.java`, which `tools/android-apk.sh` builds in).
//! - **The data folder** is the app's own on shared storage
//!   (`Android/data/<package>/files`), unless `--data-dir` says another. The log is `log.txt`
//!   there.
//! - **The window** comes and goes with the activity: the picture and the console stop while
//!   there is none. The screen stays on while it is in front.
//! - **Gamepads** are Android's input devices, read from their key and motion events
//!   ([`pads::Android`](super::pads::Android)). Back opens the menu; a tap does nothing in a
//!   game, until there are touch controls. They rumble through their own vibrators ([`vibrate`]): the strong motor is the
//!   first, and the weak one the second.
//! - **The keyboard and the mouse** are not read yet.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub use android_activity::AndroidApp;
use android_activity::input::{Axis, InputEvent, KeyAction, Keycode, MotionAction};
use android_activity::{InputStatus, MainEvent, PollEvent, WindowManagerFlags};
use gilrs::{Axis as PadAxis, Button as PadButton};

use forge_menu::canvas::Canvas;
use forge_menu::{List, Navigator, Picked};

use super::args::{self, Command};
use super::pads::Gamepads;
use super::settings::{SHAPE, VSYNC};
use super::{App, Core, Devices, Emulator, LoadDisc, LoadPath, MenuBy, Opens, Waker, open};
use crate::shell::{
    Ended as ShellEnded, Flow, GameMenu, Held, MenuHost, PAD_TURN, PickedFolder, Point, Touch,
    Touched, View, pad_held as pad_held_bits,
};
use crate::video::Video;
use crate::{basics, logger};

pub mod documents;

/// The bits of an input source that say it is a gamepad, and a joystick (Android's
/// `SOURCE_GAMEPAD` and `SOURCE_JOYSTICK`).
const GAMEPAD: u32 = 0x0000_0401;
const JOYSTICK: u32 = 0x0100_0010;
const TOUCHSCREEN: u32 = 0x0000_1002;

/// [`super::main`] on Android: call it from the emulator's `android_main`.
pub fn main(emulator: &'static Emulator, app: AndroidApp) {
    run(Core { emulator, opens: Opens::Files }, app);
}

/// [`super::main_with_discs`] on Android.
pub fn main_with_discs(emulator: &'static Emulator, discs: LoadDisc, app: AndroidApp) {
    run(Core { emulator, opens: Opens::Discs(discs) }, app);
}

/// [`super::main_with_paths`] on Android.
pub fn main_with_paths(emulator: &'static Emulator, open: LoadPath, app: AndroidApp) {
    run(Core { emulator, opens: Opens::Paths(open) }, app);
}

/// The activity's Java VM, for what only Java does (the intent, rumble).
static VM: OnceLock<jni::JavaVM> = OnceLock::new();

/// One emulator's app: the game that the intent names, and the activity ends with it. Without
/// one, the system's file picker asks for a game, and again after each; the app ends when none
/// is picked.
fn run(core: Core, app: AndroidApp) {
    let given = intent_args(&app);
    let parsed = args::parse(given.iter().map(OsString::from));
    let level = match &parsed {
        Ok(Command::Run(options)) => {
            options.set_env();
            options.log
        }
        _ => log::LevelFilter::Info,
    };
    let Some(mut activity) = Activity::new(app, level) else { return };
    match parsed {
        Ok(Command::Run(_)) => {
            if let Ended::Failed(why) = activity.play(core, given.into_iter().map(OsString::from)) {
                log::error!(target: "app", "{why}");
            }
        }
        Ok(_) => {}
        // No game: the player picks one.
        Err(_) if given.is_empty() => loop {
            let Some(game) = activity.open_file() else { break };
            log::info!(target: "app", "picked {}", game.path().display());
            match activity.play(core, [game.path().as_os_str().to_owned()]) {
                Ended::Quit => {}
                Ended::Failed(why) => log::error!(target: "app", "{why}"),
                Ended::Destroyed => break,
            }
        },
        Err(e) => {
            log::error!(target: "app", "{e}: start it with --esa args <game>[,<option>...]");
        }
    }
    activity.finish();
}

/// A file that the player picked, which the app may read while this lives, at
/// [`Opened::path`]. Android lets the app read only what the picker gave it: forge opens the
/// path through the picker's grant each time ([`forge_disc::opened`]), read only.
pub struct Opened {
    path: PathBuf,
}

impl Opened {
    /// Where it is read: a path with the file's name, so that it ends as the file does. Nothing
    /// is at it: forge opens it as the picker allows.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        forge_disc::opened::withdraw(&self.path);
    }
}

/// How a game that [`Activity::play`] ran has ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The player quit it (the menu's Quit).
    Quit,
    /// It could not start, or stopped, for this reason.
    Failed(String),
    /// The activity is going away: nothing more can be shown.
    Destroyed,
}

/// **The activity, for a front end that runs one game after another in it.** It owns the
/// activity's loop while a game runs ([`Activity::play`]) or while a list is shown
/// ([`Activity::pick`]); between them, the window stays.
///
/// The data folder is the app's own on shared storage (`Android/data/<package>/files`,
/// [`Activity::home`]), and the log is `log.txt` there.
pub struct Activity {
    app: AndroidApp,
    home: PathBuf,
    /// The activity is going away.
    destroyed: bool,
}

impl Activity {
    /// Takes the activity: its Java VM, its data folder, and its log at this level. `None` when
    /// there is no data folder. The screen stays on while a game runs ([`crate::awake`]), and
    /// not while it waits in its menu or the front end's view is shown.
    pub fn new(app: AndroidApp, level: log::LevelFilter) -> Option<Self> {
        // SAFETY: the pointer is the activity's VM, which lives as long as the process.
        if let Ok(vm) = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast()) } {
            let _ = VM.set(vm);
        }
        // SAFETY: the reference is the activity's own global one, which lives as long as `app`.
        documents::set_activity(&unsafe {
            jni::objects::JObject::from_raw(app.activity_as_ptr().cast())
        });
        let home = app.external_data_path()?;
        let _ = std::fs::create_dir_all(&home);
        if let Ok(log) = File::create(home.join("log.txt")) {
            logger::init_file(level, log);
        }
        Some(Self { app, home, destroyed: false })
    }

    /// The app's data folder.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The string array `args` that the activity was started with, or nothing.
    pub fn args(&self) -> Vec<String> {
        intent_args(&self.app)
    }

    /// Whether the activity is going away. Nothing more can be shown then.
    pub fn is_destroyed(&self) -> bool {
        self.destroyed
    }

    /// Ends the activity, as Back does on the last one: the app closes.
    pub fn finish(&self) {
        finish(&self.app);
    }

    /// **Runs one game in a core until it is quit**, with the run's arguments as the command
    /// line has them (the game first). The data folder is [`Activity::home`] unless
    /// `--data-dir` says another. The window is used as it is, and it is free again after.
    pub fn play(&mut self, core: Core, args: impl IntoIterator<Item = OsString>) -> Ended {
        self.play_with(core, args, None)
    }

    /// [`Activity::play`], with a front end's own menu over the game in place of the core's,
    /// if it has one ([`GameMenu`]).
    pub fn play_with(
        &mut self,
        core: Core,
        args: impl IntoIterator<Item = OsString>,
        mut menu: Option<&mut dyn GameMenu>,
    ) -> Ended {
        if self.destroyed {
            return Ended::Destroyed;
        }
        let mut options = match args::parse(args) {
            Ok(Command::Run(options)) => options,
            Ok(_) => return Ended::Failed("no game was given".into()),
            Err(e) => return Ended::Failed(e),
        };
        log::set_max_level(options.log.max(log::max_level()));
        options.data_dir.get_or_insert_with(|| self.home.clone());
        let app = self.app.clone();
        let sender = app.create_waker();
        let waker = Waker::once(move || sender.wake());
        let menu_by = if menu.is_some() { MenuBy::Host } else { MenuBy::Core };
        let mut state = match open(core, options, Devices::All, menu_by, Some(waker)) {
            Ok(state) => state,
            Err(e) => return Ended::Failed(e),
        };
        // The screen stays on while the game runs: a game played with a gamepad's sticks is not
        // always counted as using the phone.
        let flags = app.clone();
        state.awake.set_window(Box::new(move |on| {
            let flag = WindowManagerFlags::KEEP_SCREEN_ON;
            let none = WindowManagerFlags::empty();
            let (add, remove) = if on { (flag, none) } else { (none, flag) };
            flags.set_window_flags(add, remove);
        }));
        // The window was there before the game: it gets it now.
        if app.native_window().is_some() {
            state.window_came(&app);
        }
        let mut destroyed = false;
        let mut going = true;
        let (mut host, mut touch) = (MenuHost::default(), Touch::default());
        while going && !destroyed {
            // Without a window, nothing is due.
            let wait =
                state.video.as_ref().map(|_| state.next.saturating_duration_since(Instant::now()));
            app.poll_events(wait, |event| match event {
                PollEvent::Wake => {
                    state.pending.store(false, Ordering::Release);
                    state.woken = true;
                }
                PollEvent::Main(MainEvent::InitWindow { .. }) => state.window_came(&app),
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => state.window_went(),
                PollEvent::Main(
                    MainEvent::WindowResized { .. }
                    | MainEvent::ContentRectChanged { .. }
                    | MainEvent::ConfigChanged { .. },
                ) => {
                    if let (Some(video), Some(window)) = (&state.video, app.native_window()) {
                        video.resize(window.width() as u32, window.height() as u32);
                    }
                    state.redraw();
                }
                PollEvent::Main(MainEvent::RedrawNeeded { .. }) => state.redraw(),
                PollEvent::Main(MainEvent::Destroy) => destroyed = true,
                _ => {}
            });
            let gestures = state.read_input(&app, &mut touch);
            if let Some(menu) = menu.as_deref_mut() {
                state.game_menu(&mut host, menu, gestures);
            }
            // Without a window, `tick` goes on; a window that could not be drawn in ends it.
            going = state.tick() && !state.quit;
        }
        state.session.keep_saves();
        state.rumble.stop();
        let stopped = state.session.stopped.take();
        log::info!(target: "app", "the game ends");
        // The console stops before the sound device that it pushes to and the window.
        drop(state);
        self.destroyed = destroyed;
        match (destroyed, stopped) {
            (true, _) => Ended::Destroyed,
            (false, Some(why)) => Ended::Failed(why),
            (false, None) => Ended::Quit,
        }
    }

    /// **Asks for a file with the system's picker**, and gives it, open, or `None` when none
    /// was picked or the activity is going away. A file from a provider that only streams (a
    /// cloud's) may not be readable as a game.
    pub fn open_file(&mut self) -> Option<Opened> {
        use jni::objects::{JObject, JString};
        let app = self.app.clone();
        let vm = VM.get()?;
        let call = |method: &str, signature: &str| -> Option<Option<String>> {
            let mut env = vm.attach_current_thread().ok()?;
            // SAFETY: the reference is the activity's own global one, which lives as long as
            // `app`.
            let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
            let value = env.call_method(&activity, method, signature, &[]);
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
                return None;
            }
            let value = value.ok()?;
            if signature.ends_with('V') {
                return Some(None);
            }
            let object = value.l().ok()?;
            if object.is_null() {
                return Some(None);
            }
            let text: String = env.get_string(&JString::from(object)).ok()?.into();
            Some(Some(text))
        };
        if call("pickFile", "()V").is_none() {
            log::error!(target: "app", "this activity has no file picker");
            return None;
        }
        let answer = loop {
            app.poll_events(Some(PICKER_TURN), |event| {
                if let PollEvent::Main(MainEvent::Destroy) = event {
                    self.destroyed = true;
                }
            });
            if self.destroyed {
                return None;
            }
            // Input that comes while the picker is open is not the app's.
            if let Ok(mut events) = app.input_events_iter() {
                while events.next(|_| InputStatus::Unhandled) {}
            }
            match call("takePicked", "()Ljava/lang/String;")? {
                Some(answer) => break answer,
                None => continue,
            }
        };
        if answer.is_empty() {
            return None;
        }
        let name: String =
            answer.chars().map(|c| if c == '/' || c == '\0' { '_' } else { c }).collect();
        let path = self.app.internal_data_path()?.join("picked").join(name);
        let activity = self.app.clone();
        forge_disc::opened::provide(&path, std::sync::Arc::new(move || reopen(&activity)));
        Some(Opened { path })
    }

    /// **Asks for a folder with the system's folder picker**, and gives it, or `None` when none
    /// was picked or the activity is going away. The app keeps the picker's grant, read only, when
    /// it starts again ([`documents`] reads the folder, and [`documents::release`] gives the
    /// grant back).
    pub fn pick_folder(&mut self) -> Option<PickedFolder> {
        let tree = self.ask_java("pickFolder", "takePickedFolder")?;
        let name = documents::name(&tree).unwrap_or_else(|| tree.clone());
        Some(PickedFolder { tree, name })
    }

    /// Calls `start` of the activity, which opens a picker of the system's, and then `take`
    /// until it answers: the answer, or `None` for none.
    fn ask_java(&mut self, start: &str, take: &str) -> Option<String> {
        use jni::objects::{JObject, JString};
        let app = self.app.clone();
        let vm = VM.get()?;
        let call = |method: &str, signature: &str| -> Option<Option<String>> {
            let mut env = vm.attach_current_thread().ok()?;
            // SAFETY: the reference is the activity's own global one, which lives as long as
            // `app`.
            let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
            let value = env.call_method(&activity, method, signature, &[]);
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
                return None;
            }
            let value = value.ok()?;
            if signature.ends_with('V') {
                return Some(None);
            }
            let object = value.l().ok()?;
            if object.is_null() {
                return Some(None);
            }
            let text: String = env.get_string(&JString::from(object)).ok()?.into();
            Some(Some(text))
        };
        if call(start, "()V").is_none() {
            log::error!(target: "app", "this activity has no {start}");
            return None;
        }
        loop {
            app.poll_events(Some(PICKER_TURN), |event| {
                if let PollEvent::Main(MainEvent::Destroy) = event {
                    self.destroyed = true;
                }
            });
            if self.destroyed {
                return None;
            }
            // Input that comes while the picker is open is not the app's.
            if let Ok(mut events) = app.input_events_iter() {
                while events.next(|_| InputStatus::Unhandled) {}
            }
            match call(take, "()Ljava/lang/String;")? {
                Some(answer) if answer.is_empty() => return None,
                Some(answer) => return Some(answer),
                None => continue,
            }
        }
    }

    /// **Shows a list until a row is picked** with a gamepad (the menu's buttons) or a tap, and
    /// says which. Android's Back ends the activity. `None` when the activity is going away.
    pub fn pick(&mut self, list: &mut List) -> Option<usize> {
        let app = self.app.clone();
        let mut video: Option<Video> = None;
        let mut pads = Gamepads::default();
        let mut navigator = Navigator::default();
        let (mut held, mut navigated) = (0, Instant::now());
        let mut overlay = Vec::new();
        let show = |video: &mut Option<Video>, list: &mut List, overlay: &mut Vec<u8>| {
            let Some(video) = video else { return };
            let (w, h) = video.overlay_size();
            overlay.resize(w as usize * h as usize * 4, 0);
            if let Some(mut canvas) = Canvas::new(overlay, w, h) {
                list.render(&mut canvas);
                video.set_overlay(Some((overlay, (w, h))));
            }
            video.show();
        };
        let came = |video: &mut Option<Video>| {
            let Some(window) = app.native_window() else { return };
            // The old one lets the window go first.
            *video = None;
            match Video::on_android(window, (1, 1)) {
                Ok(mut new) => {
                    new.set_pixels((1, 1), &[0, 0, 0, 0xff]);
                    *video = Some(new);
                }
                Err(e) => log::error!(target: "video", "cannot draw in the window: {e}"),
            }
        };
        came(&mut video);
        list.touch();
        loop {
            let mut picked = None;
            let wait = video.as_ref().map(|_| LIST_TURN);
            app.poll_events(wait, |event| match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    came(&mut video);
                    list.touch();
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => video = None,
                PollEvent::Main(
                    MainEvent::WindowResized { .. }
                    | MainEvent::ContentRectChanged { .. }
                    | MainEvent::ConfigChanged { .. }
                    | MainEvent::RedrawNeeded { .. },
                ) => {
                    if let (Some(video), Some(window)) = (&video, app.native_window()) {
                        video.resize(window.width() as u32, window.height() as u32);
                    }
                    list.touch();
                }
                PollEvent::Main(MainEvent::Destroy) => self.destroyed = true,
                _ => {}
            });
            if self.destroyed {
                return None;
            }
            if let Ok(mut events) = app.input_events_iter() {
                while events.next(|event| match activity_input(&mut pads, event) {
                    Heard::Tap(point) => {
                        if let Some(video) = &video {
                            let (w, h) = video.overlay_size();
                            let (x, y) = video.overlay_dot_at(point);
                            let row = list.row_at(w, h, (f64::from(x), f64::from(y)));
                            if let Some(row) = row {
                                list.select(row);
                                picked = Some(row);
                            }
                        }
                        InputStatus::Handled
                    }
                    // Back on a list closes the app, as on any other list of Android's.
                    Heard::Back => {
                        finish(&app);
                        InputStatus::Handled
                    }
                    Heard::Touch(..) => InputStatus::Handled,
                    Heard::Pad(status) => status,
                }) {}
            }
            while pads.next_event().is_some() {}
            let mut now_held = 0;
            pads.each(|_, pad| now_held |= basics::gamepad_nav(pad, held));
            held = now_held;
            let press = navigator.update(held, navigated.elapsed());
            navigated = Instant::now();
            if let Some(press) = press
                && let Picked::Row(row) = list.press(press)
            {
                picked = Some(row);
            }
            if list.take_dirty() {
                show(&mut video, list, &mut overlay);
            }
            if picked.is_some() {
                return picked;
            }
        }
    }

    /// **Shows a front end's own view** ([`crate::shell`]) until it leaves, and says whether it
    /// did: `false` when the activity is going away. A game can be played in the window after.
    /// Android's Back is [`View::close`].
    pub fn show(&mut self, view: &mut dyn View) -> bool {
        let app = self.app.clone();
        let sender = app.create_waker();
        let (waker, pending) = Waker::once(move || sender.wake());
        view.shown(waker);
        let mut video: Option<Video> = None;
        let mut drawn = (0, 0);
        let mut pads = Gamepads::default();
        let (mut held, mut pad_held) = (Held::default(), 0);
        let mut touch = Touch::default();
        let came = |video: &mut Option<Video>| {
            let Some(window) = app.native_window() else { return };
            *video = None;
            match Video::on_android(window, (1, 1)) {
                Ok(new) => *video = Some(new),
                Err(e) => log::error!(target: "video", "cannot draw in the window: {e}"),
            }
        };
        came(&mut video);
        loop {
            let mut flows = Vec::new();
            let mut redraw = false;
            let moves = view.next().map(|at| at.saturating_duration_since(Instant::now()));
            // Without a gamepad or anything that moves, it sleeps until an event comes.
            let wait = [pads.any().then_some(PAD_TURN), moves].into_iter().flatten().min();
            app.poll_events(wait, |event| match event {
                PollEvent::Wake => {
                    pending.store(false, Ordering::Release);
                    flows.push(view.woken());
                }
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    came(&mut video);
                    redraw = true;
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => video = None,
                PollEvent::Main(
                    MainEvent::WindowResized { .. }
                    | MainEvent::ContentRectChanged { .. }
                    | MainEvent::ConfigChanged { .. }
                    | MainEvent::RedrawNeeded { .. },
                ) => {
                    if let (Some(video), Some(window)) = (&video, app.native_window()) {
                        video.resize(window.width() as u32, window.height() as u32);
                    }
                    redraw = true;
                }
                PollEvent::Main(MainEvent::Destroy) => self.destroyed = true,
                _ => {}
            });
            if self.destroyed {
                return false;
            }
            if let Ok(mut events) = app.input_events_iter() {
                while events.next(|event| match activity_input(&mut pads, event) {
                    Heard::Touch(true, at) => {
                        touch.down(at);
                        InputStatus::Handled
                    }
                    Heard::Touch(false, at) => {
                        if let Touched::Scroll(by) = touch.moved(at) {
                            flows.push(view.scroll(by));
                        }
                        InputStatus::Handled
                    }
                    Heard::Tap(at) => {
                        match touch.up(at) {
                            Touched::Scroll(by) => flows.push(view.scroll(by)),
                            Touched::Tap(at) => flows.push(view.point(at, Point::Touch)),
                            Touched::Nothing => {}
                        }
                        InputStatus::Handled
                    }
                    Heard::Back => {
                        flows.push(view.close());
                        InputStatus::Handled
                    }
                    Heard::Pad(status) => status,
                }) {}
            }
            while pads.next_event().is_some() {}
            let mut now_held = 0;
            pads.each(|_, pad| now_held |= pad_held_bits(pad, pad_held));
            pad_held = now_held;
            for button in held.update(now_held, Instant::now()) {
                flows.push(view.press(button));
            }
            if let Some(video) = &mut video {
                let size = video.window_pixels();
                if size.0 > 0 && size.1 > 0 && (redraw || size != drawn || view.changed()) {
                    drawn = size;
                    let pixels = video.map_pixels(size);
                    view.draw(pixels, size);
                    video.upload_pixels();
                    video.show();
                }
            }
            if flows.contains(&Flow::Leave) {
                return true;
            }
            // An activity has all of the screen.
            let _ = view.fullscreen();
            if view.pick_folder() {
                let picked = self.pick_folder();
                if self.destroyed {
                    return false;
                }
                view.picked_folder(picked);
                // The window was the picker's meanwhile.
                came(&mut video);
                drawn = (0, 0);
            }
            if let Some(game) = view.game() {
                // The window has one drawer at a time: the game's, and then the view's again.
                video = None;
                let ended = match self.play_with(game.core, game.args, view.game_menu()) {
                    Ended::Quit => ShellEnded::Quit,
                    Ended::Failed(why) => ShellEnded::Failed(why),
                    Ended::Destroyed => return false,
                };
                // What is held when the game ends is no press.
                while pads.next_event().is_some() {}
                let _ = held.update(pad_held, Instant::now());
                view.ended(ended);
                came(&mut video);
                drawn = (0, 0);
            }
        }
    }
}

/// How often the app looks whether the file picker has answered.
const PICKER_TURN: Duration = Duration::from_millis(100);

/// How often a list looks at the gamepads, for a direction that is held.
const LIST_TURN: Duration = Duration::from_millis(16);

/// Opens the file that the player picked again, read only, through the picker's grant
/// (`ForgeActivity.reopen()`). Any thread can.
fn reopen(app: &AndroidApp) -> std::io::Result<File> {
    use jni::objects::JObject;
    use std::os::fd::FromRawFd;
    let failed = |what: &str| std::io::Error::other(format!("the picked file: {what}"));
    let vm = VM.get().ok_or_else(|| failed("no Java VM"))?;
    let mut env = vm.attach_current_thread().map_err(|e| failed(&e.to_string()))?;
    // SAFETY: the reference is the activity's own global one, which lives as long as `app`.
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let value = env.call_method(&activity, "reopen", "()I", &[]);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    let fd = value.and_then(|v| v.i()).map_err(|e| failed(&e.to_string()))?;
    if fd < 0 {
        return Err(failed("it cannot be read any more"));
    }
    // SAFETY: the descriptor was detached from Java's ParcelFileDescriptor for this call, and
    // nothing else owns it.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Ends the activity (`Activity.finish()`).
fn finish(app: &AndroidApp) {
    use jni::objects::JObject;
    let Some(vm) = VM.get() else { return };
    let Ok(mut env) = vm.attach_current_thread() else { return };
    // SAFETY: the reference is the activity's own global one, which lives as long as `app`.
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    if env.call_method(&activity, "finish", "()V", &[]).is_err() {
        let _ = env.exception_clear();
    }
}

/// How long one call lets a motor run: until it is told again, in practice.
const VIBRATE_MS: i64 = 60_000;

/// Lets an Android input device's motors rumble this strongly, strong and weak, from 0 to 1, or
/// stops them. A device with one motor gets the stronger of the two.
pub(super) fn vibrate(device: i32, strengths: [f32; 2]) -> Result<(), String> {
    use jni::objects::{JIntArray, JObject, JValue};
    let vm = VM.get().ok_or("no Java VM")?;
    let mut env = vm.attach_current_thread_permanently().map_err(|e| e.to_string())?;
    let amplitude = |value: f32| (value * 255.0).round().clamp(1.0, 255.0) as i32;
    let on = strengths.iter().any(|&v| v > 0.0);
    let result = env.with_local_frame(16, |env| -> jni::errors::Result<Result<(), &str>> {
        let input = env
            .call_static_method(
                "android/view/InputDevice",
                "getDevice",
                "(I)Landroid/view/InputDevice;",
                &[JValue::Int(device)],
            )
            .and_then(|v| v.l())?;
        if input.is_null() {
            return Ok(Err("the gamepad is gone"));
        }
        let manager = env
            .call_method(&input, "getVibratorManager", "()Landroid/os/VibratorManager;", &[])
            .and_then(|v| v.l())?;
        let ids =
            env.call_method(&manager, "getVibratorIds", "()[I", &[]).and_then(|v| v.l())?;
        let ids = JIntArray::from(ids);
        let count = env.get_array_length(&ids)? as usize;
        let mut all = vec![0; count];
        env.get_int_array_region(&ids, 0, &mut all)?;
        if all.is_empty() {
            return Ok(Err("it has no motors"));
        }
        if !on {
            env.call_method(&manager, "cancel", "()V", &[])?;
            return Ok(Ok(()));
        }
        let mut parallel = env
            .call_static_method(
                "android/os/CombinedVibration",
                "startParallel",
                "()Landroid/os/CombinedVibration$ParallelCombination;",
                &[],
            )
            .and_then(|v| v.l())?;
        for (at, &id) in all.iter().enumerate().take(2) {
            let value = if all.len() == 1 { strengths[0].max(strengths[1]) } else { strengths[at] };
            if value <= 0.0 {
                continue;
            }
            let effect = env
                .call_static_method(
                    "android/os/VibrationEffect",
                    "createOneShot",
                    "(JI)Landroid/os/VibrationEffect;",
                    &[JValue::Long(VIBRATE_MS), JValue::Int(amplitude(value))],
                )
                .and_then(|v| v.l())
                ?;
            parallel = env
                .call_method(
                    &parallel,
                    "addVibrator",
                    "(ILandroid/os/VibrationEffect;)Landroid/os/CombinedVibration$ParallelCombination;",
                    &[JValue::Int(id), JValue::Object(&effect)],
                )
                .and_then(|v| v.l())
                ?;
        }
        let combined: JObject<'_> = env
            .call_method(&parallel, "combine", "()Landroid/os/CombinedVibration;", &[])
            .and_then(|v| v.l())?;
        env.call_method(&manager, "vibrate", "(Landroid/os/CombinedVibration;)V", &[JValue::Object(&combined)])?;
        Ok(Ok(()))
    });
    // A Java exception is left pending by a failed call: it is cleared, as nothing catches it.
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    match result {
        Ok(done) => done.map_err(str::to_owned),
        Err(e) => Err(e.to_string()),
    }
}

/// The string array `args` that the activity was started with, or nothing.
fn intent_args(app: &AndroidApp) -> Vec<String> {
    use jni::objects::{JObject, JObjectArray, JString};
    let read = || -> jni::errors::Result<Vec<String>> {
        // SAFETY: the pointers are the activity's VM and its Activity object, which live as
        // long as `app`.
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr().cast())? };
        let mut env = vm.attach_current_thread()?;
        // SAFETY: as above; the reference is the activity's own global one, never deleted here.
        let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
        let intent =
            env.call_method(&activity, "getIntent", "()Landroid/content/Intent;", &[])?.l()?;
        if intent.is_null() {
            return Ok(Vec::new());
        }
        let name = env.new_string("args")?;
        let array = env
            .call_method(
                &intent,
                "getStringArrayExtra",
                "(Ljava/lang/String;)[Ljava/lang/String;",
                &[(&name).into()],
            )?
            .l()?;
        if array.is_null() {
            return Ok(Vec::new());
        }
        let array = JObjectArray::from(array);
        let mut all = Vec::new();
        for at in 0..env.get_array_length(&array)? {
            let item = JString::from(env.get_object_array_element(&array, at)?);
            all.push(env.get_string(&item)?.into());
        }
        Ok(all)
    };
    read().unwrap_or_default()
}

impl App {
    /// The activity has a window: the picture is drawn there, and the console goes on.
    fn window_came(&mut self, app: &AndroidApp) {
        let Some(window) = app.native_window() else { return };
        match Video::on_android(window, self.size) {
            Ok(mut video) => {
                video.set_pixels(self.size, &self.memory);
                self.video = Some(video);
                self.apply(SHAPE);
                self.apply(VSYNC);
            }
            Err(e) => {
                log::error!(target: "video", "cannot draw in the window: {e}");
                self.session.stopped = Some(format!("cannot draw in the window: {e}"));
                self.quit = true;
                return;
            }
        }
        if !self.halted() {
            self.running = true;
            self.session.console.run(true);
            if let Some(audio) = &self.audio {
                audio.pause(false);
            }
        }
        self.next = Instant::now();
    }

    /// The window is gone (the activity is in the background): the console stops until it is
    /// back, and the last picture is kept for it.
    fn window_went(&mut self) {
        if let Some(video) = self.video.take()
            && let Some((size, pixels)) = video.picture()
        {
            self.size = size;
            self.memory = pixels;
        }
        self.running = false;
        self.session.console.run(false);
        if let Some(audio) = &self.audio {
            audio.pause(true);
        }
        self.awake.set(false);
    }

    /// Reads what the activity was given: the gamepads' buttons and axes, Back, and taps. What a
    /// finger did is given back while a front end's own menu is open, for it.
    fn read_input(&mut self, app: &AndroidApp, touch: &mut Touch) -> Vec<Touched> {
        let mut gestures = Vec::new();
        let Ok(mut events) = app.input_events_iter() else { return gestures };
        let menu = self.host_menu;
        while events.next(|event| match activity_input(&mut self.gamepads, event) {
            Heard::Back => {
                self.toggle_menu();
                InputStatus::Handled
            }
            Heard::Touch(true, at) if menu => {
                touch.down(at);
                InputStatus::Handled
            }
            Heard::Touch(false, at) if menu => {
                gestures.push(touch.moved(at));
                InputStatus::Handled
            }
            Heard::Tap(at) if menu => {
                gestures.push(touch.up(at));
                InputStatus::Handled
            }
            // A tap does nothing in a game, until there are touch controls.
            Heard::Tap(_) | Heard::Touch(..) => InputStatus::Handled,
            Heard::Pad(status) => status,
        }) {}
        gestures
    }

    /// A front end's own menu over the game: it follows the app, is told what the gamepads and
    /// fingers do, and is drawn when it changed.
    fn game_menu(&mut self, host: &mut MenuHost, menu: &mut dyn GameMenu, gestures: Vec<Touched>) {
        let mut held = 0;
        self.gamepads.each(|_, pad| held |= pad_held_bits(pad, 0));
        let was_open = host.open;
        if !host.follow(self, menu, held) {
            return;
        }
        if was_open {
            host.pads(self, menu, held);
            for gesture in gestures {
                let flow = match gesture {
                    Touched::Tap(at) => menu.point(at, Point::Touch, self),
                    Touched::Scroll(by) => menu.scroll(by, self),
                    Touched::Nothing => continue,
                };
                if host.flow(self, flow) {
                    return;
                }
            }
        }
        host.draw(self, menu);
    }
}

/// What an input event of the activity was, besides a gamepad's.
enum Heard {
    /// Back was pressed.
    Back,
    /// The screen was tapped here, in the window's pixels: a finger was lifted.
    Tap((f64, f64)),
    /// A finger touched the screen here (`true`), or moved to here (`false`).
    Touch(bool, (f64, f64)),
    /// A gamepad's, which the pads were told; or nothing that the app reads.
    Pad(InputStatus),
}

/// Tells the gamepads what an event of the activity says, or says what else it was.
fn activity_input(pads: &mut Gamepads, event: &InputEvent<'_>) -> Heard {
    match event {
        InputEvent::KeyEvent(key) => {
            let down = match key.action() {
                KeyAction::Down => true,
                KeyAction::Up => false,
                _ => return Heard::Pad(InputStatus::Unhandled),
            };
            let code = key.key_code();
            if code == Keycode::Back {
                if down && key.repeat_count() == 0 {
                    return Heard::Back;
                }
                return Heard::Pad(InputStatus::Handled);
            }
            let source = u32::from(key.source());
            match pad_button(code) {
                Some(button) if source & GAMEPAD == GAMEPAD || is_pad_only(code) => {
                    pads.android.button(key.device_id(), button, down);
                    Heard::Pad(InputStatus::Handled)
                }
                _ => Heard::Pad(InputStatus::Unhandled),
            }
        }
        InputEvent::MotionEvent(motion) => {
            let source = u32::from(motion.source());
            if source & JOYSTICK == JOYSTICK && motion.action() == MotionAction::Move {
                let pointer = motion.pointer_at_index(0);
                let value = |axis| pointer.axis_value(axis);
                let pads = &mut pads.android;
                let device = motion.device_id();
                // Android's sticks are down and right above 0; gilrs' are up and right.
                pads.axis(device, PadAxis::LeftStickX, value(Axis::X));
                pads.axis(device, PadAxis::LeftStickY, -value(Axis::Y));
                pads.axis(device, PadAxis::RightStickX, value(Axis::Z));
                pads.axis(device, PadAxis::RightStickY, -value(Axis::Rz));
                let left = value(Axis::Ltrigger).max(value(Axis::Brake));
                let right = value(Axis::Rtrigger).max(value(Axis::Gas));
                pads.pressure(device, PadButton::LeftTrigger2, left);
                pads.pressure(device, PadButton::RightTrigger2, right);
                // Most gamepads give their D-pad as the hat's axes.
                let (x, y) = (value(Axis::HatX), value(Axis::HatY));
                pads.button(device, PadButton::DPadLeft, x < -0.5);
                pads.button(device, PadButton::DPadRight, x > 0.5);
                pads.button(device, PadButton::DPadUp, y < -0.5);
                pads.button(device, PadButton::DPadDown, y > 0.5);
                return Heard::Pad(InputStatus::Handled);
            }
            if source & TOUCHSCREEN == TOUCHSCREEN {
                let pointer = motion.pointer_at_index(0);
                let at = (f64::from(pointer.x()), f64::from(pointer.y()));
                match motion.action() {
                    MotionAction::Up => return Heard::Tap(at),
                    MotionAction::Down => return Heard::Touch(true, at),
                    MotionAction::Move => return Heard::Touch(false, at),
                    _ => {}
                }
            }
            Heard::Pad(InputStatus::Unhandled)
        }
        _ => Heard::Pad(InputStatus::Unhandled),
    }
}

/// The gamepad button of an Android key code.
fn pad_button(code: Keycode) -> Option<PadButton> {
    Some(match code {
        Keycode::ButtonA => PadButton::South,
        Keycode::ButtonB => PadButton::East,
        Keycode::ButtonX => PadButton::West,
        Keycode::ButtonY => PadButton::North,
        Keycode::ButtonL1 => PadButton::LeftTrigger,
        Keycode::ButtonR1 => PadButton::RightTrigger,
        Keycode::ButtonL2 => PadButton::LeftTrigger2,
        Keycode::ButtonR2 => PadButton::RightTrigger2,
        Keycode::ButtonThumbl => PadButton::LeftThumb,
        Keycode::ButtonThumbr => PadButton::RightThumb,
        Keycode::ButtonStart => PadButton::Start,
        Keycode::ButtonSelect => PadButton::Select,
        Keycode::ButtonMode => PadButton::Mode,
        Keycode::DpadUp => PadButton::DPadUp,
        Keycode::DpadDown => PadButton::DPadDown,
        Keycode::DpadLeft => PadButton::DPadLeft,
        Keycode::DpadRight => PadButton::DPadRight,
        _ => return None,
    })
}

/// Whether only a gamepad has this key: a keyboard's arrows are not a gamepad's D-pad.
fn is_pad_only(code: Keycode) -> bool {
    !matches!(code, Keycode::DpadUp | Keycode::DpadDown | Keycode::DpadLeft | Keycode::DpadRight)
}
