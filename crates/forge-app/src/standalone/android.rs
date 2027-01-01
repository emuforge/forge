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
    DisplayMetrics, DragPhase, Ended as ShellEnded, Flow, GameMenu, Held, InputSource, MenuFlow,
    MenuHost, PAD_TURN, PadSnapshot, PickedFolder, Point, Touch, Touched, View,
    pad_digital_buttons, pad_held as pad_held_bits, trigger_pressure,
};
use crate::touch_controls::{
    OverlayUpdate, TouchLayout, TouchOverlayRenderer, ViewportLayout, compute_viewport_for,
    console_theme,
};
use crate::video::Video;
use crate::{basics, logger};

mod bar;
pub mod documents;
mod keyboard;
pub mod room_camera;
#[cfg(feature = "scan")]
mod scan;

/// The bits of an input source that say it is a gamepad, and a joystick (Android's
/// `SOURCE_GAMEPAD` and `SOURCE_JOYSTICK`).
const GAMEPAD: u32 = 0x0000_0401;
const DPAD: u32 = 0x0000_0201;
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
        if let Some(internal) = app.internal_data_path() {
            crate::files::set_bridge_dir(internal.join(".bridge"));
        }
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
        if std::env::var_os("EMUFORGE_CLASSIC_MENU").is_some() {
            self.play_with(core, args, None)
        } else {
            let mut menu = crate::ingame::MiniMenu::default();
            self.play_with(core, args, Some(&mut menu))
        }
    }

    /// [`Activity::play`], with a front end's own menu over the game in place of the core's,
    /// if it has one ([`GameMenu`]).
    pub fn play_with(
        &mut self,
        core: Core,
        args: impl IntoIterator<Item = OsString>,
        menu: Option<&mut dyn GameMenu>,
    ) -> Ended {
        self.play_game(crate::shell::Game::new(core, args.into_iter().collect()), menu)
    }

    /// Runs a [`crate::shell::Game`] request (forwarding front-end-managed settings, controls,
    /// port tunings, and touch layout) with an optional [`GameMenu`].
    pub fn play_game(
        &mut self,
        game: crate::shell::Game,
        menu: Option<&mut dyn GameMenu>,
    ) -> Ended {
        self.run_game(game, menu.map_or(Over::Core, Over::Menu))
    }

    fn run_game(&mut self, mut game: crate::shell::Game, mut over: Over<'_>) -> Ended {
        if self.destroyed {
            return Ended::Destroyed;
        }
        let ports = game.ports.take();
        let core = game.core;
        let mut options = match args::parse(game.args) {
            Ok(Command::Run(options)) => options,
            Ok(_) => return Ended::Failed("no game was given".into()),
            Err(e) => return Ended::Failed(e),
        };
        options.settings.extend(game.settings);
        options.managed_settings = game.managed_settings;
        options.controls = game.controls;
        options.touch_layout = game.touch_layout.map(|l| l.to_text());
        log::set_max_level(options.log.max(log::max_level()));
        options.data_dir.get_or_insert_with(|| self.home.clone());
        let app = self.app.clone();
        let sender = app.create_waker();
        let waker = Waker::once(move || sender.wake());
        let menu_by = if over.menu().is_some() { MenuBy::Host } else { MenuBy::Core };
        let mut state = match open(core, options, Devices::All, menu_by, Some(waker)) {
            Ok(state) => state,
            Err(e) => return Ended::Failed(e),
        };
        if let Some(ports) = ports {
            state.set_ports(ports);
        }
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
        let mut metrics = query_display_metrics(&app);
        touch.set_scale(metrics.scale);
        if let Some(menu) = over.menu() {
            menu.display_metrics(metrics);
        }
        let mut touch_layout = state
            .session
            .touch_override
            .clone()
            .unwrap_or_else(|| TouchLayout::read(&self.home, core.emulator.name));
        state.suit(&mut touch_layout);
        let mut last_asked = Instant::now();
        let mut touch_vp: Option<ViewportLayout> = None;
        let mut touch_vp_key: Option<((u32, u32), [u32; 4], u32)> = None;
        let mut last_touch_upload = Instant::now() - Duration::from_secs(1);
        let mut touch_renderer = TouchOverlayRenderer::default();
        let mut touch_overlay_on = false;
        let mut using_touch = true;
        let mut menu_dragging = false;
        let mut pad_names: Vec<(i32, String)> = Vec::new();
        let mut last_pad_scan = Instant::now() - Duration::from_secs(10);
        let mut last_win = (0u32, 0u32);
        let mut last_metrics_check = Instant::now();
        let mut keys = keyboard::Keyboard::new(&app);
        let mut bar = bar::Bar::default();
        let mut bar_inset = 0;
        let mut last_view_turn = Instant::now();
        state.touch_pad.mark_dirty();
        while going && !destroyed {
            // Without a window, nothing is due. While the pause menu is open, poll at 60 fps
            // (`PAD_TURN`) so touch drag repositioning and elastic overscroll stay instant.
            let menu_wait = if host.open {
                let anim = over
                    .menu()
                    .and_then(|m| m.next())
                    .map(|at| at.saturating_duration_since(Instant::now()));
                Some(anim.map_or(PAD_TURN, |a| a.min(PAD_TURN)))
            } else {
                None
            };
            let bar_wait = (over.bar())
                .and_then(|over| bar.next(over))
                .map(|at| at.saturating_duration_since(Instant::now()));
            let wait = state.video.as_ref().map(|_| {
                let base = state.next.saturating_duration_since(Instant::now());
                [menu_wait, bar_wait].into_iter().flatten().fold(base, Duration::min)
            });
            app.poll_events(wait, |event| match event {
                PollEvent::Wake => {
                    state.pending.store(false, Ordering::Release);
                    state.woken = true;
                }
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    state.window_came(&app);
                    if let Some(bar) = over.bar() {
                        bar.away(false);
                    }
                    metrics = query_display_metrics(&app);
                    touch.set_scale(metrics.scale);
                    if let Some(menu) = over.menu() {
                        menu.display_metrics(metrics);
                    }
                    touch_vp = None;
                    touch_vp_key = None;
                    touch_renderer.invalidate();
                    state.touch_pad.mark_dirty();
                    if state.host_menu {
                        host.drawn = (0, 0);
                    }
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                    state.window_went();
                    if let Some(bar) = over.bar() {
                        bar.away(true);
                    }
                    touch_vp = None;
                    touch_vp_key = None;
                    touch_renderer.invalidate();
                }
                PollEvent::Main(
                    MainEvent::WindowResized { .. }
                    | MainEvent::ContentRectChanged { .. }
                    | MainEvent::ConfigChanged { .. },
                ) => {
                    if let (Some(video), Some(window)) = (&state.video, app.native_window()) {
                        video.resize(window.width() as u32, window.height() as u32);
                    }
                    metrics = query_display_metrics(&app);
                    touch.set_scale(metrics.scale);
                    if let Some(menu) = over.menu() {
                        menu.display_metrics(metrics);
                    }
                    touch_vp = None;
                    touch_vp_key = None;
                    state.touch_pad.mark_dirty();
                    if state.host_menu {
                        host.drawn = (0, 0);
                    } else {
                        state.redraw();
                    }
                }
                PollEvent::Main(MainEvent::RedrawNeeded { .. }) => {
                    if state.host_menu {
                        host.drawn = (0, 0);
                    } else {
                        state.redraw();
                    }
                }
                PollEvent::Main(MainEvent::Destroy) => destroyed = true,
                _ => {}
            });
            // Not where the event is read: its lock is the one that the window's flags take.
            if state.video.is_none() {
                state.awake.set(false);
            }
            let touches = state.read_input(
                &app,
                &touch_layout,
                touch_vp.as_ref(),
                &mut using_touch,
                (&mut bar, over.bar()),
            );
            // Catch async Android WindowInsets updates on window resize or while insets are still
            // settling (avoids continuous JNI polling during gameplay and touch dragging).
            let cur_win = state.window_pixels();
            let poll_zero_insets = metrics.insets == [0.0; 4]
                && last_metrics_check.elapsed() >= Duration::from_millis(500);
            if cur_win != last_win || poll_zero_insets {
                last_win = cur_win;
                last_metrics_check = Instant::now();
                let m = query_display_metrics(&app);
                if m != metrics {
                    metrics = m;
                    touch.set_scale(m.scale);
                    if let Some(menu) = over.menu() {
                        menu.display_metrics(m);
                    }
                    touch_vp = None;
                    touch_vp_key = None;
                    state.touch_pad.mark_dirty();
                }
            }
            let was_open = host.open;
            if let Some(menu) = over.menu() {
                state.game_menu(
                    &mut host,
                    menu,
                    &mut touch,
                    &mut menu_dragging,
                    touches,
                    &mut pad_names,
                    &mut last_pad_scan,
                );
            }
            if was_open && !host.open {
                // Reload per-system (or front-end profile) touch layout in case the player edited
                // Overlay/Bezel, button positions, opacity, or size inside the in-game Controls
                // page.
                touch_layout = state
                    .session
                    .touch_override
                    .clone()
                    .unwrap_or_else(|| TouchLayout::read(&self.home, core.emulator.name));
                state.suit(&mut touch_layout);
                touch_vp = None;
                touch_vp_key = None;
                touch_renderer.invalidate();
                touch_overlay_on = false;
                state.touch_pad.mark_dirty();
            }
            // The view's bar over the game, with the system's keyboard while it takes text.
            if last_view_turn.elapsed() >= VIEW_TURN && over.keeps_awake() {
                last_view_turn = Instant::now();
                over.woken();
            }
            if let Some(over) = over.bar() {
                for typed in keyboard::typed() {
                    keyboard::each(&typed, &mut |text| over.text(text));
                }
                keys.want(bar.keyboard(over), true);
            } else {
                keys.want(None, true);
            }
            bar.sync(&mut state, over.bar(), metrics, keyboard::covers());
            if bar.inset() != bar_inset {
                bar_inset = bar.inset();
                touch_vp = None;
                touch_vp_key = None;
                state.set_host_inset(bar_inset);
            }
            // A game that goes over to another controller gets its controls.
            if last_asked.elapsed() >= crate::touch_controls::ASK_AGAIN {
                last_asked = Instant::now();
                if state.suit(&mut touch_layout) {
                    state.touch_pad.clear();
                    state.touch_pad.mark_dirty();
                    touch_vp = None;
                    touch_vp_key = None;
                }
            }
            // Hide touch controls only when the player actively uses a physical gamepad during
            // gameplay; tapping the screen brings them right back.
            if !state.host_menu && using_touch {
                let mut active_pad = 0;
                state.gamepads.each(|_, pad| active_pad |= pad_held_bits(pad, 0));
                if active_pad != 0 {
                    using_touch = false;
                }
            }
            let show_touch = !state.host_menu && touch_layout.enabled && using_touch;
            if show_touch {
                let aspect = match state.current_shape() {
                    Some(shape) if shape.is_finite() && shape > 0.2 && shape < 5.0 => shape as f32,
                    _ => console_theme(&touch_layout.system).aspect,
                };
                let is_halted = state.halted();
                let frame_due = is_halted || state.woken || Instant::now() >= state.next;
                if let Some(video) = &mut state.video {
                    let win = video.window_pixels();
                    if win.0 > 0 && win.1 > 0 {
                        let [left, top, right, bottom] = metrics.insets;
                        let edges = [left, top, right, bottom.max(bar_inset as f32)];
                        let vp_key = (win, edges.map(f32::to_bits), aspect.to_bits());
                        let (vp, vp_changed) = if touch_vp_key == Some(vp_key)
                            && let Some(cached) = touch_vp
                        {
                            (cached, false)
                        } else {
                            let computed = compute_viewport_for(win, edges, aspect, &touch_layout);
                            let changed = touch_vp.as_ref() != Some(&computed);
                            touch_vp_key = Some(vp_key);
                            (computed, changed)
                        };
                        let now_touch = Instant::now();
                        let upload_due = is_halted
                            || now_touch.saturating_duration_since(last_touch_upload)
                                >= Duration::from_millis(16);
                        let need_sync = vp_changed
                            || !touch_overlay_on
                            || (frame_due && upload_due && state.touch_pad.is_dirty());
                        if need_sync {
                            let _ = state.touch_pad.take_dirty();
                            let was_off = !touch_overlay_on;
                            if vp_changed || was_off {
                                let above =
                                    [0, 0, win.0 as i32, win.1.saturating_sub(bar_inset) as i32];
                                let above = (bar_inset > 0).then_some(above);
                                video.set_picture_bounds(vp.game_bounds.or(above));
                                video.set_overlay_whole(true);
                                if was_off {
                                    touch_renderer.invalidate();
                                }
                            }
                            let uploaded =
                                match touch_renderer.update(&touch_layout, &vp, &state.touch_pad) {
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
                            if uploaded {
                                last_touch_upload = now_touch;
                            }
                            touch_vp = Some(vp);
                            touch_overlay_on = true;
                            state.touch_overlay = true;
                            // Only present immediately when the game loop won't swap on its own
                            // this turn (avoids double VSync `eglSwapBuffers` stalls on touch!).
                            if (uploaded || vp_changed || was_off) && (state.halted() || was_off) {
                                state.redraw();
                            }
                        }
                    }
                }
            } else if touch_overlay_on {
                state.touch_pad.clear();
                state.touch_overlay = false;
                touch_renderer.invalidate();
                if let Some(video) = &mut state.video
                    && !state.host_menu
                {
                    video.set_overlay(None);
                    state.set_host_inset(bar_inset);
                }
                touch_overlay_on = false;
                state.touch_pad.mark_dirty();
            }
            // Without a window, `tick` goes on; a window that could not be drawn in ends it.
            going = state.tick() && !state.quit;
        }
        state.session.keep_saves();
        state.rumble.stop();
        if let Some(video) = &mut state.video {
            video.clear_shared();
        }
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
        let tree = self.ask_java("pickFolder", None, "takePickedFolder")?;
        let name = documents::name(&tree).unwrap_or_else(|| tree.clone());
        Some(PickedFolder { tree, name })
    }

    /// **Reads a QR code with the camera**, or takes what the player pastes instead; `None` when they
    /// left. `hint` is what the camera's screen says. It is in the APK with `ANDROID_SCAN=1`.
    #[cfg(feature = "scan")]
    pub fn scan_code(&mut self, hint: &str) -> Option<String> {
        self.ask_java("scanCode", Some(hint), "takeScanned")
    }

    /// Calls `start` of the activity, with a text if it takes one, which opens another screen, and
    /// then `take` until it answers: the answer, or `None` for none.
    fn ask_java(&mut self, start: &str, with: Option<&str>, take: &str) -> Option<String> {
        use jni::objects::{JObject, JString};
        let app = self.app.clone();
        let vm = VM.get()?;
        let call = |method: &str, with: Option<&str>, signature: &str| -> Option<Option<String>> {
            let mut env = vm.attach_current_thread().ok()?;
            let with = match with {
                Some(text) => Some(JObject::from(env.new_string(text).ok()?)),
                None => None,
            };
            let with: Vec<_> = with.iter().map(jni::objects::JValue::Object).collect();
            // SAFETY: the reference is the activity's own global one, which lives as long as
            // `app`.
            let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
            let value = env.call_method(&activity, method, signature, &with);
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
        let signature = if with.is_some() { "(Ljava/lang/String;)V" } else { "()V" };
        if call(start, with, signature).is_none() {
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
            match call(take, None, "()Ljava/lang/String;")? {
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
                    Heard::Touch(..) | Heard::TouchCancel | Heard::Text(_) => InputStatus::Handled,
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
        let mut dragging = false;
        let mut pad_names: Vec<(i32, String)> = Vec::new();
        let mut last_pad_scan = Instant::now() - Duration::from_secs(10);
        // What the system's keyboard covers is an edge of the window for a view.
        let metrics_now = || {
            let mut now = query_display_metrics(&app);
            now.insets[3] = now.insets[3].max(keyboard::covers() as f32);
            now
        };
        let mut signs = LightBars::default();
        let mut keys = keyboard::Keyboard::new(&app);
        let mut covered = keyboard::covers();
        let mut last_metrics = metrics_now();
        touch.set_scale(last_metrics.scale);
        view.display_metrics(last_metrics);
        let came = |video: &mut Option<Video>| {
            let Some(window) = app.native_window() else { return };
            *video = None;
            match Video::on_android(window, (1, 1)) {
                Ok(new) => *video = Some(new),
                Err(e) => log::error!(target: "video", "cannot draw in the window: {e}"),
            }
        };
        came(&mut video);
        let mut force_draw = true;
        let mut metrics_refresh_until: Option<Instant> = None;
        let mut last_zero_insets_poll = Instant::now();
        // Cached CPU backbuffer so `View::draw` never reads write-combining GPU PBO memory!
        let mut frame_buf: Vec<u8> = Vec::new();
        // Reused GPU 2D UI display list buffer across frames (zero per-frame heap churn).
        let mut ui_frame = crate::ui_gpu::UiFrame::default();
        loop {
            let mut flows = Vec::new();
            let mut redraw = force_draw;
            let next_at = view.next();
            let moves = next_at.map(|at| at.saturating_duration_since(Instant::now()));
            let settle_poll = metrics_refresh_until
                .filter(|&until| Instant::now() < until)
                .map(|_| Duration::from_millis(40));
            // Without a gamepad or anything that moves, it sleeps until an event comes — unless
            // a redraw is immediately needed (after startup, game exit, or folder picker) or a
            // background worker already signalled a wake.
            // Without a window (another app is in front), nothing is drawn or moves.
            let here = video.is_some();
            let moves = moves.map(|at| if here { at } else { at.max(AWAY_TURN) });
            let wait = if (force_draw && here) || pending.load(Ordering::Acquire) {
                Some(Duration::ZERO)
            } else {
                let pad_poll = (here && (pads.any() || view.wants_pads())).then_some(PAD_TURN);
                [pad_poll, moves, settle_poll].into_iter().flatten().min()
            };
            let mut woke_event = false;
            app.poll_events(wait, |event| match event {
                PollEvent::Wake => {
                    pending.store(false, Ordering::Release);
                    woke_event = true;
                }
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    came(&mut video);
                    let m = metrics_now();
                    if m != last_metrics {
                        last_metrics = m;
                        touch.set_scale(m.scale);
                        view.display_metrics(m);
                    }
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
                    let m = metrics_now();
                    if m != last_metrics {
                        last_metrics = m;
                        touch.set_scale(m.scale);
                        view.display_metrics(m);
                    }
                    redraw = true;
                }
                PollEvent::Main(MainEvent::Destroy) => self.destroyed = true,
                _ => {}
            });
            let timer_due = next_at.is_some_and(|at| at <= Instant::now());
            if woke_event || timer_due || pending.swap(false, Ordering::AcqRel) {
                flows.push(view.woken());
            }
            if self.destroyed {
                return false;
            }
            if let Ok(mut events) = app.input_events_iter() {
                while events.next(|event| match activity_input(&mut pads, event) {
                    Heard::Touch(true, at) => {
                        if view.drag(DragPhase::Start, at) {
                            dragging = true;
                        } else {
                            touch.down(at);
                        }
                        InputStatus::Handled
                    }
                    Heard::Touch(false, at) => {
                        if dragging {
                            let _ = view.drag(DragPhase::Move, at);
                        } else {
                            match touch.moved(at) {
                                Touched::Scroll(by) => flows.push(view.scroll(by)),
                                Touched::ScrollX(origin, by) => {
                                    flows.push(view.scroll_x(origin, by))
                                }
                                _ => {}
                            }
                        }
                        InputStatus::Handled
                    }
                    Heard::Tap(at) => {
                        if dragging {
                            dragging = false;
                            let _ = view.drag(DragPhase::End, at);
                        } else {
                            match touch.up(at) {
                                Touched::Scroll(by) => flows.push(view.scroll(by)),
                                Touched::ScrollX(origin, by) => {
                                    flows.push(view.scroll_x(origin, by))
                                }
                                Touched::ScrollEnd => view.scroll_end(),
                                Touched::Tap(at) => flows.push(view.point(at, Point::Touch)),
                                Touched::Nothing => {}
                            }
                        }
                        InputStatus::Handled
                    }
                    Heard::TouchCancel => {
                        if dragging {
                            dragging = false;
                            let _ = view.drag(DragPhase::End, (0.0, 0.0));
                        } else if touch.cancel() {
                            view.scroll_end();
                        }
                        InputStatus::Handled
                    }
                    Heard::Back => {
                        flows.push(view.close());
                        InputStatus::Handled
                    }
                    Heard::Text(typed) => {
                        if view.typing() {
                            flows.push(view.text(&typed));
                            InputStatus::Handled
                        } else {
                            InputStatus::Unhandled
                        }
                    }
                    Heard::Pad(status) => status,
                }) {}
            }
            for typed in keyboard::typed() {
                // Enter closes the keyboard (Keyboard.java).
                let mut say = |text: &str| {
                    if text != "\r" && view.typing() {
                        flows.push(view.text(text));
                    }
                };
                keyboard::each(&typed, &mut say);
            }
            keys.want(view.keyboard(), false);
            signs.want(view.light());
            if covered != keyboard::covers() {
                covered = keyboard::covers();
                metrics_refresh_until = Some(Instant::now() + Duration::from_millis(300));
            }
            let capturing = view.capturing_input();
            let wants_pads = view.wants_pads();
            if wants_pads && last_pad_scan.elapsed() >= Duration::from_millis(500) {
                pad_names = documents::connected_gamepads();
                pads.android.sync_devices(&pad_names);
                last_pad_scan = Instant::now();
            }
            let mut captured_pad: Option<&'static str> = None;
            while let Some((_, ev)) = pads.next_event() {
                if capturing
                    && captured_pad.is_none()
                    && let super::pads::PadEvent::Pressed(button) = ev
                {
                    let is_analog_trigger = wants_pads
                        && matches!(button, PadButton::LeftTrigger2 | PadButton::RightTrigger2);
                    if !is_analog_trigger {
                        let name = super::controls::Controls::pad_source_name(
                            super::controls::Source::Button(button),
                        );
                        if name != "none" {
                            captured_pad = Some(name);
                        }
                    }
                }
            }
            let mut now_held = 0;
            pads.each(|_, pad| now_held |= pad_held_bits(pad, pad_held));
            pad_held = now_held;
            if wants_pads {
                let mut snaps = Vec::new();
                pads.each(|id, pad| {
                    let n = snaps.len() + 1;
                    let name = match id {
                        super::pads::PadId::Android(dev_id) => pad_names
                            .iter()
                            .find(|(d, _)| *d == dev_id)
                            .map(|(_, nm)| nm.clone())
                            .unwrap_or_else(|| format!("Gamepad {n}")),
                        _ => format!("Gamepad {n}"),
                    };
                    snaps.push(PadSnapshot {
                        name,
                        buttons: pad_digital_buttons(pad),
                        sticks: [
                            pad.value(PadAxis::LeftStickX),
                            pad.value(PadAxis::LeftStickY),
                            pad.value(PadAxis::RightStickX),
                            pad.value(PadAxis::RightStickY),
                        ],
                        triggers: [
                            trigger_pressure(pad, PadButton::LeftTrigger2),
                            trigger_pressure(pad, PadButton::RightTrigger2),
                        ],
                    });
                });
                view.pads(&snaps);
            }
            if let Some(name) = captured_pad {
                flows.push(view.captured_pad(name));
            } else if !capturing && !view.lock_gamepad_nav() {
                for button in held.update(now_held, Instant::now()) {
                    view.input_source(InputSource::Gamepad);
                    flows.push(view.press(button));
                }
            }
            if let Some(video) = &mut video {
                let size = video.window_pixels();
                let settling = metrics_refresh_until.is_some_and(|until| Instant::now() < until);
                if size != drawn {
                    metrics_refresh_until = Some(Instant::now() + Duration::from_millis(300));
                }
                // Always refresh display metrics on resize/rotation, while insets settle on the
                // Android UI thread, or periodically if insets haven't arrived yet.
                let poll_zero_insets = last_metrics.insets == [0.0; 4]
                    && last_zero_insets_poll.elapsed() >= Duration::from_millis(500);
                if size != drawn || settling || poll_zero_insets {
                    if poll_zero_insets {
                        last_zero_insets_poll = Instant::now();
                    }
                    let m = metrics_now();
                    if m != last_metrics {
                        last_metrics = m;
                        touch.set_scale(m.scale);
                        view.display_metrics(m);
                        redraw = true;
                    }
                }
                if !settling {
                    metrics_refresh_until = None;
                }
                if size.0 > 0 && size.1 > 0 && (redraw || size != drawn || view.changed()) {
                    drawn = size;
                    force_draw = false;
                    let gpu_on = video.is_gpu_accelerated();
                    view.set_gpu_accelerated(gpu_on);
                    let mut drew_gpu = false;
                    if gpu_on {
                        ui_frame.begin(size, video.gpu_epoch());
                        if view.draw_gpu(&mut ui_frame) && video.draw_ui(&ui_frame) {
                            drew_gpu = true;
                        }
                    }
                    if !drew_gpu {
                        let len = size.0 as usize * size.1 as usize * 4;
                        if frame_buf.len() != len {
                            frame_buf.resize(len, 0);
                        }
                        view.draw(&mut frame_buf, size);
                        video.set_pixels(size, &frame_buf);
                        video.show();
                    }
                }
            }
            if flows.contains(&Flow::Leave) {
                return true;
            }
            // An activity has all of the screen.
            let _ = view.fullscreen();
            let mut away = false;
            if view.pick_folder() {
                let picked = self.pick_folder();
                if self.destroyed {
                    return false;
                }
                view.picked_folder(picked);
                away = true;
            }
            #[cfg(feature = "scan")]
            if let Some(hint) = view.scan_code() {
                let text = self.scan_code(&hint);
                if self.destroyed {
                    return false;
                }
                view.scanned_code(text);
                away = true;
            }
            if away {
                // The window was the other screen's meanwhile (and may have rotated).
                came(&mut video);
                let m = metrics_now();
                if m != last_metrics {
                    last_metrics = m;
                    touch.set_scale(m.scale);
                    view.display_metrics(m);
                }
                drawn = (0, 0);
                force_draw = true;
                metrics_refresh_until = Some(Instant::now() + Duration::from_millis(300));
            }
            if let Some(game) = view.game() {
                // The window has one drawer at a time: the game's, and then the view's again.
                video = None;
                keys.want(None, false);
                let ended = match self.run_game(game, Over::View(view)) {
                    Ended::Quit => ShellEnded::Quit,
                    Ended::Failed(why) => ShellEnded::Failed(why),
                    Ended::Destroyed => return false,
                };
                // What is held when the game ends is no press.
                while pads.next_event().is_some() {}
                held.rest(Instant::now());
                touch.cancel();
                dragging = false;
                view.ended(ended);
                came(&mut video);
                let m = metrics_now();
                if m != last_metrics {
                    last_metrics = m;
                    touch.set_scale(m.scale);
                    view.display_metrics(m);
                }
                drawn = (0, 0);
                force_draw = true;
                metrics_refresh_until = Some(Instant::now() + Duration::from_millis(300));
            }
        }
    }
}

/// Who draws over a game: the core's own menu, a front end's, or a view with its menu and its bar.
enum Over<'a> {
    Core,
    Menu(&'a mut dyn GameMenu),
    View(&'a mut dyn View),
}

impl Over<'_> {
    fn menu(&mut self) -> Option<&mut dyn GameMenu> {
        match self {
            Self::Core => None,
            Self::Menu(menu) => Some(&mut **menu),
            Self::View(view) => view.game_menu(),
        }
    }

    fn bar(&mut self) -> Option<&mut dyn crate::shell::GameBar> {
        match self {
            Self::View(view) => view.game_bar(),
            _ => None,
        }
    }

    /// Whether the view's own work goes on during the game.
    fn keeps_awake(&mut self) -> bool {
        self.bar().is_some_and(|bar| bar.keeps_view_awake())
    }

    fn woken(&mut self) {
        if let Self::View(view) = self {
            let _ = view.woken();
        }
    }
}

/// How often a view that stays awake during a game has its turn.
const VIEW_TURN: Duration = Duration::from_millis(50);

/// How often the app looks whether the file picker has answered.
const PICKER_TURN: Duration = Duration::from_millis(100);

/// The least time between two turns of a view while the app has no window.
const AWAY_TURN: Duration = Duration::from_millis(500);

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

/// Queries Android display density and safe-area insets (system bars + display cutout) from
/// `ForgeActivity`.
fn query_display_metrics(app: &AndroidApp) -> DisplayMetrics {
    use jni::objects::{JIntArray, JObject};
    let mut metrics = DisplayMetrics { scale: 1.0, insets: [0.0; 4], touch: true, dark_mode: None };
    let Some(vm) = VM.get() else { return metrics };
    let Ok(mut env) = vm.attach_current_thread() else { return metrics };
    // SAFETY: the reference is the activity's own global one, which lives as long as `app`.
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    if let Ok(scale) = env.call_method(&activity, "displayScale", "()F", &[]).and_then(|v| v.f())
        && scale.is_finite()
        && scale > 0.0
    {
        metrics.scale = scale;
    }
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    if let Ok(dark) = env.call_method(&activity, "isDarkMode", "()Z", &[]).and_then(|v| v.z()) {
        metrics.dark_mode = Some(dark);
    }
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    if let Ok(obj) = env.call_method(&activity, "safeInsets", "()[I", &[]).and_then(|v| v.l())
        && !obj.is_null()
    {
        let arr = JIntArray::from(obj);
        let mut raw = [0i32; 4];
        if env.get_array_length(&arr).ok() == Some(4)
            && env.get_int_array_region(&arr, 0, &mut raw).is_ok()
        {
            metrics.insets = [
                raw[0].max(0) as f32,
                raw[1].max(0) as f32,
                raw[2].max(0) as f32,
                raw[3].max(0) as f32,
            ];
        }
    }
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    metrics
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
        self.hints.rest();
        self.session.console.run(false);
        if let Some(audio) = &self.audio {
            audio.pause(true);
        }
    }

    /// Reads what the activity was given: the gamepads' buttons and axes, Back, multi-touch
    /// controls during gameplay, and raw touch points while a front end's own menu is open.
    fn read_input(
        &mut self,
        app: &AndroidApp,
        touch_layout: &TouchLayout,
        touch_vp: Option<&ViewportLayout>,
        using_touch: &mut bool,
        (bar, mut over): (&mut bar::Bar, Option<&mut dyn crate::shell::GameBar>),
    ) -> Vec<MenuTouch> {
        let mut touches = Vec::new();
        let Ok(mut events) = app.input_events_iter() else { return touches };
        let menu = self.host_menu;
        while events.next(|event| {
            // The bar over the game has the fingers that come down on it.
            if !menu
                && let Some(over) = over.as_deref_mut()
                && let InputEvent::MotionEvent(motion) = event
                && u32::from(motion.source()) & TOUCHSCREEN == TOUCHSCREEN
                && bar.touch(over, motion)
            {
                return InputStatus::Handled;
            }
            // During active gameplay (menu closed), process full multi-touch pointers directly
            // for the per-system on-screen controller.
            if !menu
                && touch_layout.enabled
                && let InputEvent::MotionEvent(motion) = event
                && u32::from(motion.source()) & TOUCHSCREEN == TOUCHSCREEN
            {
                let action = motion.action();
                if !*using_touch {
                    if matches!(action, MotionAction::Down | MotionAction::PointerDown) {
                        *using_touch = true;
                        self.touch_pad.mark_dirty();
                    }
                    return InputStatus::Handled;
                }
                if let Some(vp) = touch_vp {
                    match action {
                        MotionAction::Down | MotionAction::PointerDown => {
                            let ptr = motion.pointer_at_index(motion.pointer_index());
                            if self.touch_pad.pointer_down(
                                ptr.pointer_id(),
                                (ptr.x(), ptr.y()),
                                touch_layout,
                                vp,
                            ) {
                                self.touch_pad.clear();
                                self.toggle_menu();
                            }
                        }
                        MotionAction::Move => {
                            for ptr in motion.pointers() {
                                self.touch_pad.pointer_move(
                                    ptr.pointer_id(),
                                    (ptr.x(), ptr.y()),
                                    touch_layout,
                                    vp,
                                );
                            }
                        }
                        MotionAction::Up | MotionAction::PointerUp => {
                            let ptr = motion.pointer_at_index(motion.pointer_index());
                            self.touch_pad.pointer_up(ptr.pointer_id(), touch_layout, vp);
                        }
                        MotionAction::Cancel => self.touch_pad.clear(),
                        _ => {}
                    }
                }
                return InputStatus::Handled;
            }
            // Without controls on the screen, a finger is the mouse, as for a console's own touch
            // screen.
            if !menu
                && !touch_layout.enabled
                && self.session.console.uses_mouse()
                && let InputEvent::MotionEvent(motion) = event
                && u32::from(motion.source()) & TOUCHSCREEN == TOUCHSCREEN
            {
                let finger = motion.pointer_at_index(0);
                self.mouse.at = Some((f64::from(finger.x()), f64::from(finger.y())));
                match motion.action() {
                    MotionAction::Down => self.mouse.button(0, true),
                    MotionAction::Up | MotionAction::Cancel => self.mouse.button(0, false),
                    _ => {}
                }
                return InputStatus::Handled;
            }
            match activity_input(&mut self.gamepads, event) {
                Heard::Back if menu && self.menu_by == MenuBy::Host => {
                    touches.push(MenuTouch::Back);
                    InputStatus::Handled
                }
                Heard::Back => {
                    let closed = !menu && over.as_deref_mut().is_some_and(|over| bar.back(over));
                    if !closed {
                        self.toggle_menu();
                    }
                    InputStatus::Handled
                }
                Heard::Text(typed) if !menu => {
                    if let Some(over) = over.as_deref_mut().filter(|over| over.typing()) {
                        over.text(&typed);
                    }
                    InputStatus::Handled
                }
                Heard::Touch(true, at) if menu => {
                    touches.push(MenuTouch::Down(at));
                    InputStatus::Handled
                }
                Heard::Touch(false, at) if menu => {
                    touches.push(MenuTouch::Move(at));
                    InputStatus::Handled
                }
                Heard::Tap(at) if menu => {
                    touches.push(MenuTouch::Up(at));
                    InputStatus::Handled
                }
                Heard::TouchCancel if menu => {
                    touches.push(MenuTouch::Cancel);
                    InputStatus::Handled
                }
                Heard::Tap(_) | Heard::Touch(..) | Heard::TouchCancel | Heard::Text(_) => {
                    InputStatus::Handled
                }
                Heard::Pad(status) => status,
            }
        }) {}
        touches
    }

    /// A front end's own menu over the game: it follows the app, is told what the gamepads and
    /// fingers do, and is drawn when it changed.
    #[allow(clippy::too_many_arguments)]
    fn game_menu(
        &mut self,
        host: &mut MenuHost,
        menu: &mut dyn GameMenu,
        touch: &mut Touch,
        dragging: &mut bool,
        touches: Vec<MenuTouch>,
        pad_names: &mut Vec<(i32, String)>,
        last_pad_scan: &mut Instant,
    ) {
        let mut held = 0;
        self.gamepads.each(|_, pad| held |= pad_held_bits(pad, 0));
        let was_open = host.open;
        if !host.follow(self, menu, held) {
            if was_open {
                touch.cancel();
                *dragging = false;
            }
            return;
        }
        if !was_open {
            // Reset any in-flight touch gesture from gameplay (e.g. the finger that tapped the
            // on-screen MENU button) so lifting it never clicks inside the newly opened menu.
            touch.cancel();
            *dragging = false;
        } else {
            let capturing = menu.capturing_input();
            let wants_pads = menu.wants_pads();
            if wants_pads && !*dragging && last_pad_scan.elapsed() >= Duration::from_millis(1000) {
                *pad_names = documents::connected_gamepads();
                self.gamepads.android.sync_devices(pad_names);
                *last_pad_scan = Instant::now();
            }
            let mut captured_pad: Option<&'static str> = None;
            if capturing || wants_pads {
                while let Some((_, ev)) = self.gamepads.next_event() {
                    if capturing
                        && captured_pad.is_none()
                        && let super::pads::PadEvent::Pressed(button) = ev
                    {
                        let is_analog_trigger = wants_pads
                            && matches!(button, PadButton::LeftTrigger2 | PadButton::RightTrigger2);
                        if !is_analog_trigger {
                            let name = super::controls::Controls::pad_source_name(
                                super::controls::Source::Button(button),
                            );
                            if name != "none" {
                                captured_pad = Some(name);
                            }
                        }
                    }
                }
            }
            if wants_pads {
                let mut snaps = Vec::new();
                self.gamepads.each(|id, pad| {
                    let n = snaps.len() + 1;
                    let name = match id {
                        super::pads::PadId::Android(dev_id) => pad_names
                            .iter()
                            .find(|(d, _)| *d == dev_id)
                            .map(|(_, nm)| nm.clone())
                            .unwrap_or_else(|| format!("Gamepad {n}")),
                        _ => format!("Gamepad {n}"),
                    };
                    snaps.push(PadSnapshot {
                        name,
                        buttons: pad_digital_buttons(pad),
                        sticks: [
                            pad.value(PadAxis::LeftStickX),
                            pad.value(PadAxis::LeftStickY),
                            pad.value(PadAxis::RightStickX),
                            pad.value(PadAxis::RightStickY),
                        ],
                        triggers: [
                            trigger_pressure(pad, PadButton::LeftTrigger2),
                            trigger_pressure(pad, PadButton::RightTrigger2),
                        ],
                    });
                });
                menu.pads(&snaps);
            }
            if let Some(name) = captured_pad {
                let flow = menu.captured_pad(name, self);
                if host.flow(self, flow) {
                    return;
                }
            } else if !capturing && !menu.lock_gamepad_nav() {
                host.pads(self, menu, held);
                if !host.open {
                    return;
                }
            }
            for ev in touches {
                let flow = match ev {
                    MenuTouch::Down(at) => {
                        if menu.drag(DragPhase::Start, at, self) {
                            *dragging = true;
                        } else {
                            touch.down(at);
                        }
                        MenuFlow::Stay
                    }
                    MenuTouch::Move(at) => {
                        if *dragging {
                            let _ = menu.drag(DragPhase::Move, at, self);
                            MenuFlow::Stay
                        } else {
                            match touch.moved(at) {
                                Touched::Scroll(by) => menu.scroll(by, self),
                                Touched::ScrollX(origin, by) => menu.scroll_x(origin, by, self),
                                _ => MenuFlow::Stay,
                            }
                        }
                    }
                    MenuTouch::Up(at) => {
                        if *dragging {
                            *dragging = false;
                            let _ = menu.drag(DragPhase::End, at, self);
                            MenuFlow::Stay
                        } else {
                            match touch.up(at) {
                                Touched::Tap(at) => menu.point(at, Point::Touch, self),
                                Touched::Scroll(by) => menu.scroll(by, self),
                                Touched::ScrollX(origin, by) => menu.scroll_x(origin, by, self),
                                Touched::ScrollEnd => {
                                    menu.scroll_end();
                                    MenuFlow::Stay
                                }
                                Touched::Nothing => MenuFlow::Stay,
                            }
                        }
                    }
                    MenuTouch::Cancel => {
                        if *dragging {
                            *dragging = false;
                            let _ = menu.drag(DragPhase::End, (0.0, 0.0), self);
                        } else if touch.cancel() {
                            menu.scroll_end();
                        }
                        MenuFlow::Stay
                    }
                    MenuTouch::Back => menu.back(self),
                };
                if host.flow(self, flow) {
                    return;
                }
            }
            let _ = menu.tick();
        }
        host.draw(self, menu);
    }
}

/// Raw touchscreen events queued for the in-game pause menu.
enum MenuTouch {
    Down((f64, f64)),
    Move((f64, f64)),
    Up((f64, f64)),
    Cancel,
    /// Android's Back: out of a page, and then out of the menu.
    Back,
}

/// What an input event of the activity was, besides a gamepad's.
enum Heard {
    /// Back was pressed.
    Back,
    /// The screen was tapped here, in the window's pixels: a finger was lifted.
    Tap((f64, f64)),
    /// A finger touched the screen here (`true`), or moved to here (`false`).
    Touch(bool, (f64, f64)),
    /// An active touch gesture was cancelled by the system.
    TouchCancel,
    /// Printable text, backspace (`\x08`), or pasted clipboard text from a keyboard.
    Text(String),
    /// A gamepad's, which the pads were told; or nothing that the app reads.
    Pad(InputStatus),
}

/// Whether the system's bars have dark signs, for a light view. A game has light ones.
#[derive(Default)]
struct LightBars(bool);

impl LightBars {
    fn want(&mut self, on: bool) {
        if self.0 == on {
            return;
        }
        self.0 = on;
        let asked = documents::call("the system's bars", |env, activity| {
            let on = [jni::objects::JValue::Bool(on.into())];
            env.call_method(activity, "lightBars", "(Z)V", &on).map(|_| ())
        });
        if let Err(e) = asked {
            log::warn!(target: "app", "{e}");
        }
    }
}

impl Drop for LightBars {
    fn drop(&mut self) {
        self.want(false);
    }
}

/// Translates an Android hardware/emulator key press into text for [`View::text`].
fn key_text(code: Keycode, meta: android_activity::input::MetaState) -> Option<String> {
    if meta.ctrl_on() {
        if code == Keycode::V {
            return documents::read_clipboard();
        }
        return None;
    }
    let shift = meta.shift_on();
    let ch = match code {
        Keycode::Del => return Some("\x08".into()),
        Keycode::Space => ' ',
        Keycode::A => {
            if shift {
                'A'
            } else {
                'a'
            }
        }
        Keycode::B => {
            if shift {
                'B'
            } else {
                'b'
            }
        }
        Keycode::C => {
            if shift {
                'C'
            } else {
                'c'
            }
        }
        Keycode::D => {
            if shift {
                'D'
            } else {
                'd'
            }
        }
        Keycode::E => {
            if shift {
                'E'
            } else {
                'e'
            }
        }
        Keycode::F => {
            if shift {
                'F'
            } else {
                'f'
            }
        }
        Keycode::G => {
            if shift {
                'G'
            } else {
                'g'
            }
        }
        Keycode::H => {
            if shift {
                'H'
            } else {
                'h'
            }
        }
        Keycode::I => {
            if shift {
                'I'
            } else {
                'i'
            }
        }
        Keycode::J => {
            if shift {
                'J'
            } else {
                'j'
            }
        }
        Keycode::K => {
            if shift {
                'K'
            } else {
                'k'
            }
        }
        Keycode::L => {
            if shift {
                'L'
            } else {
                'l'
            }
        }
        Keycode::M => {
            if shift {
                'M'
            } else {
                'm'
            }
        }
        Keycode::N => {
            if shift {
                'N'
            } else {
                'n'
            }
        }
        Keycode::O => {
            if shift {
                'O'
            } else {
                'o'
            }
        }
        Keycode::P => {
            if shift {
                'P'
            } else {
                'p'
            }
        }
        Keycode::Q => {
            if shift {
                'Q'
            } else {
                'q'
            }
        }
        Keycode::R => {
            if shift {
                'R'
            } else {
                'r'
            }
        }
        Keycode::S => {
            if shift {
                'S'
            } else {
                's'
            }
        }
        Keycode::T => {
            if shift {
                'T'
            } else {
                't'
            }
        }
        Keycode::U => {
            if shift {
                'U'
            } else {
                'u'
            }
        }
        Keycode::V => {
            if shift {
                'V'
            } else {
                'v'
            }
        }
        Keycode::W => {
            if shift {
                'W'
            } else {
                'w'
            }
        }
        Keycode::X => {
            if shift {
                'X'
            } else {
                'x'
            }
        }
        Keycode::Y => {
            if shift {
                'Y'
            } else {
                'y'
            }
        }
        Keycode::Z => {
            if shift {
                'Z'
            } else {
                'z'
            }
        }
        Keycode::Keycode0 => {
            if shift {
                ')'
            } else {
                '0'
            }
        }
        Keycode::Keycode1 => {
            if shift {
                '!'
            } else {
                '1'
            }
        }
        Keycode::Keycode2 => {
            if shift {
                '@'
            } else {
                '2'
            }
        }
        Keycode::Keycode3 => {
            if shift {
                '#'
            } else {
                '3'
            }
        }
        Keycode::Keycode4 => {
            if shift {
                '$'
            } else {
                '4'
            }
        }
        Keycode::Keycode5 => {
            if shift {
                '%'
            } else {
                '5'
            }
        }
        Keycode::Keycode6 => {
            if shift {
                '^'
            } else {
                '6'
            }
        }
        Keycode::Keycode7 => {
            if shift {
                '&'
            } else {
                '7'
            }
        }
        Keycode::Keycode8 => {
            if shift {
                '*'
            } else {
                '8'
            }
        }
        Keycode::Keycode9 => {
            if shift {
                '('
            } else {
                '9'
            }
        }
        Keycode::Minus => {
            if shift {
                '_'
            } else {
                '-'
            }
        }
        Keycode::Equals => {
            if shift {
                '+'
            } else {
                '='
            }
        }
        Keycode::Period => {
            if shift {
                '>'
            } else {
                '.'
            }
        }
        Keycode::Comma => {
            if shift {
                '<'
            } else {
                ','
            }
        }
        Keycode::Slash => {
            if shift {
                '?'
            } else {
                '/'
            }
        }
        Keycode::Semicolon => {
            if shift {
                ':'
            } else {
                ';'
            }
        }
        Keycode::Apostrophe => {
            if shift {
                '"'
            } else {
                '\''
            }
        }
        _ => return None,
    };
    Some(ch.to_string())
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
            let source = u32::from(key.source());
            if code == Keycode::Back {
                // Ignore gamepad fallback BACK (from Android's Generic.kcm `key BUTTON_B { fallback BACK }`)
                // so a controller's B button is never hijacked as system Back.
                if source & GAMEPAD == GAMEPAD {
                    return Heard::Pad(InputStatus::Handled);
                }
                if down && key.repeat_count() == 0 {
                    return Heard::Back;
                }
                return Heard::Pad(InputStatus::Handled);
            }
            match pad_button(code) {
                Some(button)
                    if source & GAMEPAD == GAMEPAD
                        || source & DPAD == DPAD
                        || is_pad_only(code) =>
                {
                    pads.android.button(key.device_id(), button, down);
                    Heard::Pad(InputStatus::Handled)
                }
                _ if down => key_text(code, key.meta_state())
                    .map_or(Heard::Pad(InputStatus::Unhandled), Heard::Text),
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
                    MotionAction::Cancel => return Heard::TouchCancel,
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
