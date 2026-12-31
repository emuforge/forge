//! **Shared WebAssembly mini-frontend and per-system touch controller overlay (`wasmemu-ui.wasm`).**
//!
//! Runs on the browser's main UI thread beside any pure `forge-wasm` core running in a Web Worker.
//! Zero host imports, zero Emscripten, zero `wasm-bindgen`.
//!
//! Provides:
//! - Full per-system touch controls from [`forge_app::touch_controls`] (Overlay and Bezel modes,
//!   console-themed bezels, dirty-rect RGBA blitting, dynamic mid-game controller switching such
//!   as `cabemu`'s 12 arcade panels and PlayStation DualShock, floating balltop joysticks, analog
//!   pedals, and direct touchscreen/light-gun taps outside controls).
//! - The stripped-down FORGE-01 mini-frontend pause menu ([`forge_app::ingame::MiniMenu`]) with
//!   categorized core/app settings, 16-language UI, visual savestate grid, game saves, disc swap,
//!   controls remapping, and live touch settings.

use std::cell::RefCell;
#[cfg(target_family = "wasm")]
use std::time::{Duration, UNIX_EPOCH};

use forge_app::control::{Control, Itself, Target, shown};
use forge_app::ingame::draw::Image;
use forge_app::ingame::i18n::{self, Locale};
use forge_app::ingame::{HostAction, MenuConfig, MiniMenu, TouchMenuMode};
use forge_app::mirror::{self, Game};
use forge_app::names::{PadButton, PadRead};
use forge_app::picture::place_of;
#[cfg(target_family = "wasm")]
use forge_app::session::FarSlot;
use forge_app::session::{Owner, ResetHow, Session};
use forge_app::shell::{Button, DisplayMetrics, DragPhase, GameMenu, InputSource, MenuFlow, Point};
use forge_app::standalone::{Axis, Controls};
use forge_app::touch_controls::{
    DirtyRegion, OverlayUpdate, TouchLayout, TouchOverlayRenderer, TouchPadState, ViewportLayout,
    canonical_system, compute_viewport_for, console_theme,
};
use serde_json::{Value, json};

/// Bit flags returned by [`ui_touch_event`].
pub const TOUCH_OPEN_MENU: u32 = 1 << 0;
/// Touch input state changed.
pub const TOUCH_INPUT_CHANGED: u32 = 1 << 1;
/// Touch layout/viewport bounds changed.
pub const TOUCH_LAYOUT_CHANGED: u32 = 1 << 2;
/// Touch overlay is currently disabled.
pub const TOUCH_DISABLED: u32 = 1 << 3;

/// Fits a picture inside optional top-left sub-bounds `[x, y, w, h]`, returning top-left
/// `[x, y, w, h]` coordinates in the window (for CSS/canvas positioning in the browser).
fn place_in_bounds_top_left(
    window: (u32, u32),
    bounds: Option<[i32; 4]>,
    size: (u32, u32),
    shape: Option<f64>,
    integer: bool,
) -> [i32; 4] {
    let Some(bounds) = bounds else {
        let [lx, ly, pw, ph] = place_of(window, size, shape, integer);
        let top_y = window.1 as i32 - ly - ph;
        return [lx, top_y, pw, ph];
    };
    let bw = bounds[2].max(1) as u32;
    let bh = bounds[3].max(1) as u32;
    let [lx, ly, pw, ph] = place_of((bw, bh), size, shape, integer);
    let top_y = bounds[1] + (bh as i32 - ly - ph);
    [bounds[0] + lx, top_y, pw, ph]
}

struct WebSession {
    session: Session,
    controls: Controls,
    axes: &'static [Axis],
    slot: usize,
    frame: u64,
    save_len: usize,
    touch_mode: TouchMenuMode,
    touch_layout: TouchLayout,
    touch_pad: TouchPadState,
    touch_vp: Option<ViewportLayout>,
    touch_renderer: TouchOverlayRenderer,
    touch_regions: Vec<DirtyRegion>,
    touch_shown: bool,
    using_touch: bool,
    touch_tap_active: bool,
    controller_hint: Option<String>,
    actions: Vec<Value>,
}

impl WebSession {
    fn open(hello: &Value, game: &Game, settings: &[(String, Value)]) -> Result<Self, String> {
        let session = mirror::open(hello, game, settings)?;
        let emulator = session.emulator();
        let axes: &'static [Axis] = &[];
        let controls = Controls::new(emulator.name, emulator.buttons, axes);
        let touch_layout = TouchLayout::default_for(canonical_system(emulator.name));
        Ok(Self {
            session,
            controls,
            axes,
            slot: 0,
            frame: 0,
            save_len: 0,
            touch_mode: TouchMenuMode::Auto,
            touch_layout,
            touch_pad: TouchPadState::default(),
            touch_vp: None,
            touch_renderer: TouchOverlayRenderer::default(),
            touch_regions: Vec::new(),
            touch_shown: false,
            using_touch: false,
            touch_tap_active: false,
            controller_hint: None,
            actions: Vec::new(),
        })
    }

    fn act(&mut self, action: &str, with: Value) {
        let mut obj = json!({ "action": action });
        if let (Value::Object(map), Value::Object(extra)) = (&mut obj, with) {
            map.extend(extra);
        }
        self.actions.push(obj);
    }

    fn touch_visible(&self, menu_open: bool) -> bool {
        if menu_open || !self.touch_layout.enabled {
            return false;
        }
        match self.touch_mode {
            TouchMenuMode::On => true,
            TouchMenuMode::Off => false,
            TouchMenuMode::Auto => self.using_touch,
        }
    }

    fn aspect_and_integer(&self, core: f64, square: f64) -> (Option<f64>, bool) {
        let settings = self.session.settings();
        let now = |id: &str| settings.iter().find(|s| s.id == id);
        let integer = now("integer_scale").is_some_and(|s| s.value != 0);
        let chosen = now("aspect").filter(|s| s.value != s.default);
        let chosen = chosen.map(|s| shown(s.values, s.value));
        let shape = match chosen.as_ref().and_then(Value::as_str) {
            None => Some(core),
            Some("4:3") => Some(4.0 / 3.0),
            Some("16:9") => Some(16.0 / 9.0),
            Some("Console") => Some(square),
            Some(_) => None,
        };
        (shape, integer)
    }

    fn sync_touch_vp(
        &mut self,
        window: (u32, u32),
        insets: [f32; 4],
        core: f64,
        square: f64,
        menu_open: bool,
    ) -> Option<ViewportLayout> {
        let (shape, _) = self.aspect_and_integer(core, square);
        let aspect = match shape {
            Some(s) if s.is_finite() && s > 0.2 && s < 5.0 => s as f32,
            _ => console_theme(&self.touch_layout.system).aspect,
        };
        if self.touch_layout.fit(aspect) {
            self.touch_pad.clear();
            self.touch_pad.mark_dirty();
            self.touch_renderer.invalidate();
        }
        if !self.touch_visible(menu_open) || window.0 == 0 || window.1 == 0 {
            self.touch_vp = None;
            return None;
        }
        let vp = compute_viewport_for(window, insets, aspect, &self.touch_layout);
        if self.touch_vp != Some(vp) {
            self.touch_vp = Some(vp);
            self.touch_pad.mark_dirty();
        }
        Some(vp)
    }

    fn apply_info(&mut self, info: &Value) -> bool {
        let mut changed = false;
        if let Some(axes) = mirror::axes(info)
            && self.axes.len() != axes.len()
        {
            self.axes = axes;
            let emulator = self.session.emulator();
            self.controls = Controls::new(emulator.name, emulator.buttons, self.axes);
        }
        if let Some(square) = info["square"].as_f64()
            && square.is_finite()
            && square > 0.2
            && square < 5.0
            && self.touch_layout.fit(square as f32)
        {
            self.touch_pad.clear();
            self.touch_vp = None;
            self.touch_renderer.invalidate();
            self.touch_pad.mark_dirty();
            changed = true;
        }
        let next_ctrl = info["controller"].as_str().map(str::to_owned);
        if self.controller_hint != next_ctrl {
            self.controller_hint = next_ctrl;
            if self.touch_layout.follow(self.controller_hint.as_deref()) {
                self.touch_pad.clear();
                self.touch_vp = None;
                self.touch_renderer.invalidate();
                self.touch_pad.mark_dirty();
                changed = true;
            }
        }
        if let Some(save_len) = info["saveBytes"].as_u64() {
            self.save_len = usize::try_from(save_len).unwrap_or(usize::MAX);
        }
        if let Some(why) = info["stopped"].as_str() {
            self.session.stop_with(why.to_owned());
        } else if info.get("stopped").is_some_and(Value::is_null) {
            self.session.clear_stopped();
        }
        changed
    }

    fn touch_input_json(&mut self, game_size: (u32, u32)) -> Value {
        let (mut buttons, mut axes, mut triggers) = (0u32, [0i32; 4], [0u32; 2]);
        if self.touch_visible(false) {
            let input = self.controls.gamepad(&self.touch_pad);
            buttons = input.buttons;
            for (bit, button) in self.session.emulator().buttons.iter().enumerate() {
                if bit < 32 && self.touch_pad.holds(button.name) {
                    buttons |= 1 << bit;
                }
            }
            axes = [
                i32::from(input.axes[0]),
                i32::from(input.axes[1]),
                i32::from(input.axes[2]),
                i32::from(input.axes[3]),
            ];
            triggers[0] = (self.touch_pad.pressure(PadButton::LeftTrigger2) * 255.0).round() as u32;
            triggers[1] =
                (self.touch_pad.pressure(PadButton::RightTrigger2) * 255.0).round() as u32;
        }
        let pointer = if let Some(((x, y), pressed)) = self.touch_pad.tapped() {
            self.touch_tap_active = true;
            let (w, h) = (game_size.0.max(1) as f32, game_size.1.max(1) as f32);
            Some(json!({ "dot": [(x * w) as i32, (y * h) as i32], "pressed": pressed }))
        } else if self.touch_tap_active {
            self.touch_tap_active = false;
            Some(json!({ "dot": null, "pressed": false }))
        } else {
            None
        };
        json!({
            "buttons": buttons,
            "axes": axes,
            "triggers": triggers,
            "pointer": pointer,
        })
    }

    fn update_touch_overlay(
        &mut self,
        window: (u32, u32),
        insets: [f32; 4],
        core: f64,
        square: f64,
        menu_open: bool,
        force: bool,
    ) -> Option<Value> {
        let Some(vp) = self.sync_touch_vp(window, insets, core, square, menu_open) else {
            self.touch_regions.clear();
            if self.touch_shown || force {
                self.touch_shown = false;
                self.touch_renderer.invalidate();
                return Some(json!({ "visible": false }));
            }
            return None;
        };
        if force || !self.touch_shown {
            self.touch_renderer.invalidate();
            self.touch_pad.mark_dirty();
        }
        if !self.touch_pad.take_dirty() && self.touch_shown {
            return None;
        }
        self.touch_regions.clear();
        match self.touch_renderer.update(&self.touch_layout, &vp, &self.touch_pad) {
            OverlayUpdate::None => None,
            OverlayUpdate::Full(rgba, (w, h)) => {
                self.touch_shown = true;
                Some(json!({
                    "visible": true,
                    "full": true,
                    "w": w,
                    "h": h,
                    "ptr": rgba.as_ptr() as usize,
                    "len": rgba.len(),
                }))
            }
            OverlayUpdate::Regions(regions) => {
                self.touch_shown = true;
                self.touch_regions = regions;
                let list: Vec<Value> = self
                    .touch_regions
                    .iter()
                    .map(|r| {
                        json!({
                            "x": r.x,
                            "y": r.y,
                            "w": r.width,
                            "h": r.height,
                            "ptr": r.rgba.as_ptr() as usize,
                            "len": r.rgba.len(),
                        })
                    })
                    .collect();
                Some(json!({
                    "visible": true,
                    "full": false,
                    "w": vp.window.0,
                    "h": vp.window.1,
                    "regions": list,
                }))
            }
        }
    }
}

impl Control for WebSession {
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
        true
    }

    fn frame(&self) -> u64 {
        self.frame
    }

    fn slot(&self) -> usize {
        self.slot
    }

    fn pause(&mut self, _paused: bool) {}

    fn set(&mut self, setting: usize, value: i32) {
        self.session.set(setting, value);
        if let Some(now) = self.session.settings().into_iter().find(|s| s.index == setting) {
            let owner = if now.owner == Owner::App { "app" } else { "core" };
            self.act(
                "set",
                json!({ "id": now.id, "owner": owner, "value": shown(now.values, now.value) }),
            );
        }
    }

    fn save_state(&mut self, to: &Target) -> Result<(), String> {
        let Target::Slot(slot) = to else {
            return Err("slots only on web".into());
        };
        self.slot = *slot;
        self.act("save_slot", json!({ "slot": slot }));
        Ok(())
    }

    fn load_state(&mut self, from: &Target) -> Result<bool, String> {
        let Target::Slot(slot) = from else {
            return Err("slots only on web".into());
        };
        self.slot = *slot;
        self.act("load_slot", json!({ "slot": slot }));
        Ok(false)
    }

    fn delete_slot(&mut self, slot: usize) -> Result<(), String> {
        self.act("delete_slot", json!({ "slot": slot }));
        Ok(())
    }

    fn reset(&mut self, hard: bool) -> Result<ResetHow, String> {
        self.act("reset", json!({ "hard": hard }));
        Ok(if hard { ResetHow::Power } else { ResetHow::Button })
    }

    fn save_data(&self) -> Option<&[u8]> {
        None
    }

    fn save_data_len(&self) -> usize {
        self.save_len
    }

    fn set_touch_layout(&mut self, layout: Option<TouchLayout>) {
        if let Some(next) = layout {
            self.touch_layout = next;
            self.touch_vp = None;
            self.touch_renderer.invalidate();
            self.touch_pad.mark_dirty();
        }
    }

    fn does_itself(&mut self, what: Itself) -> bool {
        match what {
            // `MiniMenu` already emits `HostAction::Screenshot` and `HostAction::ExportSave`,
            // so report them as host-handled here without queuing a second duplicate action.
            Itself::Screenshot | Itself::ExportSave | Itself::KeepSave => true,
            Itself::Open(_) => false,
        }
    }

    fn picture(&self) -> ((u32, u32), Vec<u8>) {
        ((0, 0), Vec::new())
    }

    fn quit(&mut self) {
        self.act("close_game", json!({}));
    }
}

struct UiState {
    menu: MiniMenu,
    menu_open: bool,
    session: Option<WebSession>,
    rgba: Vec<u8>,
    out_buf: Vec<u8>,
    insets: [f32; 4],
    is_touch: bool,
    default_touch_mode: TouchMenuMode,
    default_touch_opacity: f32,
    default_touch_scale: f32,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            menu: MiniMenu::new(MenuConfig {
                slot_count: 6,
                can_open_another: true,
                can_close_game: true,
                can_quit: false,
                can_import_save: true,
                can_swap_disc_picker: true,
                show_touch_page: true,
                show_saves_page: true,
                show_controls_page: true,
                show_states_page: true,
            }),
            menu_open: false,
            session: None,
            rgba: Vec::new(),
            out_buf: Vec::new(),
            insets: [0.0; 4],
            is_touch: false,
            default_touch_mode: TouchMenuMode::Auto,
            default_touch_opacity: 0.78,
            default_touch_scale: 1.0,
        }
    }
}

impl UiState {
    fn write_out(&mut self, bytes: &[u8]) -> usize {
        self.out_buf.clear();
        self.out_buf.extend_from_slice(bytes);
        self.out_buf.len()
    }

    fn write_json(&mut self, val: &Value) -> usize {
        let s = serde_json::to_vec(val).unwrap_or_default();
        self.write_out(&s)
    }

    fn sync_menu_touch_to_session(&mut self) {
        if let Some(sess) = &mut self.session {
            if let Some(layout) = self.menu.touch_layout() {
                sess.touch_layout = layout.clone();
                sess.touch_vp = None;
                sess.touch_renderer.invalidate();
                sess.touch_pad.mark_dirty();
            }
            sess.touch_mode = self.menu.touch_mode();
        }
    }

    fn collect_actions(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        for act in self.menu.take_actions() {
            match act {
                HostAction::OpenAnother => out.push(json!({ "action": "open_another" })),
                HostAction::CloseGame => out.push(json!({ "action": "close_game" })),
                HostAction::ImportSave => out.push(json!({ "action": "import_save" })),
                HostAction::ExportSave => out.push(json!({ "action": "export_save" })),
                HostAction::SwapDiscPicker => out.push(json!({ "action": "swap_disc" })),
                HostAction::Screenshot => out.push(json!({ "action": "screenshot" })),
                HostAction::RebindKey { control, key } => {
                    out.push(json!({ "action": "rebind_key", "control": control, "key": key }));
                }
                HostAction::RebindPad { control, pad } => {
                    out.push(json!({ "action": "rebind_pad", "control": control, "pad": pad }));
                }
                HostAction::ResetControls => out.push(json!({ "action": "reset_controls" })),
                HostAction::TouchModeChanged(mode) => {
                    self.default_touch_mode = mode;
                    if let Some(sess) = &mut self.session {
                        sess.touch_mode = mode;
                        sess.touch_layout.enabled = mode != TouchMenuMode::Off;
                        sess.touch_vp = None;
                        sess.touch_renderer.invalidate();
                        sess.touch_pad.mark_dirty();
                    }
                    out.push(json!({ "action": "touch_mode", "mode": mode.as_str() }));
                }
                HostAction::TouchLayoutChanged => {
                    self.sync_menu_touch_to_session();
                    let text =
                        self.session.as_ref().map(|s| s.touch_layout.to_text()).unwrap_or_default();
                    let opacity = self
                        .session
                        .as_ref()
                        .map_or(self.default_touch_opacity, |s| s.touch_layout.opacity);
                    let scale = self
                        .session
                        .as_ref()
                        .and_then(|s| s.touch_layout.landscape.first())
                        .map_or(self.default_touch_scale, |e| e.scale);
                    out.push(json!({
                        "action": "touch_layout",
                        "text": text,
                        "opacity": opacity,
                        "scale": scale,
                    }));
                }
                HostAction::LocaleChanged(loc) => {
                    out.push(json!({ "action": "locale", "language": loc.code() }));
                }
            }
        }
        if let Some(sess) = &mut self.session {
            out.append(&mut sess.actions);
        }
        out
    }
}

thread_local! {
    static STATE: RefCell<UiState> = RefCell::new(UiState::default());
}

fn with_state<R>(f: impl FnOnce(&mut UiState) -> R) -> R {
    STATE.with(|cell| f(&mut cell.borrow_mut()))
}

unsafe fn read_bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 || ptr.is_null() {
        &[]
    } else {
        // SAFETY: host allocated this slice via `ui_alloc` and keeps it valid for the call.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

unsafe fn read_str<'a>(ptr: *const u8, len: usize) -> &'a str {
    // SAFETY: caller upholds `read_bytes` preconditions.
    std::str::from_utf8(unsafe { read_bytes(ptr, len) }).unwrap_or("")
}

fn button_from_code(code: u32) -> Option<Button> {
    Some(match code {
        0 => Button::Up,
        1 => Button::Down,
        2 => Button::Left,
        3 => Button::Right,
        4 => Button::South,
        5 => Button::East,
        6 => Button::West,
        7 => Button::North,
        8 => Button::L1,
        9 => Button::R1,
        10 => Button::L2,
        11 => Button::R2,
        12 => Button::Start,
        13 => Button::Select,
        _ => return None,
    })
}

/// Allocates `len` bytes in Wasm linear memory (returns null when `len == 0`).
#[unsafe(no_mangle)]
pub extern "C" fn ui_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::null_mut();
    }
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// Frees memory previously returned by [`ui_alloc`].
///
/// # Safety
/// `ptr` must have been returned by [`ui_alloc`] with the same `len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        // SAFETY: matches `ui_alloc`.
        unsafe {
            drop(Vec::from_raw_parts(ptr, 0, len));
        }
    }
}

/// Pointer to the last JSON/UTF-8 output buffer written by a `ui_*` call.
#[unsafe(no_mangle)]
pub extern "C" fn ui_out_ptr() -> *const u8 {
    with_state(|st| st.out_buf.as_ptr())
}

/// Length in bytes of [`ui_out_ptr`].
#[unsafe(no_mangle)]
pub extern "C" fn ui_out_len() -> usize {
    with_state(|st| st.out_buf.len())
}

/// Configures mini-frontend capabilities and defaults from a JSON object.
///
/// # Safety
/// `(ptr, len)` must point to valid UTF-8 JSON bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_init(ptr: *const u8, len: usize) {
    // SAFETY: host guarantees valid readable slice.
    let raw = unsafe { read_str(ptr, len) };
    let val: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    with_state(|st| {
        let mut cfg = MenuConfig {
            slot_count: val["slotCount"].as_u64().map_or(6, |n| n as usize),
            can_open_another: val["canOpenAnother"].as_bool().unwrap_or(true),
            can_close_game: val["canCloseGame"].as_bool().unwrap_or(true),
            can_quit: false,
            can_import_save: val["canImportSave"].as_bool().unwrap_or(true),
            can_swap_disc_picker: val["canSwapDisc"].as_bool().unwrap_or(true),
            show_touch_page: val["showTouch"].as_bool().unwrap_or(true),
            show_saves_page: val["showSaves"].as_bool().unwrap_or(true),
            show_controls_page: val["showControls"].as_bool().unwrap_or(true),
            show_states_page: val["showStates"].as_bool().unwrap_or(true),
        };
        if cfg.slot_count == 0 {
            cfg.slot_count = 6;
        }
        st.menu.set_config(cfg);
        if let Some(lang) = val["language"].as_str()
            && let Some(loc) = Locale::parse(lang)
        {
            i18n::set_locale(loc);
        }
        if let Some(mode) = val["touchMode"].as_str() {
            st.default_touch_mode = TouchMenuMode::parse(mode);
        }
        if let Some(op) = val["touchOpacity"].as_f64() {
            st.default_touch_opacity = (op as f32).clamp(0.2, 1.0);
        }
        if let Some(sc) = val["touchScale"].as_f64() {
            st.default_touch_scale = (sc as f32).clamp(0.6, 1.4);
        }
    });
}

/// Switches the active 16-language UI locale.
///
/// # Safety
/// `(ptr, len)` must point to valid UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_set_locale(ptr: *const u8, len: usize) {
    // SAFETY: host guarantees valid readable slice.
    let raw = unsafe { read_str(ptr, len) };
    let hints: Vec<&str> = raw.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    i18n::set_locale(Locale::resolve(&hints));
}

/// Updates display viewport metrics and dark/light theme mode.
#[unsafe(no_mangle)]
pub extern "C" fn ui_set_metrics(w: u32, h: u32, scale: f32, touch: u32, dark: u32) {
    let _ = (w, h);
    with_state(|st| {
        st.is_touch = touch != 0;
        st.menu.display_metrics(DisplayMetrics {
            scale: scale.clamp(0.5, 4.0),
            insets: st.insets,
            touch: touch != 0,
            dark_mode: Some(dark != 0),
        });
    });
}

/// Opens a mirrored core session and initializes its per-system touch layout.
/// Returns `0` on success, `-1` on error.
///
/// # Safety
/// All `(ptr, len)` slices must point to valid UTF-8 JSON bytes in Wasm memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_open_game(
    hello_ptr: *const u8,
    hello_len: usize,
    game_ptr: *const u8,
    game_len: usize,
    settings_ptr: *const u8,
    settings_len: usize,
) -> i32 {
    // SAFETY: host guarantees valid readable slices.
    let hello_str = unsafe { read_str(hello_ptr, hello_len) };
    // SAFETY: host guarantees valid readable slices.
    let game_str = unsafe { read_str(game_ptr, game_len) };
    // SAFETY: host guarantees valid readable slices.
    let settings_str = unsafe { read_str(settings_ptr, settings_len) };

    let Ok(hello) = serde_json::from_str::<Value>(hello_str) else {
        return -1;
    };
    let game_val: Value = serde_json::from_str(game_str).unwrap_or(Value::Null);
    let title = game_val["title"].as_str().unwrap_or("Game").to_owned();
    let id = game_val["id"].as_str().unwrap_or("game").to_owned();
    let frame_rate = game_val["frameRate"].as_f64().unwrap_or(60.0);
    let changes_discs = game_val["changesDiscs"].as_bool().unwrap_or(false);
    let game = Game { title, id, frame_rate, changes_discs };

    let settings_val: Value = serde_json::from_str(settings_str).unwrap_or(Value::Null);
    let mut settings = Vec::new();
    if let Some(map) = settings_val.as_object() {
        for (k, v) in map {
            settings.push((k.clone(), v.clone()));
        }
    }

    with_state(|st| {
        let Ok(mut sess) = WebSession::open(&hello, &game, &settings) else {
            return -1;
        };
        sess.touch_mode = st.default_touch_mode;
        sess.touch_layout.enabled = st.default_touch_mode != TouchMenuMode::Off;
        // On touch devices, start with touch controls active right away (matching the native
        // mobile frontend) so portrait viewports bump the screen to the top immediately.
        sess.using_touch = st.is_touch;
        sess.touch_layout.opacity = st.default_touch_opacity;
        for el in &mut sess.touch_layout.portrait {
            el.scale = st.default_touch_scale;
        }
        for el in &mut sess.touch_layout.landscape {
            el.scale = st.default_touch_scale;
        }
        st.menu.reset_session();
        st.menu.set_touch_state(sess.touch_mode, sess.touch_layout.clone());
        st.menu_open = false;
        st.session = Some(sess);
        0
    })
}

/// Closes the active mirrored session and resets touch/menu state.
#[unsafe(no_mangle)]
pub extern "C" fn ui_close_game() {
    with_state(|st| {
        st.session = None;
        st.menu_open = false;
        st.menu.reset_session();
    });
}

/// Applies persisted or host-supplied touch preferences and optional serialized `TouchLayout` text.
///
/// # Safety
/// Both `(ptr, len)` slices must point to valid UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_set_touch_prefs(
    mode_ptr: *const u8,
    mode_len: usize,
    opacity: f32,
    scale: f32,
    layout_ptr: *const u8,
    layout_len: usize,
) {
    // SAFETY: host guarantees valid readable slices.
    let mode_str = unsafe { read_str(mode_ptr, mode_len) };
    // SAFETY: host guarantees valid readable slices.
    let layout_str = unsafe { read_str(layout_ptr, layout_len) };
    with_state(|st| {
        if !mode_str.is_empty() {
            st.default_touch_mode = TouchMenuMode::parse(mode_str);
        }
        if opacity.is_finite() && opacity > 0.0 {
            st.default_touch_opacity = opacity.clamp(0.2, 1.0);
        }
        if scale.is_finite() && scale > 0.0 {
            st.default_touch_scale = scale.clamp(0.6, 1.4);
        }
        if let Some(sess) = &mut st.session {
            if !layout_str.trim().is_empty() {
                sess.touch_layout = TouchLayout::parse(&sess.touch_layout.system, layout_str);
            }
            sess.touch_mode = st.default_touch_mode;
            sess.touch_layout.enabled = st.default_touch_mode != TouchMenuMode::Off;
            if opacity.is_finite() && opacity > 0.0 {
                sess.touch_layout.opacity = st.default_touch_opacity;
            }
            if scale.is_finite() && scale > 0.0 && layout_str.trim().is_empty() {
                for el in &mut sess.touch_layout.portrait {
                    el.scale = st.default_touch_scale;
                }
                for el in &mut sess.touch_layout.landscape {
                    el.scale = st.default_touch_scale;
                }
            }
            sess.touch_vp = None;
            sess.touch_renderer.invalidate();
            sess.touch_pad.mark_dirty();
            st.menu.set_touch_state(sess.touch_mode, sess.touch_layout.clone());
        }
    });
}

/// Updates live core info (`controller` hint, `square` aspect, `stopped`, `saveBytes`).
/// Returns `1` if the active touch controller layout switched.
///
/// # Safety
/// `(ptr, len)` must point to valid UTF-8 JSON bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_set_info(ptr: *const u8, len: usize) -> u32 {
    // SAFETY: host guarantees valid readable slice.
    let raw = unsafe { read_str(ptr, len) };
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return 0;
    };
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return 0;
        };
        let changed = sess.apply_info(&val);
        if changed {
            st.menu.set_touch_state(sess.touch_mode, sess.touch_layout.clone());
            1
        } else {
            0
        }
    })
}

/// Updates savestate slot metadata (`[{"slot":0,"savedAt":1700000000}, ...]`).
///
/// # Safety
/// `(ptr, len)` must point to valid UTF-8 JSON bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_set_slots(ptr: *const u8, len: usize) {
    // SAFETY: host guarantees valid readable slice.
    let raw = unsafe { read_str(ptr, len) };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return;
        };
        #[cfg(target_family = "wasm")]
        {
            let mut far = Vec::new();
            for item in arr {
                if let Some(slot) = item["slot"].as_u64() {
                    let secs = item["savedAt"].as_u64().unwrap_or(0);
                    // Accept milliseconds or seconds from JS Date.now().
                    let unix_secs = if secs > 10_000_000_000 { secs / 1000 } else { secs };
                    let saved = UNIX_EPOCH
                        .checked_add(Duration::from_secs(unix_secs))
                        .unwrap_or(UNIX_EPOCH);
                    far.push(FarSlot { slot: slot as usize, saved, picture: None });
                }
            }
            sess.session.show_slots(far);
        }
        #[cfg(not(target_family = "wasm"))]
        let _ = (sess, arr);
    });
}

/// Decodes and caches a PNG thumbnail for `slot` (or clears it if `len == 0`).
///
/// # Safety
/// `(ptr, len)` must point to valid PNG bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_set_slot_thumb(slot: u32, ptr: *const u8, len: usize) {
    // SAFETY: host guarantees valid readable slice.
    let bytes = unsafe { read_bytes(ptr, len) };
    let img = if bytes.is_empty() { None } else { Image::from_png(bytes) };
    with_state(|st| {
        st.menu.set_slot_thumbnail(slot as usize, img);
    });
}

/// Sets the human-readable `(name, pad, key)` bindings list shown on the Controls page.
///
/// # Safety
/// `(ptr, len)` must point to valid UTF-8 JSON bytes (`[{"name","pad","key"}, ...]`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_set_controls_view(ptr: *const u8, len: usize) {
    // SAFETY: host guarantees valid readable slice.
    let raw = unsafe { read_str(ptr, len) };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    let rows: Vec<(String, String, String)> = arr
        .into_iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap_or("").to_owned(),
                v["pad"].as_str().unwrap_or("").to_owned(),
                v["key"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    with_state(|st| st.menu.set_controls_override(Some(rows)));
}

/// Sets a short status toast message inside the menu.
///
/// # Safety
/// `(ptr, len)` must point to valid UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_set_toast(ptr: *const u8, len: usize) {
    // SAFETY: host guarantees valid readable slice.
    let msg = unsafe { read_str(ptr, len) }.to_owned();
    with_state(|st| st.menu.set_toast(msg));
}

/// Notes physical gamepad activity so `Auto` touch mode hides on-screen controls cleanly.
#[unsafe(no_mangle)]
pub extern "C" fn ui_note_gamepad() -> u32 {
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return 0;
        };
        if sess.touch_mode == TouchMenuMode::Auto && sess.using_touch {
            sess.using_touch = false;
            sess.touch_pad.clear();
            sess.touch_vp = None;
            sess.touch_renderer.invalidate();
            1
        } else {
            0
        }
    })
}

/// Handles a browser multi-touch pointer event (`phase`: 0=Down, 1=Move, 2=Up, 3=Cancel)
/// over the game viewport. Returns [`TOUCH_*`] bit flags.
#[unsafe(no_mangle)]
pub extern "C" fn ui_touch_event(
    phase: u32,
    id: i32,
    x: f32,
    y: f32,
    w: u32,
    h: u32,
    core_aspect: f32,
    square_aspect: f32,
) -> u32 {
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return TOUCH_DISABLED;
        };
        if !sess.touch_layout.enabled || sess.touch_mode == TouchMenuMode::Off {
            return TOUCH_DISABLED;
        }
        let insets = st.insets;
        let core = f64::from(core_aspect);
        let square = f64::from(square_aspect);
        if sess.touch_mode == TouchMenuMode::Auto && !sess.using_touch {
            if phase == 0 {
                sess.using_touch = true;
                sess.touch_vp = None;
                sess.touch_renderer.invalidate();
                sess.touch_pad.mark_dirty();
                let _ = sess.sync_touch_vp((w, h), insets, core, square, st.menu_open);
                return TOUCH_LAYOUT_CHANGED;
            }
            return 0;
        }
        let Some(vp) = sess.sync_touch_vp((w, h), insets, core, square, st.menu_open) else {
            return 0;
        };
        match phase {
            0 => {
                if sess.touch_pad.pointer_down(id, (x, y), &sess.touch_layout, &vp) {
                    sess.touch_pad.clear();
                    TOUCH_OPEN_MENU | TOUCH_INPUT_CHANGED
                } else {
                    TOUCH_INPUT_CHANGED
                }
            }
            1 => {
                sess.touch_pad.pointer_move(id, (x, y), &sess.touch_layout, &vp);
                TOUCH_INPUT_CHANGED
            }
            2 => {
                sess.touch_pad.pointer_up(id, &sess.touch_layout, &vp);
                TOUCH_INPUT_CHANGED
            }
            _ => {
                sess.touch_pad.clear();
                TOUCH_INPUT_CHANGED
            }
        }
    })
}

/// Clears all held touch pointers (on pause, menu open, blur, or game close).
#[unsafe(no_mangle)]
pub extern "C" fn ui_touch_clear() {
    with_state(|st| {
        if let Some(sess) = &mut st.session {
            sess.touch_pad.clear();
            sess.touch_tap_active = false;
        }
    });
}

/// Writes the current mapped touch controller input JSON into [`ui_out_ptr`].
#[unsafe(no_mangle)]
pub extern "C" fn ui_touch_input_json(game_w: u32, game_h: u32) -> usize {
    with_state(|st| {
        let val = match &mut st.session {
            Some(sess) => sess.touch_input_json((game_w, game_h)),
            None => {
                json!({ "buttons": 0, "axes": [0, 0, 0, 0], "triggers": [0, 0], "pointer": null })
            }
        };
        st.write_json(&val)
    })
}

/// Computes a full or dirty-rect touch overlay RGBA update for `#touch-canvas`.
/// Returns byte length of JSON written to [`ui_out_ptr`], or `0` when nothing changed.
#[unsafe(no_mangle)]
pub extern "C" fn ui_touch_overlay_update(
    w: u32,
    h: u32,
    core_aspect: f32,
    square_aspect: f32,
    menu_open: u32,
    force: u32,
) -> usize {
    with_state(|st| {
        let insets = st.insets;
        let open = menu_open != 0 || st.menu_open;
        let update = match &mut st.session {
            Some(sess) => sess.update_touch_overlay(
                (w, h),
                insets,
                f64::from(core_aspect),
                f64::from(square_aspect),
                open,
                force != 0,
            ),
            None => (force != 0).then(|| json!({ "visible": false })),
        };
        match update {
            Some(val) => st.write_json(&val),
            None => 0,
        }
    })
}

/// Computes the game canvas placement `[x, y, w, h]` in top-left pixels inside the stage,
/// bumping the screen to the top in portrait mode (matching the native mobile frontend) and
/// reserving room for Bezel touch controls when active.
#[unsafe(no_mangle)]
pub extern "C" fn ui_place_game(
    w: u32,
    h: u32,
    game_w: u32,
    game_h: u32,
    core_aspect: f32,
    square_aspect: f32,
    _menu_open: u32,
) -> usize {
    with_state(|st| {
        let insets = st.insets;
        let rect = match &mut st.session {
            Some(sess) => {
                let (shape, integer) =
                    sess.aspect_and_integer(f64::from(core_aspect), f64::from(square_aspect));
                // Keep the game canvas in its steady play position even while the pause menu is
                // open, and in portrait always bump it toward the top to leave room for controls.
                let bounds = sess
                    .sync_touch_vp(
                        (w, h),
                        insets,
                        f64::from(core_aspect),
                        f64::from(square_aspect),
                        false,
                    )
                    .and_then(|vp| vp.game_bounds)
                    .or_else(|| {
                        if h > w {
                            let aspect = shape
                                .filter(|s| s.is_finite() && *s > 0.2 && *s < 5.0)
                                .unwrap_or(4.0 / 3.0)
                                as f32;
                            let vp =
                                compute_viewport_for((w, h), insets, aspect, &sess.touch_layout);
                            vp.game_bounds
                        } else {
                            None
                        }
                    });
                place_in_bounds_top_left(
                    (w, h),
                    bounds,
                    (game_w.max(1), game_h.max(1)),
                    shape,
                    integer,
                )
            }
            None => place_in_bounds_top_left(
                (w, h),
                None,
                (game_w.max(1), game_h.max(1)),
                Some(f64::from(core_aspect)),
                false,
            ),
        };
        st.write_json(&json!(rect))
    })
}

/// Opens or closes the mini-frontend pause menu.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_open(open: u32) {
    with_state(|st| {
        let next = open != 0;
        st.menu_open = next;
        if next && let Some(sess) = &mut st.session {
            sess.touch_pad.clear();
            st.menu.set_touch_state(sess.touch_mode, sess.touch_layout.clone());
            st.menu.open(sess);
        }
    });
}

/// Returns `1` if the mini-frontend menu is currently capturing a key or gamepad press to rebind.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_capturing() -> u32 {
    with_state(|st| u32::from(st.menu.capturing_input()))
}

/// Delivers a standard menu navigation button press (`0..=13`). Returns `1` to close/resume.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_press(code: u32) -> u32 {
    let Some(btn) = button_from_code(code) else {
        return 0;
    };
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return 0;
        };
        let flow = st.menu.press(btn, sess);
        if flow == MenuFlow::Resume {
            st.menu_open = false;
            1
        } else {
            0
        }
    })
}

/// Delivers a captured keyboard key code string during button remapping.
///
/// # Safety
/// `(ptr, len)` must point to valid UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_menu_key_capture(ptr: *const u8, len: usize) -> u32 {
    // SAFETY: host guarantees valid readable slice.
    let name = unsafe { read_str(ptr, len) }.to_owned();
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return 0;
        };
        let flow = st.menu.captured_key(&name, sess);
        u32::from(flow == MenuFlow::Resume)
    })
}

/// Delivers a captured gamepad input name during button remapping.
///
/// # Safety
/// `(ptr, len)` must point to valid UTF-8 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ui_menu_pad_capture(ptr: *const u8, len: usize) -> u32 {
    // SAFETY: host guarantees valid readable slice.
    let name = unsafe { read_str(ptr, len) }.to_owned();
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return 0;
        };
        let flow = st.menu.captured_pad(&name, sess);
        u32::from(flow == MenuFlow::Resume)
    })
}

/// Delivers a pointer click/tap (`kind`: 0=Click, 1=Touch, 2=RightClick, 3=DoubleClick).
/// Returns `1` to close/resume.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_point(x: f64, y: f64, kind: u32) -> u32 {
    let how = match kind {
        1 => Point::Touch,
        2 => Point::RightClick,
        3 => Point::DoubleClick,
        _ => Point::Click,
    };
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return 0;
        };
        let flow = st.menu.point((x, y), how, sess);
        if flow == MenuFlow::Resume {
            st.menu_open = false;
            1
        } else {
            0
        }
    })
}

/// Delivers pointer hover updates. Returns `1` when hovering an interactive control.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_hover(active: u32, x: f64, y: f64) -> u32 {
    with_state(|st| u32::from(st.menu.hover((active != 0).then_some((x, y)))))
}

/// Updates the WebAssembly monotonic clock from host `performance.now()` milliseconds so kinetic
/// touch scroll velocity and inertial coasting run on accurate browser timestamps.
#[unsafe(no_mangle)]
pub extern "C" fn ui_set_now_ms(ms: f64) {
    #[cfg(target_family = "wasm")]
    forge_app::clock::set_now_ms(ms);
    #[cfg(not(target_family = "wasm"))]
    let _ = ms;
}

/// Updates the WebAssembly UTC Unix timestamp (in whole seconds from `Date.now() / 1000`) so
/// savestate age labels ("Just now", "5m", "2h") stay accurate without `SystemTime::now()`.
#[unsafe(no_mangle)]
pub extern "C" fn ui_set_unix_secs(secs: f64) {
    #[cfg(target_family = "wasm")]
    if secs.is_finite() && secs >= 0.0 {
        forge_app::clock::set_unix_secs(secs as u64);
    }
    #[cfg(not(target_family = "wasm"))]
    let _ = secs;
}

/// Notifies the menu of a finger touch-down so an active kinetic fling can be caught and chained.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_touch_down() {
    with_state(|st| st.menu.touch_down());
}

/// Delivers discrete mouse-wheel scroll delta in pixels (clamped directly without mobile fling).
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_wheel(by: f64) {
    with_state(|st| st.menu.wheel_scroll(by as f32));
}

/// Delivers touch scroll delta in pixels (fed through kinetic `Overscroll`).
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_scroll(by: f64) -> u32 {
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return 0;
        };
        u32::from(st.menu.scroll(by, sess) == MenuFlow::Resume)
    })
}

/// Releases an active touch scroll gesture so kinetic inertia and rubber-band spring-back animate.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_scroll_end() {
    with_state(|st| st.menu.scroll_end());
}

/// Advances time-based menu animations (inertial fling and rubber-band spring-back) to `ms`
/// (`performance.now()`). Returns `1` when a redraw is needed.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_tick(ms: f64) -> u32 {
    ui_set_now_ms(ms);
    with_state(|st| u32::from(st.menu_open && st.menu.tick()))
}

/// Delivers pointer drag events (`phase`: 0=Start, 1=Move, 2=End) for sliders.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_drag(phase: u32, x: f64, y: f64) -> u32 {
    let p = match phase {
        0 => DragPhase::Start,
        1 => DragPhase::Move,
        _ => DragPhase::End,
    };
    with_state(|st| {
        let Some(sess) = &mut st.session else {
            return 0;
        };
        u32::from(st.menu.drag(p, (x, y), sess))
    })
}

/// Notifies the menu whether gamepad (`1`) or mouse/keyboard (`0`) is active.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_input_source(gamepad: u32) {
    with_state(|st| {
        st.menu.input_source(if gamepad != 0 {
            InputSource::Gamepad
        } else {
            InputSource::MouseKeyboard
        });
    });
}

/// Returns `1` if the mini-frontend pause menu needs redrawing.
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_changed() -> u32 {
    with_state(|st| u32::from(st.menu_open && st.menu.changed()))
}

/// Renders the mini-frontend pause menu into an RGBA8 buffer of `w * h * 4` bytes and returns
/// its pointer in Wasm linear memory (or null if no session is open).
#[unsafe(no_mangle)]
pub extern "C" fn ui_menu_render(w: u32, h: u32) -> *const u8 {
    with_state(|st| {
        let Some(sess) = &st.session else {
            return std::ptr::null();
        };
        if w == 0 || h == 0 {
            return std::ptr::null();
        }
        let Some(len) = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) else {
            return std::ptr::null();
        };
        st.rgba.resize(len, 0);
        st.rgba.fill(0);
        st.menu.draw(&mut st.rgba, (w, h), sess);
        st.rgba.as_ptr()
    })
}

/// Drains all queued host actions from the menu and mirrored session as a JSON array in
/// [`ui_out_ptr`]. Returns the byte length (`2` for `[]` when idle).
#[unsafe(no_mangle)]
pub extern "C" fn ui_take_actions() -> usize {
    with_state(|st| {
        let acts = st.collect_actions();
        st.write_json(&Value::Array(acts))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cabemu_hello() -> String {
        json!({
            "interface": "0.1",
            "emulator": {
                "name": "cabemu",
                "version": "0.1.0",
                "commit": "test",
                "files": ["zip"]
            },
            "buttons": [
                { "name": "Up", "pad": "up" },
                { "name": "Down", "pad": "down" },
                { "name": "Left", "pad": "left" },
                { "name": "Right", "pad": "right" },
                { "name": "Button 1", "pad": "south" },
                { "name": "Button 2", "pad": "east" },
                { "name": "Button 3", "pad": "west" },
                { "name": "Button 4", "pad": "north" },
                { "name": "Button 5", "pad": "l1" },
                { "name": "Button 6", "pad": "r1" },
                { "name": "Coin", "pad": "select" },
                { "name": "Start", "pad": "start" }
            ],
            "settings": [
                {
                    "id": "aspect",
                    "name": "Aspect",
                    "owner": "app",
                    "kind": "choice",
                    "choices": ["4:3", "Console", "Stretch", "16:9"],
                    "default": "4:3",
                    "value": "4:3",
                    "at_reset": false
                },
                {
                    "id": "volume",
                    "name": "Volume",
                    "owner": "app",
                    "kind": "range",
                    "min": 0,
                    "max": 100,
                    "step": 5,
                    "unit": "%",
                    "default": 100,
                    "value": 100,
                    "at_reset": false
                },
                {
                    "id": "free_play",
                    "name": "Free Play",
                    "owner": "core",
                    "kind": "toggle",
                    "default": false,
                    "value": false,
                    "at_reset": true
                }
            ]
        })
        .to_string()
    }

    #[test]
    fn cabemu_touch_and_mini_menu_roundtrip() {
        let hello = sample_cabemu_hello();
        let game = json!({ "title": "OutRun", "id": "outrun" }).to_string();
        let settings = "{}".to_string();
        // SAFETY: slices point to valid Rust strings for the duration of the call.
        let rc = unsafe {
            ui_open_game(
                hello.as_ptr(),
                hello.len(),
                game.as_ptr(),
                game.len(),
                settings.as_ptr(),
                settings.len(),
            )
        };
        assert_eq!(rc, 0);

        // Switch cabemu dynamically to "drive" controller layout and enable touch controls.
        let info = json!({ "controller": "drive", "square": 1.333 }).to_string();
        // SAFETY: slice points to valid JSON string.
        assert_eq!(unsafe { ui_set_info(info.as_ptr(), info.len()) }, 1);

        let mode = "on";
        // SAFETY: slices point to valid strings.
        unsafe { ui_set_touch_prefs(mode.as_ptr(), mode.len(), 0.8, 1.0, std::ptr::null(), 0) };

        let len = ui_touch_overlay_update(800, 600, 4.0 / 3.0, 4.0 / 3.0, 0, 1);
        assert!(len > 0);
        // SAFETY: out_buf holds `len` bytes of valid JSON from `ui_touch_overlay_update`.
        let overlay: Value = serde_json::from_slice(unsafe {
            std::slice::from_raw_parts(ui_out_ptr(), ui_out_len())
        })
        .unwrap();
        assert_eq!(overlay["visible"], true);
        assert_eq!(overlay["full"], true);

        // Portrait placement bumps the game screen toward the top to leave room for controls.
        let place_len = ui_place_game(780, 1688, 256, 240, 4.0 / 3.0, 4.0 / 3.0, 0);
        assert!(place_len > 0);
        // SAFETY: out_buf holds valid JSON from `ui_place_game`.
        let placed: [i32; 4] = serde_json::from_slice(unsafe {
            std::slice::from_raw_parts(ui_out_ptr(), ui_out_len())
        })
        .unwrap();
        assert!(placed[1] < 60, "expected portrait screen near top, got y={}", placed[1]);

        // Open mini-frontend pause menu in portrait touch mode and render a frame.
        ui_set_metrics(780, 1688, 2.0, 1, 1);
        ui_menu_open(1);
        assert_eq!(ui_menu_changed(), 1);
        let ptr = ui_menu_render(780, 1688);
        assert!(!ptr.is_null());
        assert_eq!(ui_menu_changed(), 0);

        // Tapping the header bar (away from Close button) must NOT close the menu.
        assert_eq!(ui_menu_point(220.0, 60.0, 1), 0);

        // Trigger Screenshot in desktop layout (row 1 = Screenshot) and verify only ONE action.
        ui_set_metrics(960, 600, 1.0, 0, 1);
        ui_menu_open(1);
        let _ = ui_menu_render(960, 600);
        assert_eq!(ui_menu_press(1), 0); // Down -> Screenshot
        assert_eq!(ui_menu_press(4), 0); // South -> activate Screenshot
        let act_len = ui_take_actions();
        assert!(act_len > 0);
        // SAFETY: out_buf holds valid JSON from `ui_take_actions`.
        let acts: Vec<Value> = serde_json::from_slice(unsafe {
            std::slice::from_raw_parts(ui_out_ptr(), ui_out_len())
        })
        .unwrap();
        let shots = acts.iter().filter(|a| a["action"] == "screenshot").count();
        assert_eq!(shots, 1, "expected exactly 1 screenshot action, got {acts:?}");

        // Touch kinetic scroll down, release, and tick cleanly.
        ui_set_metrics(780, 1688, 2.0, 1, 1);
        ui_menu_open(1);
        let _ = ui_menu_render(780, 1688);
        ui_menu_touch_down();
        assert_eq!(ui_menu_scroll(120.0), 0);
        ui_menu_scroll_end();
        let _ = ui_menu_tick(16.0);
        assert!(!ui_menu_render(780, 1688).is_null());

        // Navigate and verify clean Resume.
        assert_eq!(ui_menu_press(12), 1); // Start = Resume
        ui_close_game();
    }
}
