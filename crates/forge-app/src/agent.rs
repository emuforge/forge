//! **Headless real-app agent host** for driving any [`View`], its [`GameMenu`], and real
//! launched [`crate::shell::Game`] cores over NDJSON (or directly from Rust tests) without a
//! window or display server.
//!
//! Designed for fast, deterministic UI development and verification across desktop, handheld, and
//! mobile layouts:
//!
//! - Exercises all four input methods (gamepad, keyboard, mouse, touch) through the real [`View`]
//!   and [`GameMenu`] traits, plus real core frame stepping (`Devices::None`).
//! - Returns structured semantic element trees, ASCII spatial block layout maps, screen
//!   real-estate dead-zone budgets, geometric directional focus deltas, and structural lints from
//!   [`crate::ui_inspect`].
//! - Supports `render_png` (both raw pixels and debug-annotated hitboxes/regions/lints) as a
//!   first-class visual escape hatch whenever an agent or human wants to inspect actual pixels.

use std::fs::File;
use std::io::{BufRead, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde_json::{Value, json};

use crate::control::Control;
use crate::shell::{
    Button, DisplayMetrics, DragPhase, Ended, Flow, InputSource, MenuFlow, PAD_GUIDE, PAD_L3,
    PAD_R3, PadSnapshot, Point, Touch, Touched, View, WindowCommand,
};
use crate::standalone::{App, Input, MenuBy, PLAYERS, Waker, open_game_headless};
use crate::ui_inspect::{
    FocusDelta, InspectRect, UiRecorder, UiRegionKind, UiSnapshot, UiStateSummary,
};

/// Named viewport presets covering desktop, handheld, and mobile form factors.
pub const PRESETS: &[(&str, (u32, u32), DisplayMetrics)] = &[
    (
        "desktop-1080p",
        (1920, 1080),
        DisplayMetrics { scale: 1.0, insets: [0.0; 4], touch: false, dark_mode: Some(true) },
    ),
    (
        "desktop-720p",
        (1280, 720),
        DisplayMetrics { scale: 1.0, insets: [0.0; 4], touch: false, dark_mode: Some(true) },
    ),
    (
        "handheld-800p",
        (1280, 800),
        DisplayMetrics { scale: 1.0, insets: [0.0; 4], touch: true, dark_mode: Some(true) },
    ),
    (
        "mobile-portrait",
        (390, 844),
        DisplayMetrics {
            scale: 1.0,
            insets: [0.0, 44.0, 0.0, 34.0],
            touch: true,
            dark_mode: Some(true),
        },
    ),
    (
        "mobile-landscape",
        (844, 390),
        DisplayMetrics {
            scale: 1.0,
            insets: [44.0, 0.0, 44.0, 21.0],
            touch: true,
            dark_mode: Some(true),
        },
    ),
];

/// Headless driver for a [`View`], its [`crate::shell::GameMenu`], and launched [`App`] games.
pub struct AgentHost<'a> {
    view: &'a mut dyn View,
    size: (u32, u32),
    display: DisplayMetrics,
    pending_wake: Arc<AtomicBool>,
    playing: Option<App>,
    game_menu_open: bool,
    game_inputs: [Input; PLAYERS],
    touch: Touch,
    last_snapshot: Option<UiSnapshot>,
    last_window_cmd: Option<WindowCommand>,
    last_flow: Flow,
    quit: bool,
}

impl<'a> AgentHost<'a> {
    /// Creates a headless agent host for `view` at a default `1280x720` desktop viewport.
    pub fn new(view: &'a mut dyn View) -> Self {
        let pending = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&pending);
        let (waker, _) = Waker::once(move || flag.store(true, Ordering::Release));
        let display =
            DisplayMetrics { scale: 1.0, insets: [0.0; 4], touch: false, dark_mode: Some(true) };
        view.shown(waker);
        view.set_gpu_accelerated(false);
        view.display_metrics(display);
        let mut touch = Touch::default();
        touch.set_scale(display.scale);
        Self {
            view,
            size: (1280, 720),
            display,
            pending_wake: pending,
            playing: None,
            game_menu_open: false,
            game_inputs: [Input::default(); PLAYERS],
            touch,
            last_snapshot: None,
            last_window_cmd: None,
            last_flow: Flow::Stay,
            quit: false,
        }
    }

    /// Runs an interactive NDJSON command loop over `reader` and `writer` until EOF or `quit`.
    ///
    /// # Errors
    /// Returns an I/O error if reading or writing fails.
    pub fn run_io<R: BufRead, W: Write>(
        &mut self,
        reader: R,
        mut writer: W,
    ) -> std::io::Result<()> {
        let hello = json!({
            "event": "hello",
            "protocol": "emuforge-ui-agent/0.1",
            "viewport": [self.size.0, self.size.1],
            "presets": PRESETS.iter().map(|(n, _, _)| *n).collect::<Vec<_>>(),
        });
        writeln!(writer, "{hello}")?;
        writer.flush()?;

        for line in reader.lines() {
            let line = line?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let reply = match serde_json::from_str::<Value>(trimmed) {
                Ok(req) => self.handle(&req),
                Err(e) => json!({ "error": { "code": "bad_json", "message": e.to_string() } }),
            };
            writeln!(writer, "{reply}")?;
            writer.flush()?;
            if self.quit {
                break;
            }
        }
        Ok(())
    }

    /// Runs an interactive NDJSON loop on standard input and standard output.
    ///
    /// # Errors
    /// Returns an I/O error if reading stdin or writing stdout fails.
    pub fn run_stdio(&mut self) -> std::io::Result<()> {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        self.run_io(stdin.lock(), BufWriter::new(stdout.lock()))
    }

    /// Captures the current analyzed [`UiSnapshot`] without mutating UI navigation state.
    pub fn capture_snapshot(&mut self) -> UiSnapshot {
        self.drain_wake();
        let mut rec = UiRecorder::new();
        if let Some(app) = &self.playing {
            if self.game_menu_open {
                rec.set_state(UiStateSummary {
                    mode: "in_game_menu".into(),
                    screen_stack: vec!["in_game".into(), "menu".into()],
                    ..UiStateSummary::default()
                });
                if let Some(menu) = self.view.game_menu() {
                    menu.inspect(self.size, app, &mut rec);
                }
            } else {
                let (gw, gh) = app.picture().0;
                rec.set_state(UiStateSummary {
                    mode: "in_game".into(),
                    screen_stack: vec!["in_game".into()],
                    extra: json!({
                        "emulator": app.session.emulator.name,
                        "game": app.session.name,
                        "frame": app.frame(),
                        "paused": app.paused(),
                        "picture_size": [gw, gh],
                        "buttons": app.session.emulator.buttons.iter().map(|b| b.name).collect::<Vec<_>>(),
                    }),
                    ..UiStateSummary::default()
                });
                rec.push_region(
                    UiRegionKind::Library,
                    "game_viewport",
                    app.session.name.clone(),
                    InspectRect::new(0.0, 0.0, self.size.0 as f32, self.size.1 as f32),
                );
            }
        } else {
            rec.set_state(UiStateSummary {
                mode: "frontend".into(),
                typing: self.view.typing(),
                capturing_input: self.view.capturing_input(),
                ..UiStateSummary::default()
            });
            self.view.inspect(self.size, &mut rec);
        }
        let snap = rec.finish(self.size, self.display);
        self.last_snapshot = Some(snap.clone());
        snap
    }

    /// Executes one JSON command and returns its JSON response.
    pub fn handle(&mut self, req: &Value) -> Value {
        let id = req.get("id").cloned();
        let Some(cmd) = req.get("cmd").or_else(|| req.get("call")).and_then(Value::as_str) else {
            return wrap_reply(id, Err(("bad_request", "missing string field 'cmd'".into())));
        };

        let result = match cmd {
            "hello" => Ok(json!({
                "protocol": "emuforge-ui-agent/0.1",
                "mode": self.mode_str(),
                "viewport": [self.size.0, self.size.1],
                "presets": PRESETS.iter().map(|(n, (w, h), d)| json!({
                    "name": n,
                    "size": [w, h],
                    "scale": d.scale,
                    "insets": d.insets,
                    "touch": d.touch,
                })).collect::<Vec<_>>(),
                "commands": [
                    "hello", "snapshot", "layout", "resize", "set_locale",
                    "pad_press", "pad_hold", "pad_snapshot", "capture_pad",
                    "key_press", "type_text", "find", "capture_key", "close",
                    "click", "double_click", "right_click", "click_ref", "scroll", "scroll_x", "drag",
                    "tap", "tap_ref", "swipe",
                    "tick", "settle", "game_input", "step_frames", "open_game_menu", "close_game_menu",
                    "bar", "bar_click", "bar_pointer", "bar_press", "bar_text", "bar_toggle",
                    "audit_nav", "audit_matrix", "render_png", "batch", "quit"
                ],
            })),
            "snapshot" => {
                let grid = parse_grid_arg(req.get("grid"), false);
                let include_text =
                    req.get("include_text").and_then(Value::as_bool).unwrap_or(false);
                let snap = self.capture_snapshot();
                Ok(self.decorate_snapshot(&snap, grid, include_text))
            }
            "layout" => {
                let grid = parse_grid_arg(req.get("grid"), true).or(Some((80, 28)));
                let snap = self.capture_snapshot();
                Ok(json!({
                    "mode": self.mode_str(),
                    "ascii_grid": snap.render_ascii(grid.unwrap_or((80, 28)).0, grid.unwrap_or((80, 28)).1),
                    "focus": snap.focused().map(|f| json!({ "id": f.id, "label": f.meta.label, "rect": f.rect.to_json() })),
                    "real_estate": snap.real_estate.to_json(),
                    "lints": snap.lints.iter().map(crate::ui_inspect::UiLint::to_json).collect::<Vec<_>>(),
                }))
            }
            "resize" => self.cmd_resize(req),
            "set_locale" => {
                let tag = req.get("locale").and_then(Value::as_str);
                self.view.set_locale_hint(tag);
                let grid = parse_grid_arg(req.get("grid"), false);
                let snap = self.capture_snapshot();
                Ok(self.decorate_snapshot(&snap, grid, false))
            }
            "pad_press" => self.cmd_pad_press(req, 1),
            "pad_hold" => {
                let repeats = req
                    .get("repeats")
                    .and_then(Value::as_u64)
                    .or_else(|| req.get("ms").and_then(Value::as_u64).map(|ms| (ms / 90).max(1)))
                    .unwrap_or(3)
                    .clamp(1, 50) as usize;
                self.cmd_pad_press(req, repeats)
            }
            "pad_snapshot" => self.cmd_pad_snapshot(req),
            "capture_pad" => self.cmd_capture_pad(req),
            "key_press" => self.cmd_key_press(req),
            "type_text" => self.cmd_type_text(req),
            "find" => self.cmd_find(),
            "capture_key" => self.cmd_capture_key(req),
            "close" => self.cmd_close(),
            "click" => self.cmd_point(req, Point::Click),
            "double_click" => self.cmd_point(req, Point::DoubleClick),
            "right_click" => self.cmd_point(req, Point::RightClick),
            "tap" => self.cmd_point(req, Point::Touch),
            "click_ref" => self.cmd_point_ref(req, Point::Click),
            "tap_ref" => self.cmd_point_ref(req, Point::Touch),
            "scroll" => self.cmd_scroll(req),
            "scroll_x" => self.cmd_scroll_x(req),
            "drag" => self.cmd_drag(req),
            "swipe" => self.cmd_swipe(req),
            "tick" => self.cmd_tick(req),
            "settle" => self.cmd_settle(req),
            "game_input" => self.cmd_game_input(req),
            "step_frames" => self.cmd_step_frames(req),
            "bar" => Ok(self.bar_json()),
            "bar_click" => {
                let at = (
                    req.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                    req.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                );
                let taken = self.view.game_bar().is_some_and(|bar| {
                    use crate::shell::Pointer;
                    bar.shows() && {
                        bar.pointer(at, Pointer::Move);
                        let down = bar.pointer(at, Pointer::Down);
                        bar.pointer(at, Pointer::Up) || down
                    }
                });
                self.sync_bar();
                Ok(json!({ "taken": taken, "bar": self.bar_json() }))
            }
            "bar_pointer" => {
                use crate::shell::Pointer;
                let at = (
                    req.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                    req.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                );
                let what = match req.get("what").and_then(Value::as_str) {
                    Some("down") => Pointer::Down,
                    Some("up") => Pointer::Up,
                    _ => Pointer::Move,
                };
                let taken =
                    self.view.game_bar().is_some_and(|bar| bar.shows() && bar.pointer(at, what));
                self.sync_bar();
                Ok(json!({ "taken": taken, "bar": self.bar_json() }))
            }
            "bar_press" => {
                let name = req.get("button").and_then(Value::as_str).unwrap_or_default();
                match parse_button(name) {
                    Some(button) => {
                        if let Some(bar) = self.view.game_bar() {
                            bar.press(button);
                        }
                        self.sync_bar();
                        Ok(json!({ "bar": self.bar_json() }))
                    }
                    None => Err(("bad_button", format!("no button {name:?}"))),
                }
            }
            "bar_text" => {
                let text = req.get("text").and_then(Value::as_str).unwrap_or_default().to_owned();
                if let Some(bar) = self.view.game_bar() {
                    bar.text(&text);
                }
                self.sync_bar();
                Ok(self.bar_json())
            }
            "bar_toggle" => {
                if let Some(bar) = self.view.game_bar() {
                    bar.toggle();
                }
                self.sync_bar();
                Ok(self.bar_json())
            }
            "open_game_menu" => self.cmd_open_game_menu(),
            "close_game_menu" => self.cmd_close_game_menu(),
            "audit_nav" => self.cmd_audit_nav(req),
            "audit_matrix" => self.cmd_audit_matrix(req),
            "render_png" => self.cmd_render_png(req),
            "batch" => self.cmd_batch(req),
            "quit" => {
                self.quit = true;
                Ok(json!({ "quit": true }))
            }
            other => Err(("unknown_cmd", format!("unknown command '{other}'"))),
        };

        wrap_reply(id, result)
    }

    fn mode_str(&self) -> &'static str {
        if self.playing.is_none() {
            "frontend"
        } else if self.game_menu_open {
            "in_game_menu"
        } else {
            "in_game"
        }
    }

    fn drain_wake(&mut self) {
        if self.pending_wake.swap(false, Ordering::AcqRel) {
            self.last_flow = self.view.woken();
        }
    }

    fn decorate_snapshot(
        &self,
        snap: &UiSnapshot,
        grid: Option<(usize, usize)>,
        include_text: bool,
    ) -> Value {
        let mut val = snap.to_json(grid, include_text);
        let now = Instant::now();
        let next_wake_ms = if self.playing.is_none() {
            self.view.next().map(|t| t.saturating_duration_since(now).as_millis() as u64)
        } else {
            None
        };
        val["runtime"] = json!({
            "changed": self.playing.is_none() && self.view.changed(),
            "idle": self.playing.is_none() && !self.view.changed() && next_wake_ms.is_none(),
            "next_wake_ms": next_wake_ms,
            "flow": if self.last_flow == Flow::Leave { "leave" } else { "stay" },
            "window_command": self.last_window_cmd.map(window_cmd_str),
            "game": self.game_status_json(),
        });
        val
    }

    fn game_status_json(&self) -> Value {
        let Some(app) = &self.playing else {
            return Value::Null;
        };
        let ((gw, gh), px) = app.picture();
        json!({
            "emulator": app.session.emulator.name,
            "title": app.session.name,
            "frame": app.frame(),
            "paused": app.paused(),
            "menu_open": self.game_menu_open,
            "stopped": app.stopped_reason(),
            "picture_size": [gw, gh],
            "frame_hash": format!("{:016x}", fnv1a_64(&px)),
            "buttons": app.session.emulator.buttons.iter().map(|b| b.name).collect::<Vec<_>>(),
        })
    }

    fn post_action_sync(&mut self) -> Result<bool, (&'static str, String)> {
        self.last_window_cmd = self.view.window_command();
        if self.playing.is_none()
            && let Some(mut game) = self.view.game()
        {
            let menu_by = if self.view.game_menu().is_some() { MenuBy::Host } else { MenuBy::Core };
            let ports = game.ports.take();
            match open_game_headless(game, menu_by) {
                Ok(mut app) => {
                    if let Some(ports) = ports {
                        app.set_ports(ports);
                    }
                    let _ = app.step_headless(self.game_inputs);
                    self.playing = Some(app);
                    self.game_menu_open = false;
                    return Ok(true);
                }
                Err(e) => {
                    self.view.ended(Ended::Failed(e.clone()));
                    return Err(("game_launch_failed", e));
                }
            }
        }
        // If a running game ended or quit from the in-game menu, return cleanly to the frontend.
        if let Some(app) = &self.playing
            && (app.is_quit() || app.stopped_reason().is_some())
        {
            let stopped = app.stopped_reason().map(str::to_owned);
            self.playing = None;
            self.game_menu_open = false;
            self.game_inputs = [Input::default(); PLAYERS];
            match stopped {
                Some(why) => self.view.ended(Ended::Failed(why)),
                None => self.view.ended(Ended::Quit),
            }
        }
        Ok(false)
    }

    fn action_reply(
        &mut self,
        before: &UiSnapshot,
        dir_button: Option<Button>,
        launched: bool,
        include_grid: Option<(usize, usize)>,
    ) -> Value {
        let after = self.capture_snapshot();
        let focus_delta = FocusDelta::compute(before, &after, dir_button);
        let mut out = json!({
            "mode": self.mode_str(),
            "flow": if self.last_flow == Flow::Leave { "leave" } else { "stay" },
            "screen_stack": after.state.screen_stack,
            "screen_changed": before.state.screen_stack != after.state.screen_stack,
            "toast": after.state.toast,
            "typing": after.state.typing,
            "osk_open": after.state.osk_open,
            "capturing_input": after.state.capturing_input,
            "game_launched": launched,
            "game": self.game_status_json(),
            "window_command": self.last_window_cmd.map(window_cmd_str),
            "focus_delta": focus_delta.to_json(),
            "lints_count": after.lints.len(),
            "lints": after.lints.iter().map(crate::ui_inspect::UiLint::to_json).collect::<Vec<_>>(),
        });
        if let Some((cols, rows)) = include_grid {
            out["ascii_grid"] = Value::String(after.render_ascii(cols, rows));
        }
        out
    }

    fn apply_viewport(&mut self, size: (u32, u32), display: DisplayMetrics) {
        self.size = (size.0.max(64), size.1.max(64));
        self.display = display;
        self.touch.set_scale(display.scale);
        self.view.display_metrics(display);
        if let Some(menu) = self.view.game_menu() {
            menu.display_metrics(display);
        }
    }

    fn cmd_resize(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let (size, display) = if let Some(preset) = req.get("preset").and_then(Value::as_str) {
            PRESETS
                .iter()
                .find(|(n, _, _)| *n == preset)
                .map(|(_, s, d)| (*s, *d))
                .ok_or_else(|| ("bad_preset", format!("unknown preset '{preset}'")))?
        } else {
            let w =
                req.get("width").and_then(Value::as_u64).unwrap_or(u64::from(self.size.0)) as u32;
            let h =
                req.get("height").and_then(Value::as_u64).unwrap_or(u64::from(self.size.1)) as u32;
            let scale =
                req.get("scale").and_then(Value::as_f64).map_or(self.display.scale, |v| v as f32);
            let touch = req.get("touch").and_then(Value::as_bool).unwrap_or(self.display.touch);
            let dark_mode =
                req.get("dark_mode").and_then(Value::as_bool).or(self.display.dark_mode);
            let insets = req
                .get("insets")
                .and_then(Value::as_array)
                .filter(|a| a.len() == 4)
                .map(|a| {
                    [
                        a[0].as_f64().unwrap_or(0.0) as f32,
                        a[1].as_f64().unwrap_or(0.0) as f32,
                        a[2].as_f64().unwrap_or(0.0) as f32,
                        a[3].as_f64().unwrap_or(0.0) as f32,
                    ]
                })
                .unwrap_or(self.display.insets);
            ((w, h), DisplayMetrics { scale, insets, touch, dark_mode })
        };
        self.apply_viewport(size, display);
        if let Some(locale_val) = req.get("locale") {
            self.view.set_locale_hint(locale_val.as_str());
        }
        let grid = parse_grid_arg(req.get("grid"), false);
        let snap = self.capture_snapshot();
        Ok(self.decorate_snapshot(&snap, grid, false))
    }

    fn cmd_pad_press(
        &mut self,
        req: &Value,
        repeats: usize,
    ) -> Result<Value, (&'static str, String)> {
        let name = req
            .get("button")
            .and_then(Value::as_str)
            .ok_or(("bad_request", "missing string field 'button'".into()))?;
        let grid = parse_grid_arg(req.get("grid"), false);
        let before = self.capture_snapshot();

        // Guide button toggles in-game menu when playing.
        if name.eq_ignore_ascii_case("guide") || name.eq_ignore_ascii_case("home") {
            if self.playing.is_some() {
                if self.game_menu_open {
                    let _ = self.cmd_close_game_menu()?;
                } else {
                    let _ = self.cmd_open_game_menu()?;
                }
                return Ok(self.action_reply(&before, None, false, grid));
            }
            return Ok(self.action_reply(&before, None, false, grid));
        }

        let button = parse_button(name)
            .ok_or_else(|| ("bad_button", format!("unknown pad button '{name}'")))?;

        if let Some(app) = &mut self.playing {
            if !self.game_menu_open {
                return Err((
                    "in_game",
                    "game is running; use 'game_input' + 'step_frames', or 'pad_press' with 'guide' / 'open_game_menu' to open the pause menu".into(),
                ));
            }
            if let Some(menu) = self.view.game_menu() {
                menu.input_source(InputSource::Gamepad);
                for _ in 0..repeats {
                    let flow = if menu.capturing_input() {
                        menu.captured_pad(&name.to_ascii_lowercase(), app)
                    } else if menu.lock_gamepad_nav() {
                        MenuFlow::Stay
                    } else {
                        menu.press(button, app)
                    };
                    if flow == MenuFlow::Resume {
                        self.game_menu_open = false;
                        app.close_host_menu();
                        break;
                    }
                }
            }
        } else {
            self.view.input_source(InputSource::Gamepad);
            for _ in 0..repeats {
                self.last_flow = if self.view.capturing_input() {
                    self.view.captured_pad(&name.to_ascii_lowercase())
                } else if self.view.lock_gamepad_nav() {
                    Flow::Stay
                } else {
                    self.view.press(button)
                };
            }
        }

        let launched = self.post_action_sync()?;
        let dir = is_dir_button(button).then_some(button);
        Ok(self.action_reply(&before, dir, launched, grid))
    }

    fn cmd_pad_snapshot(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let arr = req
            .get("pads")
            .and_then(Value::as_array)
            .ok_or(("bad_request", "missing array field 'pads'".into()))?;
        let mut snaps = Vec::with_capacity(arr.len());
        for item in arr {
            let name =
                item.get("name").and_then(Value::as_str).unwrap_or("Virtual Gamepad").to_owned();
            let mut buttons = 0u32;
            if let Some(btns) = item.get("buttons").and_then(Value::as_array) {
                for b in btns.iter().filter_map(Value::as_str) {
                    buttons |= pad_snapshot_bit(b);
                }
            }
            let sticks = parse_f32_array::<4>(item.get("sticks")).unwrap_or([0.0; 4]);
            let triggers = parse_f32_array::<2>(item.get("triggers")).unwrap_or([0.0; 2]);
            snaps.push(PadSnapshot { name, buttons, sticks, triggers });
        }
        let before = self.capture_snapshot();
        if self.playing.is_some() && self.game_menu_open {
            if let Some(menu) = self.view.game_menu() {
                menu.pads(&snaps);
            }
        } else {
            self.view.pads(&snaps);
        }
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, None))
    }

    fn cmd_capture_pad(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let name = req
            .get("name")
            .and_then(Value::as_str)
            .ok_or(("bad_request", "missing string field 'name'".into()))?;
        let before = self.capture_snapshot();
        if let Some(app) = &mut self.playing {
            if self.game_menu_open
                && let Some(menu) = self.view.game_menu()
                && menu.captured_pad(name, app) == MenuFlow::Resume
            {
                self.game_menu_open = false;
                app.close_host_menu();
            }
        } else {
            self.last_flow = self.view.captured_pad(name);
        }
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, None))
    }

    fn cmd_key_press(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let key = req
            .get("key")
            .and_then(Value::as_str)
            .ok_or(("bad_request", "missing string field 'key'".into()))?;
        let grid = parse_grid_arg(req.get("grid"), false);
        let before = self.capture_snapshot();

        // F1 / Escape toggles in-game menu when a game is running.
        if self.playing.is_some()
            && !self.game_menu_open
            && (key.eq_ignore_ascii_case("F1") || key.eq_ignore_ascii_case("Escape"))
        {
            let _ = self.cmd_open_game_menu()?;
            return Ok(self.action_reply(&before, None, false, grid));
        }

        if let Some(app) = &mut self.playing {
            if !self.game_menu_open && app.host_hotkey_named(key) {
                self.sync_bar();
                return Ok(self.action_reply(&before, None, false, grid));
            }
            if !self.game_menu_open {
                return Err((
                    "in_game",
                    "game is running; press F1/Escape or call 'open_game_menu' to open the pause menu".into(),
                ));
            }
            let mut dir = None;
            if let Some(menu) = self.view.game_menu() {
                menu.input_source(InputSource::MouseKeyboard);
                let flow = if menu.capturing_input() {
                    menu.captured_key(key, app)
                } else if key.eq_ignore_ascii_case("F1") {
                    MenuFlow::Resume
                } else if let Some(btn) = map_key_to_button(key, false) {
                    dir = is_dir_button(btn).then_some(btn);
                    menu.press(btn, app)
                } else {
                    MenuFlow::Stay
                };
                if flow == MenuFlow::Resume {
                    self.game_menu_open = false;
                    app.close_host_menu();
                }
            }
            let launched = self.post_action_sync()?;
            return Ok(self.action_reply(&before, dir, launched, grid));
        }

        self.view.input_source(InputSource::MouseKeyboard);
        let mut dir = None;
        if self.view.capturing_input() {
            self.last_flow = self.view.captured_key(key);
        } else if !self.view.typing() && (key.eq_ignore_ascii_case("Ctrl+F") || key == "/") {
            self.last_flow = self.view.find();
        } else if self.view.typing()
            && key.chars().count() == 1
            && !key.chars().next().is_some_and(char::is_control)
        {
            self.last_flow = self.view.text(key);
        } else if let Some(btn) = map_key_to_button(key, self.view.typing()) {
            dir = is_dir_button(btn).then_some(btn);
            self.last_flow = self.view.press(btn);
        } else {
            return Err(("bad_key", format!("unrecognized key '{key}'")));
        }

        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, dir, launched, grid))
    }

    fn cmd_type_text(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let text = req
            .get("text")
            .and_then(Value::as_str)
            .ok_or(("bad_request", "missing string field 'text'".into()))?;
        if self.playing.is_some() {
            return Err(("in_game", "type_text is only available on frontend screens".into()));
        }
        if !self.view.typing() {
            return Err((
                "not_typing",
                "view is not currently in typing mode (open search or focus a text field first)"
                    .into(),
            ));
        }
        let before = self.capture_snapshot();
        self.view.input_source(InputSource::MouseKeyboard);
        self.last_flow = self.view.text(text);
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, None))
    }

    fn cmd_find(&mut self) -> Result<Value, (&'static str, String)> {
        if self.playing.is_some() {
            return Err(("in_game", "find is only available on frontend screens".into()));
        }
        let before = self.capture_snapshot();
        self.view.input_source(InputSource::MouseKeyboard);
        self.last_flow = self.view.find();
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, None))
    }

    fn cmd_capture_key(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let key = req
            .get("key")
            .and_then(Value::as_str)
            .ok_or(("bad_request", "missing string field 'key'".into()))?;
        let before = self.capture_snapshot();
        if let Some(app) = &mut self.playing {
            if self.game_menu_open
                && let Some(menu) = self.view.game_menu()
                && menu.captured_key(key, app) == MenuFlow::Resume
            {
                self.game_menu_open = false;
                app.close_host_menu();
            }
        } else {
            self.last_flow = self.view.captured_key(key);
        }
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, None))
    }

    fn cmd_close(&mut self) -> Result<Value, (&'static str, String)> {
        let before = self.capture_snapshot();
        if self.playing.is_some() {
            if self.game_menu_open {
                let _ = self.cmd_close_game_menu()?;
            }
        } else {
            self.last_flow = self.view.close();
        }
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, None))
    }

    fn dispatch_point(&mut self, at: (f64, f64), how: Point) {
        if let Some(app) = &mut self.playing {
            if self.game_menu_open
                && let Some(menu) = self.view.game_menu()
            {
                menu.input_source(InputSource::MouseKeyboard);
                if menu.point(at, how, app) == MenuFlow::Resume {
                    self.game_menu_open = false;
                    app.close_host_menu();
                }
            }
        } else {
            self.view.input_source(InputSource::MouseKeyboard);
            self.last_flow = self.view.point(at, how);
        }
    }

    fn cmd_point(&mut self, req: &Value, how: Point) -> Result<Value, (&'static str, String)> {
        let x = req
            .get("x")
            .and_then(Value::as_f64)
            .ok_or(("bad_request", "missing number 'x'".into()))?;
        let y = req
            .get("y")
            .and_then(Value::as_f64)
            .ok_or(("bad_request", "missing number 'y'".into()))?;
        let grid = parse_grid_arg(req.get("grid"), false);
        let before = self.capture_snapshot();
        self.dispatch_point((x, y), how);
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, grid))
    }

    fn cmd_point_ref(
        &mut self,
        req: &Value,
        default_how: Point,
    ) -> Result<Value, (&'static str, String)> {
        let id = req
            .get("ref")
            .or_else(|| req.get("id"))
            .and_then(Value::as_str)
            .ok_or(("bad_request", "missing string field 'ref'".into()))?;
        let how = match req.get("how").and_then(Value::as_str) {
            Some("click") => Point::Click,
            Some("double_click") => Point::DoubleClick,
            Some("right_click") => Point::RightClick,
            Some("tap") | Some("touch") => Point::Touch,
            _ => default_how,
        };
        let grid = parse_grid_arg(req.get("grid"), false);
        let before = self.capture_snapshot();
        let el = before
            .find_ref(id)
            .ok_or_else(|| ("not_found", format!("no element matching '{id}'")))?
            .clone();
        let target_rect = if el.visible_rect.area() > 0.0 { el.visible_rect } else { el.rect };
        let (cx, cy) = target_rect.center();
        self.dispatch_point((f64::from(cx), f64::from(cy)), how);
        let launched = self.post_action_sync()?;
        let mut reply = self.action_reply(&before, None, launched, grid);
        reply["target"] = json!({
            "ref": el.id,
            "label": el.meta.label,
            "at": [cx, cy],
            "was_occluded": el.occluded,
            "visible_ratio": el.visible_ratio,
        });
        Ok(reply)
    }

    fn cmd_scroll(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let by = req
            .get("by")
            .and_then(Value::as_f64)
            .ok_or(("bad_request", "missing number 'by'".into()))?;
        let before = self.capture_snapshot();
        if let Some(app) = &mut self.playing {
            if self.game_menu_open
                && let Some(menu) = self.view.game_menu()
                && menu.scroll(by, app) == MenuFlow::Resume
            {
                self.game_menu_open = false;
                app.close_host_menu();
            }
        } else {
            self.last_flow = self.view.scroll(by);
        }
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, None))
    }

    fn cmd_scroll_x(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let by = req
            .get("by")
            .and_then(Value::as_f64)
            .ok_or(("bad_request", "missing number 'by'".into()))?;
        let origin = parse_pair_f64(req.get("origin"))
            .unwrap_or((f64::from(self.size.0) * 0.5, f64::from(self.size.1) * 0.5));
        let before = self.capture_snapshot();
        if let Some(app) = &mut self.playing {
            if self.game_menu_open
                && let Some(menu) = self.view.game_menu()
                && menu.scroll_x(origin, by, app) == MenuFlow::Resume
            {
                self.game_menu_open = false;
                app.close_host_menu();
            }
        } else {
            self.last_flow = self.view.scroll_x(origin, by);
        }
        let launched = self.post_action_sync()?;
        Ok(self.action_reply(&before, None, launched, None))
    }

    fn cmd_drag(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let from = parse_pair_f64(req.get("from"))
            .ok_or(("bad_request", "missing [x,y] 'from'".into()))?;
        let to =
            parse_pair_f64(req.get("to")).ok_or(("bad_request", "missing [x,y] 'to'".into()))?;
        let steps = req.get("steps").and_then(Value::as_u64).unwrap_or(6).clamp(1, 64) as usize;
        let before = self.capture_snapshot();
        let mut captured = false;
        if let Some(app) = &mut self.playing {
            if self.game_menu_open
                && let Some(menu) = self.view.game_menu()
                && menu.drag(DragPhase::Start, from, app)
            {
                captured = true;
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    let pt = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
                    let _ = menu.drag(DragPhase::Move, pt, app);
                }
                let _ = menu.drag(DragPhase::End, to, app);
            }
        } else if self.view.drag(DragPhase::Start, from) {
            captured = true;
            for i in 1..=steps {
                let t = i as f64 / steps as f64;
                let pt = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
                let _ = self.view.drag(DragPhase::Move, pt);
            }
            let _ = self.view.drag(DragPhase::End, to);
        }
        let launched = self.post_action_sync()?;
        let mut reply = self.action_reply(&before, None, launched, None);
        reply["drag_captured"] = Value::Bool(captured);
        Ok(reply)
    }

    fn cmd_swipe(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let from = parse_pair_f64(req.get("from"))
            .ok_or(("bad_request", "missing [x,y] 'from'".into()))?;
        let to =
            parse_pair_f64(req.get("to")).ok_or(("bad_request", "missing [x,y] 'to'".into()))?;
        let steps = req.get("steps").and_then(Value::as_u64).unwrap_or(8).clamp(2, 64) as usize;
        let before = self.capture_snapshot();

        self.touch.set_scale(self.display.scale);
        self.touch.down(from);
        let mut axis_locked = "none";
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let pt = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
            match self.touch.moved(pt) {
                Touched::Scroll(by) => {
                    axis_locked = "vertical";
                    if let Some(app) = &mut self.playing {
                        if self.game_menu_open
                            && let Some(menu) = self.view.game_menu()
                        {
                            let _ = menu.scroll(by, app);
                        }
                    } else {
                        self.last_flow = self.view.scroll(by);
                    }
                }
                Touched::ScrollX(origin, by) => {
                    axis_locked = "horizontal";
                    if let Some(app) = &mut self.playing {
                        if self.game_menu_open
                            && let Some(menu) = self.view.game_menu()
                        {
                            let _ = menu.scroll_x(origin, by, app);
                        }
                    } else {
                        self.last_flow = self.view.scroll_x(origin, by);
                    }
                }
                Touched::Nothing | Touched::ScrollEnd | Touched::Tap(_) => {}
            }
        }
        match self.touch.up(to) {
            Touched::ScrollEnd => {
                if self.playing.is_some() && self.game_menu_open {
                    if let Some(menu) = self.view.game_menu() {
                        menu.scroll_end();
                    }
                } else {
                    self.view.scroll_end();
                }
            }
            Touched::Tap(pt) => {
                axis_locked = "tap";
                self.dispatch_point(pt, Point::Touch);
            }
            _ => {}
        }

        let launched = self.post_action_sync()?;
        let mut reply = self.action_reply(&before, None, launched, None);
        reply["swipe_gesture"] = Value::String(axis_locked.into());
        Ok(reply)
    }

    fn cmd_tick(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let steps = req.get("steps").and_then(Value::as_u64).unwrap_or(1).clamp(1, 100);
        for _ in 0..steps {
            if self.playing.is_some() && self.game_menu_open {
                if let Some(menu) = self.view.game_menu() {
                    let _ = menu.tick();
                }
            } else {
                self.last_flow = self.view.woken();
            }
        }
        let launched = self.post_action_sync()?;
        let snap = self.capture_snapshot();
        Ok(json!({
            "mode": self.mode_str(),
            "game_launched": launched,
            "changed": self.playing.is_none() && self.view.changed(),
            "idle": self.playing.is_none() && !self.view.changed() && self.view.next().is_none(),
            "lints_count": snap.lints.len(),
        }))
    }

    fn cmd_settle(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let max_steps = req.get("max_steps").and_then(Value::as_u64).unwrap_or(30).clamp(1, 200);
        let mut ran = 0u64;
        for _ in 0..max_steps {
            let _ = self.capture_snapshot();
            if self.playing.is_some() && self.game_menu_open {
                let (Some(app), Some(menu)) = (&mut self.playing, self.view.game_menu()) else {
                    break;
                };
                if menu.turn(app) == MenuFlow::Resume {
                    let _ = self.cmd_close_game_menu()?;
                    break;
                }
                if !menu.tick() && menu.next().is_none() {
                    break;
                }
            } else {
                if !self.view.changed() && self.view.next().is_none() {
                    break;
                }
                self.last_flow = self.view.woken();
            }
            ran += 1;
        }
        let settled = if self.playing.is_some() && self.game_menu_open {
            self.view.game_menu().is_none_or(|m| m.next().is_none())
        } else {
            !self.view.changed() && self.view.next().is_none()
        };
        Ok(json!({
            "steps": ran,
            "settled": settled,
            "mode": self.mode_str(),
        }))
    }

    fn cmd_game_input(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let Some(app) = &self.playing else {
            return Err(("no_game", "no game is currently running".into()));
        };
        let port = req.get("port").and_then(Value::as_u64).unwrap_or(0) as usize;
        if port >= PLAYERS {
            return Err(("bad_port", format!("port must be 0..{PLAYERS}")));
        }
        let mut input = Input::default();
        if let Some(btns) = req.get("buttons").and_then(Value::as_array) {
            let names = app.session.emulator.buttons;
            for b in btns.iter().filter_map(Value::as_str) {
                if let Some(idx) = names
                    .iter()
                    .position(|n| n.name.eq_ignore_ascii_case(b) || n.pad.eq_ignore_ascii_case(b))
                {
                    input.buttons |= 1u32 << idx;
                }
            }
        }
        if let Some(bits) = req.get("buttons_mask").and_then(Value::as_u64) {
            input.buttons |= bits as u32;
        }
        if let Some(axes) = req.get("axes").and_then(Value::as_array) {
            for (slot, val) in input.axes.iter_mut().zip(axes.iter()) {
                if let Some(v) = val.as_i64() {
                    *slot = v.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
                }
            }
        }
        self.game_inputs[port] = input;
        Ok(json!({
            "port": port,
            "buttons_mask": input.buttons,
            "axes": input.axes,
        }))
    }

    fn cmd_step_frames(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let frames = req.get("frames").and_then(Value::as_u64).unwrap_or(1).clamp(1, 600);
        let Some(app) = &mut self.playing else {
            return Err(("no_game", "no game is currently running".into()));
        };
        let mut ran = 0u64;
        for _ in 0..frames {
            match app.step_headless(self.game_inputs) {
                Ok(true) => ran += 1,
                Ok(false) => break,
                Err(why) => return Err(("game_stopped", why)),
            }
        }
        self.sync_bar();
        let _ = self.post_action_sync()?;
        Ok(json!({
            "stepped": ran,
            "mode": self.mode_str(),
            "game": self.game_status_json(),
        }))
    }

    /// The view's bar over the game, as a running game's host has it: the hotkeys and presses
    /// that are its, and a leave from it.
    fn sync_bar(&mut self) {
        let Some(app) = &mut self.playing else { return };
        let hotkeys = app.take_host_hotkeys();
        let _ = app.take_host_presses();
        let Some(bar) = self.view.game_bar() else { return };
        for action in hotkeys {
            bar.hotkey(action);
        }
        if !bar.shows() {
            return;
        }
        if bar.changed() {
            // Drawn as the window would draw it, so that its places are where they are shown.
            let (w, h) = self.size;
            let mut scratch = vec![0u8; w as usize * h as usize * 4];
            bar.draw(&mut scratch, (w, h));
        }
        if bar.leaves() {
            crate::control::Control::quit(app);
        }
        app.set_host_bar_open(bar.is_open());
    }

    /// The bar: whether it shows and is open, and its places.
    fn bar_json(&mut self) -> Value {
        self.sync_bar();
        let Some(bar) = self.view.game_bar() else { return json!({ "shows": false }) };
        json!({
            "shows": bar.shows(),
            "open": bar.is_open(),
            "typing": bar.typing(),
            "stream": bar.stream().map(|s| json!({
                "came": s.came, "pictures": s.pictures, "decoder": s.decoder, "decode_ms": s.decode_ms,
            })),
            "hits": bar.targets().into_iter().map(|(r, name)| json!({ "name": name, "rect": r })).collect::<Vec<_>>(),
        })
    }

    fn cmd_open_game_menu(&mut self) -> Result<Value, (&'static str, String)> {
        let Some(app) = &mut self.playing else {
            return Err(("no_game", "no game is currently running".into()));
        };
        if !self.game_menu_open {
            if !app.host_menu_open() {
                app.toggle_menu();
            }
            if let Some(menu) = self.view.game_menu() {
                menu.display_metrics(self.display);
                menu.open(app);
            }
            self.game_menu_open = true;
        }
        let snap = self.capture_snapshot();
        Ok(self.decorate_snapshot(&snap, Some((80, 28)), false))
    }

    fn cmd_close_game_menu(&mut self) -> Result<Value, (&'static str, String)> {
        let Some(app) = &mut self.playing else {
            return Err(("no_game", "no game is currently running".into()));
        };
        if self.game_menu_open {
            self.game_menu_open = false;
            app.close_host_menu();
        }
        let _ = self.post_action_sync()?;
        Ok(json!({
            "mode": self.mode_str(),
            "game": self.game_status_json(),
        }))
    }

    fn cmd_audit_nav(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let snap = self.capture_snapshot();
        let controls: Vec<_> = snap.elements.iter().filter(|e| e.meta.role.is_control()).collect();
        let visible_controls: Vec<_> =
            controls.iter().copied().filter(|e| e.visible_ratio >= 0.5 && !e.occluded).collect();
        let pad_reachable = visible_controls.iter().filter(|e| e.meta.pad_focusable).count();
        let mouse_only: Vec<Value> = visible_controls
            .iter()
            .filter(|e| !e.meta.pad_focusable)
            .map(|e| json!({ "id": e.id, "role": e.meta.role.as_str(), "label": e.meta.label, "rect": e.rect.to_json() }))
            .collect();

        let probe_dirs = req.get("probe_directions").and_then(Value::as_bool).unwrap_or(false);
        let mut directional = serde_json::Map::new();
        for (label, btn, opp) in [
            ("up", Button::Up, Button::Down),
            ("down", Button::Down, Button::Up),
            ("left", Button::Left, Button::Right),
            ("right", Button::Right, Button::Left),
        ] {
            if probe_dirs {
                let before = self.capture_snapshot();
                if let Some(app) = &mut self.playing {
                    if self.game_menu_open
                        && let Some(menu) = self.view.game_menu()
                    {
                        let _ = menu.press(btn, app);
                    }
                } else {
                    let _ = self.view.press(btn);
                }
                let after = self.capture_snapshot();
                let delta = FocusDelta::compute(&before, &after, Some(btn));
                // Best-effort step back so probe stays near starting focus.
                if delta.direction_match == "aligned"
                    && before.state.screen_stack == after.state.screen_stack
                {
                    if let Some(app) = &mut self.playing {
                        if self.game_menu_open
                            && let Some(menu) = self.view.game_menu()
                        {
                            let _ = menu.press(opp, app);
                        }
                    } else {
                        let _ = self.view.press(opp);
                    }
                }
                directional.insert(label.into(), delta.to_json());
            } else {
                let delta = FocusDelta::compute(&snap, &snap, Some(btn));
                directional.insert(
                    label.into(),
                    json!({
                        "nearest_geometric": delta.nearby_candidate.map(|(id, lbl, dist)| json!({
                            "id": id,
                            "label": lbl,
                            "distance_px": (f64::from(dist) * 10.0).round() / 10.0,
                        })),
                    }),
                );
            }
        }

        Ok(json!({
            "mode": self.mode_str(),
            "screen_stack": snap.state.screen_stack,
            "focus": snap.focused().map(|f| json!({
                "id": f.id,
                "role": f.meta.role.as_str(),
                "label": f.meta.label,
                "rect": f.rect.to_json(),
                "visible_ratio": f.visible_ratio,
                "occluded": f.occluded,
            })),
            "counts": {
                "controls": controls.len(),
                "visible_controls": visible_controls.len(),
                "pad_focusable": pad_reachable,
                "mouse_only": mouse_only.len(),
            },
            "mouse_only_controls": mouse_only,
            "directions": directional,
            "lints": snap.lints.iter().map(crate::ui_inspect::UiLint::to_json).collect::<Vec<_>>(),
        }))
    }

    fn cmd_audit_matrix(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let wanted: Vec<String> = req
            .get("presets")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| PRESETS.iter().map(|(n, _, _)| (*n).to_owned()).collect());
        let include_grids = req.get("include_grids").and_then(Value::as_bool).unwrap_or(false);

        let orig_size = self.size;
        let orig_display = self.display;
        let mut rows = Vec::with_capacity(wanted.len());
        for name in wanted {
            let Some((_, size, display)) = PRESETS.iter().find(|(n, _, _)| *n == name) else {
                self.apply_viewport(orig_size, orig_display);
                return Err(("bad_preset", format!("unknown preset '{name}'")));
            };
            self.apply_viewport(*size, *display);
            let snap = self.capture_snapshot();
            let mut row = json!({
                "preset": name,
                "size": [size.0, size.1],
                "touch": display.touch,
                "insets": display.insets,
                "focus": snap.focused().map(|f| json!({
                    "id": f.id,
                    "label": f.meta.label,
                    "visible_ratio": f.visible_ratio,
                    "occluded": f.occluded,
                })),
                "real_estate": snap.real_estate.to_json(),
                "lint_count": snap.lints.len(),
                "lints": snap.lints.iter().map(crate::ui_inspect::UiLint::to_json).collect::<Vec<_>>(),
            });
            if include_grids {
                row["ascii_grid"] = Value::String(snap.render_ascii(76, 22));
            }
            rows.push(row);
        }
        self.apply_viewport(orig_size, orig_display);
        Ok(json!({ "matrix": rows }))
    }

    fn cmd_render_png(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let path_str = req
            .get("path")
            .and_then(Value::as_str)
            .ok_or(("bad_request", "missing string field 'path'".into()))?;
        let annotate = req.get("annotate").and_then(Value::as_bool).unwrap_or(false);

        let snap = self.capture_snapshot();
        let (w, h) = self.size;
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];

        if let Some(app) = &self.playing {
            let ((gw, gh), game_px) = app.picture();
            let bar = self.view.game_bar().filter(|bar| !self.game_menu_open && bar.shows());
            let bar = bar.map(|bar| {
                let mut overlay = vec![0u8; rgba.len()];
                bar.draw(&mut overlay, (w, h));
                (overlay, bar.inset())
            });
            // As in the app's window, the game is fitted above the bar.
            let above = h.saturating_sub(bar.as_ref().map_or(0, |(_, inset)| *inset)).max(1);
            let rows = (w as usize) * (above as usize) * 4;
            let integer = app.session().settings.is_on(crate::standalone::settings::INTEGER);
            let place =
                crate::picture::place_of((w, above), (gw, gh), app.current_shape(), integer);
            blit(&mut rgba[..rows], (w, above), &game_px, (gw, gh), place);
            if self.game_menu_open
                && let Some(menu) = self.view.game_menu()
            {
                let mut overlay = vec![0u8; (w as usize) * (h as usize) * 4];
                menu.draw(&mut overlay, (w, h), app);
                alpha_composite(&mut rgba, &overlay);
            } else if let Some((overlay, _)) = bar {
                alpha_composite(&mut rgba, &overlay);
            }
        } else {
            self.view.draw(&mut rgba, (w, h));
        }

        if annotate {
            snap.overlay_debug_rgba(&mut rgba, (w, h));
        }

        let hash = fnv1a_64(&rgba);
        write_png(Path::new(path_str), (w, h), &rgba)
            .map_err(|e| ("io_error", format!("failed to write PNG '{path_str}': {e}")))?;

        Ok(json!({
            "path": path_str,
            "width": w,
            "height": h,
            "mode": self.mode_str(),
            "annotated": annotate,
            "frame_hash": format!("{hash:016x}"),
            "lints_count": snap.lints.len(),
        }))
    }

    fn cmd_batch(&mut self, req: &Value) -> Result<Value, (&'static str, String)> {
        let cmds = req
            .get("commands")
            .and_then(Value::as_array)
            .ok_or(("bad_request", "missing array field 'commands'".into()))?;
        let stop_on_error = req.get("stop_on_error").and_then(Value::as_bool).unwrap_or(true);
        let mut results = Vec::with_capacity(cmds.len());
        for c in cmds {
            let r = self.handle(c);
            let failed = r.get("error").is_some();
            results.push(r);
            if failed && stop_on_error {
                break;
            }
        }
        Ok(json!({ "results": results }))
    }
}

fn wrap_reply(id: Option<Value>, res: Result<Value, (&'static str, String)>) -> Value {
    let mut obj = serde_json::Map::new();
    if let Some(id) = id {
        obj.insert("id".into(), id);
    }
    match res {
        Ok(ok) => {
            obj.insert("ok".into(), ok);
        }
        Err((code, message)) => {
            obj.insert("error".into(), json!({ "code": code, "message": message }));
        }
    }
    Value::Object(obj)
}

fn parse_grid_arg(val: Option<&Value>, default_on: bool) -> Option<(usize, usize)> {
    match val {
        Some(Value::Bool(true)) => Some((80, 28)),
        Some(Value::Bool(false)) => None,
        Some(Value::Array(arr)) if arr.len() == 2 => {
            let c = arr[0].as_u64().unwrap_or(80) as usize;
            let r = arr[1].as_u64().unwrap_or(28) as usize;
            Some((c, r))
        }
        _ => default_on.then_some((80, 28)),
    }
}

fn parse_pair_f64(val: Option<&Value>) -> Option<(f64, f64)> {
    let arr = val?.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    Some((arr[0].as_f64()?, arr[1].as_f64()?))
}

fn parse_f32_array<const N: usize>(val: Option<&Value>) -> Option<[f32; N]> {
    let arr = val?.as_array()?;
    if arr.len() != N {
        return None;
    }
    let mut out = [0.0f32; N];
    for (slot, v) in out.iter_mut().zip(arr.iter()) {
        *slot = v.as_f64()? as f32;
    }
    Some(out)
}

fn parse_button(name: &str) -> Option<Button> {
    match name.trim().to_ascii_lowercase().as_str() {
        "up" => Some(Button::Up),
        "down" => Some(Button::Down),
        "left" => Some(Button::Left),
        "right" => Some(Button::Right),
        "south" | "a" | "cross" => Some(Button::South),
        "east" | "b" | "circle" => Some(Button::East),
        "west" | "x" | "square" => Some(Button::West),
        "north" | "y" | "triangle" => Some(Button::North),
        "l1" | "lb" => Some(Button::L1),
        "r1" | "rb" => Some(Button::R1),
        "l2" | "lt" => Some(Button::L2),
        "r2" | "rt" => Some(Button::R2),
        "start" | "plus" => Some(Button::Start),
        "select" | "back" | "minus" => Some(Button::Select),
        _ => None,
    }
}

fn pad_snapshot_bit(name: &str) -> u32 {
    match name.trim().to_ascii_lowercase().as_str() {
        "up" => 1 << 0,
        "down" => 1 << 1,
        "left" => 1 << 2,
        "right" => 1 << 3,
        "south" | "a" => 1 << 4,
        "east" | "b" => 1 << 5,
        "west" | "x" => 1 << 6,
        "north" | "y" => 1 << 7,
        "l1" | "lb" => 1 << 8,
        "r1" | "rb" => 1 << 9,
        "l2" | "lt" => 1 << 10,
        "r2" | "rt" => 1 << 11,
        "start" => 1 << 12,
        "select" => 1 << 13,
        "l3" => PAD_L3,
        "r3" => PAD_R3,
        "guide" | "home" => PAD_GUIDE,
        _ => 0,
    }
}

fn map_key_to_button(key: &str, typing: bool) -> Option<Button> {
    match key.trim().to_ascii_lowercase().as_str() {
        "up" | "arrowup" => Some(Button::Up),
        "down" | "arrowdown" => Some(Button::Down),
        "left" | "arrowleft" => Some(Button::Left),
        "right" | "arrowright" => Some(Button::Right),
        "enter" | "return" => Some(Button::South),
        "backspace" | "escape" | "esc" => Some(Button::East),
        "tab" => Some(Button::Select),
        "pageup" => Some(Button::L2),
        "pagedown" => Some(Button::R2),
        "w" if !typing => Some(Button::Up),
        "s" if !typing => Some(Button::Down),
        "a" if !typing => Some(Button::Left),
        "d" if !typing => Some(Button::Right),
        "z" if !typing => Some(Button::South),
        "x" if !typing => Some(Button::East),
        "c" if !typing => Some(Button::West),
        "v" if !typing => Some(Button::North),
        "1" if !typing => Some(Button::L1),
        "2" if !typing => Some(Button::R1),
        "q" if !typing => Some(Button::L2),
        "e" if !typing => Some(Button::R2),
        "space" | " " if !typing => Some(Button::Start),
        _ => None,
    }
}

fn is_dir_button(btn: Button) -> bool {
    matches!(btn, Button::Up | Button::Down | Button::Left | Button::Right)
}

fn window_cmd_str(cmd: WindowCommand) -> &'static str {
    match cmd {
        WindowCommand::Minimize => "minimize",
        WindowCommand::ToggleMaximize => "toggle_maximize",
        WindowCommand::DragMove => "drag_move",
        WindowCommand::Close => "close",
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn blit(
    dst: &mut [u8],
    dst_size: (u32, u32),
    src: &[u8],
    src_size: (u32, u32),
    [left, bottom, rw, rh]: [i32; 4],
) {
    let (dw, dh) = (dst_size.0 as i32, dst_size.1 as i32);
    let (sw, sh) = (src_size.0 as usize, src_size.1 as usize);
    for px in dst.as_chunks_mut::<4>().0 {
        *px = [0, 0, 0, 255];
    }
    if sw == 0 || sh == 0 || src.len() < sw * sh * 4 || rw <= 0 || rh <= 0 {
        return;
    }
    let top = dh - bottom - rh;
    for y in top.max(0)..(top + rh).min(dh) {
        let sy = (y - top) as usize * sh / rh as usize;
        for x in left.max(0)..(left + rw).min(dw) {
            let sx = (x - left) as usize * sw / rw as usize;
            let from = (sy * sw + sx) * 4;
            let to = (y * dw + x) as usize * 4;
            dst[to..to + 3].copy_from_slice(&src[from..from + 3]);
        }
    }
}

fn alpha_composite(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
        let a = u32::from(s[3]);
        if a == 0 {
            continue;
        }
        let inv = 255 - a;
        d[0] = ((u32::from(s[0]) * a + u32::from(d[0]) * inv) / 255) as u8;
        d[1] = ((u32::from(s[1]) * a + u32::from(d[1]) * inv) / 255) as u8;
        d[2] = ((u32::from(s[2]) * a + u32::from(d[2]) * inv) / 255) as u8;
        d[3] = 255;
    }
}

fn write_png(path: &Path, size: (u32, u32), rgba: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), size.0, size.1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{Game, GameMenu};
    use crate::standalone::{Button as CoreButton, Console, Core, Emulator, Opens, Start};
    use crate::ui_inspect::{UiElementMeta, UiRole};

    struct DummyConsole {
        frame: u32,
        last_buttons: u32,
        px: Vec<u8>,
    }

    impl DummyConsole {
        fn new() -> Self {
            Self { frame: 0, last_buttons: 0, px: vec![0; 64 * 64 * 4] }
        }
    }

    impl Console for DummyConsole {
        fn data(&self) -> Vec<u8> {
            vec![0; 16]
        }

        fn about(&self) -> (&'static str, String) {
            ("Test", "Dummy".into())
        }

        fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
            self.frame += 1;
            self.last_buttons = input[0].buttons;
            let r = (self.frame * 17) as u8;
            let g = (self.last_buttons & 0xff) as u8;
            for p in self.px.as_chunks_mut::<4>().0 {
                *p = [r, g, 90, 255];
            }
            Ok(())
        }

        fn present(&mut self, screen: &mut crate::screen::Screen<'_>) -> Result<(), String> {
            let dst = screen.pixels(64, 64);
            dst.copy_from_slice(&self.px);
            Ok(())
        }

        fn square(&self) -> f64 {
            1.0
        }

        fn sound(&self) -> &[i16] {
            &[]
        }

        fn sound_rate(&self) -> f64 {
            48_000.0
        }

        fn frame_rate(&self) -> f64 {
            60.0
        }

        fn set(&mut self, _setting: usize, _value: i32) {}

        fn save_state(&mut self) -> Vec<u8> {
            vec![self.frame as u8]
        }

        fn load_state(&mut self, _state: &[u8]) -> Result<(), String> {
            Ok(())
        }

        fn battery(&self) -> Option<&[u8]> {
            None
        }
    }

    fn load_dummy(_game: &[u8], _start: &Start) -> Result<Box<dyn Console>, String> {
        Ok(Box::new(DummyConsole::new()))
    }

    static DUMMY_BUTTONS: [CoreButton; 3] = [
        CoreButton { name: "a", pad: "east" },
        CoreButton { name: "b", pad: "south" },
        CoreButton { name: "right", pad: "right" },
    ];

    static DUMMY_EMU: Emulator = Emulator {
        name: "dummy",
        help: "Dummy Console",
        version: "0.1",
        commit: Some("test"),
        files: &["bin"],
        buttons: &DUMMY_BUTTONS,
        settings: &[],
        load: load_dummy,
        own_screen: false,
    };

    struct DummyMenu {
        row: usize,
    }

    impl GameMenu for DummyMenu {
        fn open(&mut self, _game: &mut dyn Control) {
            self.row = 0;
        }
        fn changed(&self) -> bool {
            false
        }
        fn draw(&mut self, rgba: &mut [u8], _size: (u32, u32), _game: &dyn Control) {
            for p in rgba.as_chunks_mut::<4>().0 {
                *p = [20, 25, 40, 200];
            }
        }
        fn press(&mut self, button: Button, game: &mut dyn Control) -> MenuFlow {
            match button {
                Button::Down => self.row = (self.row + 1).min(1),
                Button::Up => self.row = self.row.saturating_sub(1),
                Button::South if self.row == 0 => return MenuFlow::Resume,
                Button::South => {
                    game.quit();
                    return MenuFlow::Resume;
                }
                Button::East => return MenuFlow::Resume,
                _ => {}
            }
            MenuFlow::Stay
        }
        fn inspect(&mut self, size: (u32, u32), _game: &dyn Control, out: &mut UiRecorder) {
            let vp = InspectRect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
            out.push_region(
                UiRegionKind::GameMenu,
                "pause_menu",
                "Paused",
                InspectRect::new(200.0, 120.0, 400.0, 240.0),
            );
            for (i, label) in ["Resume", "Quit"].iter().enumerate() {
                out.push_element(
                    InspectRect::new(220.0, 150.0 + i as f32 * 60.0, 360.0, 48.0),
                    vp,
                    UiElementMeta {
                        role: UiRole::MenuItem,
                        label: (*label).into(),
                        focused: self.row == i,
                        pad_focusable: true,
                        ..UiElementMeta::default()
                    },
                );
            }
        }
    }

    struct DummyView {
        selected: usize,
        pending_game: Option<Game>,
        rom_path: std::path::PathBuf,
        data_dir: std::path::PathBuf,
        menu: DummyMenu,
        ended_count: usize,
    }

    impl View for DummyView {
        fn changed(&self) -> bool {
            false
        }
        fn draw(&mut self, rgba: &mut [u8], _size: (u32, u32)) {
            for p in rgba.as_chunks_mut::<4>().0 {
                *p = [14, 18, 28, 255];
            }
        }
        fn press(&mut self, button: Button) -> Flow {
            match button {
                Button::Right => self.selected = (self.selected + 1).min(1),
                Button::Left => self.selected = self.selected.saturating_sub(1),
                Button::South => {
                    let core = Core { emulator: &DUMMY_EMU, opens: Opens::Files };
                    self.pending_game = Some(Game::new(
                        core,
                        vec![
                            self.rom_path.clone().into_os_string(),
                            "--data-dir".into(),
                            self.data_dir.clone().into_os_string(),
                        ],
                    ));
                }
                _ => {}
            }
            Flow::Stay
        }
        fn point(&mut self, at: (f64, f64), _how: Point) -> Flow {
            if at.0 > 300.0 {
                self.selected = 1;
            } else {
                self.selected = 0;
            }
            Flow::Stay
        }
        fn game(&mut self) -> Option<Game> {
            self.pending_game.take()
        }
        fn ended(&mut self, _ended: Ended) {
            self.ended_count += 1;
        }
        fn game_menu(&mut self) -> Option<&mut dyn GameMenu> {
            Some(&mut self.menu)
        }
        fn inspect(&mut self, size: (u32, u32), out: &mut UiRecorder) {
            let vp = InspectRect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
            out.state_mut().shell = Some("deck".into());
            out.state_mut().screen_stack = vec!["home".into()];
            out.push_region(
                UiRegionKind::Library,
                "library",
                "Games",
                InspectRect::new(40.0, 80.0, 560.0, 260.0),
            );
            for (i, label) in ["Game One", "Game Two"].iter().enumerate() {
                out.push_element(
                    InspectRect::new(60.0 + i as f32 * 260.0, 100.0, 220.0, 200.0),
                    vp,
                    UiElementMeta {
                        role: UiRole::Card,
                        label: (*label).into(),
                        focused: self.selected == i,
                        pad_focusable: true,
                        ..UiElementMeta::default()
                    },
                );
            }
        }
    }

    #[test]
    fn full_frontend_game_menu_and_png_roundtrip() {
        let dir = std::env::temp_dir().join(format!("forge-agent-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let rom = dir.join("test.bin");
        std::fs::write(&rom, b"hello").unwrap();
        let png_path = dir.join("annotated.png");
        let menu_png = dir.join("ingame_menu.png");

        let mut view = DummyView {
            selected: 0,
            pending_game: None,
            rom_path: rom,
            data_dir: dir.join("data"),
            menu: DummyMenu { row: 0 },
            ended_count: 0,
        };

        {
            let mut host = AgentHost::new(&mut view);
            // 1. Pad Right moves focus cleanly right.
            let r = host.handle(&json!({ "cmd": "pad_press", "button": "right" }));
            assert_eq!(r["ok"]["focus_delta"]["direction_match"], "aligned");
            assert_eq!(r["ok"]["focus_delta"]["after_label"], "Game Two");

            // 2. Click ref @e1 moves focus back to Game One via real coordinates.
            let r = host.handle(&json!({ "cmd": "click_ref", "ref": "@e1" }));
            assert_eq!(r["ok"]["focus_delta"]["after_label"], "Game One");

            // 3. Annotated PNG export works on frontend.
            let r = host.handle(&json!({ "cmd": "render_png", "path": png_path.to_str().unwrap(), "annotate": true }));
            assert_eq!(r["ok"]["annotated"], true);
            assert!(png_path.exists());

            // 4. Audit matrix runs across presets and restores viewport.
            let r = host.handle(
                &json!({ "cmd": "audit_matrix", "presets": ["desktop-720p", "mobile-portrait"] }),
            );
            assert_eq!(r["ok"]["matrix"].as_array().unwrap().len(), 2);

            // 5. Press South launches the real core headlessly.
            let r = host.handle(&json!({ "cmd": "pad_press", "button": "south" }));
            assert_eq!(r["ok"]["game_launched"], true);
            assert_eq!(r["ok"]["mode"], "in_game");

            // 6. Send gameplay input + step frames, confirm frame hash changes.
            let h1 = r["ok"]["game"]["frame_hash"].as_str().unwrap().to_owned();
            let _ =
                host.handle(&json!({ "cmd": "game_input", "port": 0, "buttons": ["A", "Right"] }));
            let r = host.handle(&json!({ "cmd": "step_frames", "frames": 5 }));
            assert_eq!(r["ok"]["stepped"], 5);
            assert_ne!(r["ok"]["game"]["frame_hash"].as_str().unwrap(), h1);

            // 7. Press Guide opens in-game GameMenu, dump composited PNG, press Down -> South to Quit back to frontend.
            let r = host.handle(&json!({ "cmd": "pad_press", "button": "guide" }));
            assert_eq!(r["ok"]["mode"], "in_game_menu");
            let r = host.handle(&json!({ "cmd": "render_png", "path": menu_png.to_str().unwrap(), "annotate": true }));
            assert_eq!(r["ok"]["mode"], "in_game_menu");
            assert!(menu_png.exists());
            let r = host.handle(&json!({ "cmd": "pad_press", "button": "down" }));
            assert_eq!(r["ok"]["focus_delta"]["after_label"], "Quit");
            let r = host.handle(&json!({ "cmd": "pad_press", "button": "south" }));
            assert_eq!(r["ok"]["mode"], "frontend");
        }

        assert_eq!(view.ended_count, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
