//! **The control messages:** everything that can be done with a running game, by name, the same
//! on every way in. The harness's `guides/frontends.md` has them as a specification.
//!
//! - A host that runs a [`Session`] implements [`Control`], which has the calls as Rust: the
//!   standalone app, a front end's game, and the C API's.
//! - [`answer`] turns one call as JSON into the same call of a [`Control`], and its answer into
//!   JSON. [`respond`] does that for a line.
//! - The `--core` program reads its calls from standard input, and `--control` from a Unix
//!   socket ([`Server`]).
//!
//! Each message is one JSON object on one line. A call is `{"id": 7, "call": "save_state",
//! "slot": 3}`, its answer `{"id": 7, "ok": {...}}` or `{"id": 7, "error": {"code": "empty_slot",
//! "text": "..."}}`, and an event `{"event": "state_saved", "slot": 3}`.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use forge_menu::{SLOTS, Values};
use serde_json::{Map, Value, json};

use crate::session::{Owner, ResetHow, Session, SettingNow};
use crate::standalone::{Core, Emulator, Opens};

#[cfg(not(target_family = "wasm"))]
mod server;
#[cfg(not(target_family = "wasm"))]
pub use server::Server;

/// The version of the messages.
pub const INTERFACE: &str = "0.1";

/// Every call that a running game answers, in the order that `hello` gives them. `--core` has
/// `load` and `unload` too.
pub const CALLS: [&str; 21] = [
    "hello",
    "info",
    "settings",
    "set",
    "controls",
    "default_controls",
    "input",
    "press",
    "slots",
    "save_state",
    "load_state",
    "paths",
    "pause",
    "resume",
    "reset",
    "insert_disc",
    "screenshot",
    "memory",
    "read_memory",
    "write_memory",
    "quit",
];

/// Every event.
pub const EVENTS: [&str; 10] = [
    "hello",
    "game_started",
    "state_saved",
    "state_loaded",
    "setting_changed",
    "paused",
    "resumed",
    "reset",
    "stopped",
    "game_ended",
];

/// The most bytes that one `read_memory` gives.
pub const MOST_MEMORY: u64 = 1 << 20;

/// What kind of error it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// Not JSON, no such call, or an argument is missing or wrong.
    BadRequest,
    /// No game runs.
    NoGame,
    /// The game stopped with an error.
    Stopped,
    /// The slot has no state.
    EmptySlot,
    /// This core or host cannot do it.
    NotSupported,
    /// It was tried and did not work.
    Failed,
}

impl Code {
    /// Its name in a message.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::NoGame => "no_game",
            Self::Stopped => "stopped",
            Self::EmptySlot => "empty_slot",
            Self::NotSupported => "not_supported",
            Self::Failed => "failed",
        }
    }
}

/// An error, with words for a player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// What kind it is.
    pub code: Code,
    /// What went wrong.
    pub text: String,
}

impl Error {
    /// An error of this kind.
    pub fn new(code: Code, text: impl Into<String>) -> Self {
        Self { code, text: text.into() }
    }

    fn bad(text: impl Into<String>) -> Self {
        Self::new(Code::BadRequest, text)
    }

    fn failed(text: impl Into<String>) -> Self {
        Self::new(Code::Failed, text)
    }
}

/// Where a state is: a slot, or a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A slot, from 0 to 9.
    Slot(usize),
    /// A file, whole.
    Path(PathBuf),
}

impl Target {
    fn json(&self) -> (&'static str, Value) {
        match self {
            Self::Slot(slot) => ("slot", json!(slot)),
            Self::Path(path) => ("path", json!(path.to_string_lossy())),
        }
    }
}

/// What happened, which every connection is told.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A game started.
    GameStarted {
        /// Its name.
        title: String,
        /// Its id.
        id: String,
    },
    /// A state was saved.
    StateSaved(Target),
    /// A state was loaded.
    StateLoaded(Target),
    /// A setting changed, and whether it waits for a reset.
    SettingChanged(SettingNow, bool),
    /// The game is held: by a call, a menu, or an error.
    Paused,
    /// It goes on.
    Resumed,
    /// It was reset.
    Reset(ResetHow),
    /// It stopped with an error.
    Stopped(String),
    /// The game ended.
    GameEnded,
}

impl Event {
    /// The event as a message.
    #[must_use]
    pub fn json(&self) -> Value {
        let mut message = Map::new();
        let name = match self {
            Self::GameStarted { title, id } => {
                message.insert("title".into(), json!(title));
                message.insert("id".into(), json!(id));
                "game_started"
            }
            Self::StateSaved(to) | Self::StateLoaded(to) => {
                let (key, value) = to.json();
                message.insert(key.into(), value);
                if matches!(self, Self::StateSaved(_)) { "state_saved" } else { "state_loaded" }
            }
            Self::SettingChanged(setting, waits) => {
                message.insert("setting".into(), json!(setting.id));
                message.insert("value".into(), shown(setting.values, setting.value));
                message.insert("waits".into(), json!(waits));
                "setting_changed"
            }
            Self::Paused => "paused",
            Self::Resumed => "resumed",
            Self::Reset(how) => {
                message.insert("how".into(), json!(reset_name(*how)));
                "reset"
            }
            Self::Stopped(why) => {
                message.insert("why".into(), json!(why));
                "stopped"
            }
            Self::GameEnded => "game_ended",
        };
        let mut all = Map::new();
        all.insert("event".into(), json!(name));
        all.extend(message);
        Value::Object(all)
    }
}

fn reset_name(how: ResetHow) -> &'static str {
    match how {
        ResetHow::Button => "button",
        ResetHow::Power => "power",
    }
}

/// When synthetic controller input from an `input` or `press` call is automatically released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputRelease {
    /// Hold until the next `input` or `press` call for this player.
    Hold,
    /// Release after this many frames.
    Frames(u64),
    /// Release after this many milliseconds.
    Millis(u64),
}

/// Default hold duration in milliseconds for `press` when neither `frames` nor `ms` is given.
/// Long enough (~6 frames at 60 Hz) that both stepped and live (`Pace::Own`) cores reliably
/// observe the press.
const DEFAULT_PRESS_MS: u64 = 100;

/// What a host can do itself that a menu else does with files on the disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Itself {
    /// Keeps a picture of the game.
    Screenshot,
    /// Keeps the game's save now.
    KeepSave,
    /// Gives the player the game's save as a file.
    ExportSave,
    /// Opens an address in the browser.
    Open(String),
}

/// **What a host does with a session:** every call of the messages, in Rust. The standalone app
/// and a front end's game implement it with their window, sound and gamepads, and the C API
/// without them. A front end's own menu over a game uses it too
/// ([`crate::shell::GameMenu`]), so that the menu can do nothing that a program cannot.
pub trait Control {
    /// The game.
    fn session(&self) -> &Session;

    /// The game, to change.
    fn session_mut(&mut self) -> &mut Session;

    /// Whether the host has the app's settings (a window, sound and gamepads). Through the C
    /// API, it has not, and only the core's own are shown.
    fn has_app_settings(&self) -> bool;

    /// Whether the game is held now: by a call, a menu or an error.
    fn paused(&self) -> bool;

    /// How many frames were shown.
    fn frame(&self) -> u64;

    /// The slot that the player chose, for the keys that save and load.
    fn slot(&self) -> usize;

    /// Holds the game, or lets it go on.
    fn pause(&mut self, paused: bool);

    /// Changes a setting, by its place in [`Session::settings`], and uses it.
    fn set(&mut self, setting: usize, value: i32);

    /// Saves the state.
    ///
    /// # Errors
    /// Why it was not saved, in words for the player.
    fn save_state(&mut self, to: &Target) -> Result<(), String>;

    /// Goes on from a state, and says whether the game's saves differ from those from before.
    ///
    /// # Errors
    /// Why it was not loaded, in words for the player. Nothing changed then.
    fn load_state(&mut self, from: &Target) -> Result<bool, String>;

    /// Resets the game: with the console's button where it has one, unless `hard`, or else by
    /// turning it off and on.
    ///
    /// # Errors
    /// It could not be turned on again.
    fn reset(&mut self, hard: bool) -> Result<ResetHow, String>;

    /// Puts every control back to its default.
    fn default_controls(&mut self) {
        self.session_mut().default_controls();
    }

    /// Applies synthetic controller input for `player` (`0..PLAYERS`), optionally releasing it
    /// automatically after `release`. Hosts that step controller input directly (such as the C
    /// API) return `Code::NotSupported`.
    ///
    /// # Errors
    /// The host does not accept synthetic control-channel input, or `player` is out of range.
    fn set_input(
        &mut self,
        _player: usize,
        _input: crate::standalone::Input,
        _release: InputRelease,
    ) -> Result<(), Error> {
        Err(Error::new(Code::NotSupported, "this host steps controller input directly"))
    }

    /// Re-reads `controls.txt` from disk and applies updated mappings live.
    fn reload_controls(&mut self) {
        self.session_mut().reload_controls();
    }

    /// Applies `controls.txt`-formatted button mappings live without writing `controls.txt`.
    fn set_controls_text(&mut self, text: &str) {
        self.session_mut().set_controls_text(text);
    }

    /// Updates the live mobile touch controller layout for this session without touching
    /// global per-system touch files.
    fn set_touch_layout(&mut self, layout: Option<crate::touch_controls::TouchLayout>) {
        #[cfg(not(target_family = "wasm"))]
        self.session_mut().set_touch_layout(layout);
        #[cfg(target_family = "wasm")]
        let _ = layout;
    }

    /// Deletes a savestate slot and its thumbnail.
    ///
    /// # Errors
    /// Why it could not be deleted.
    fn delete_slot(&mut self, slot: usize) -> Result<(), String> {
        #[cfg(not(target_family = "wasm"))]
        {
            self.session_mut().delete_slot(slot)
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = slot;
            Err("slots are not on disk here".into())
        }
    }

    /// Current battery/SRM save bytes for the running game, if it has battery save RAM.
    fn save_data(&self) -> Option<&[u8]> {
        self.session().battery()
    }

    /// Length in bytes of battery/SRM save RAM for the running game (`0` if none).
    fn save_data_len(&self) -> usize {
        self.save_data().map_or(0, <[u8]>::len)
    }

    /// Imports battery/SRM save bytes into the running game and persists them.
    ///
    /// # Errors
    /// The console rejected the save bytes.
    fn load_save_data(&mut self, data: &[u8]) -> Result<(), String> {
        self.session_mut().import_save_data(data)
    }

    /// Shows a short status toast (OSD) over the game when supported by the host.
    fn say(&mut self, _text: &str) {}

    /// The game's picture alone, as it is shown: its size, and four bytes for each dot.
    fn picture(&self) -> ((u32, u32), Vec<u8>);

    /// Where a screenshot goes when no path is given.
    fn screenshot_file(&self) -> PathBuf {
        let session = self.session();
        let name = format!("{}-{}-{:06}.png", session.emulator().name, session.short_id(), {
            self.frame()
        });
        session.paths().screenshots.join(name)
    }

    /// Whether the host does this itself, as a page does, and did so now.
    fn does_itself(&mut self, what: Itself) -> bool {
        let _ = what;
        false
    }

    /// Ends the game.
    fn quit(&mut self);
}

/// What `hello` answers: what the core is, its controller's buttons, its settings with their
/// defaults, and what can be asked of it. It needs no game.
#[must_use]
pub fn hello(emulator: &Emulator) -> Value {
    hello_with_files(emulator, emulator.files)
}

/// Like [`hello`], with the exact file extensions supported by `core` on this target (adding
/// `"chd"` for [`Opens::Discs`] cores and `"zip"` for archive support, and omitting `"cue"` on
/// WebAssembly where multi-file cue/bin directories are not opened from memory).
#[must_use]
pub fn hello_core(core: Core) -> Value {
    let mut files: Vec<&'static str> = core
        .emulator
        .files
        .iter()
        .copied()
        .filter(|ext| !(cfg!(target_family = "wasm") && ext.eq_ignore_ascii_case("cue")))
        .collect();
    let mut push = |ext: &'static str| {
        if !files.iter().any(|k| k.eq_ignore_ascii_case(ext)) {
            files.push(ext);
        }
    };
    if matches!(core.opens, Opens::Discs(_)) {
        if !cfg!(target_family = "wasm") {
            push("cue");
        }
        push("chd");
        if !cfg!(target_family = "wasm") {
            push("m3u");
        }
    }
    push("zip");
    hello_with_files(core.emulator, &files)
}

fn hello_with_files(emulator: &Emulator, files: &[&str]) -> Value {
    let defaults = crate::standalone::settings::defaults(emulator);
    let settings = crate::session::describe(emulator, &defaults, true);
    json!({
        "interface": INTERFACE,
        "emulator": {
            "name": emulator.name,
            "version": emulator.version,
            "commit": emulator.commit,
            "files": files,
        },
        "buttons": emulator.buttons.iter().map(|b| json!({"name": b.name, "pad": b.pad})).collect::<Vec<_>>(),
        "settings": settings.iter().map(setting_json).collect::<Vec<_>>(),
        "calls": CALLS,
        "events": EVENTS,
    })
}

/// A value as a player sees it: a toggle is `true` or `false`, a choice its name, and a range a
/// number.
#[must_use]
pub fn shown(values: Values, value: i32) -> Value {
    match values {
        Values::Toggle => json!(value != 0),
        Values::Choice(names) => json!(names.get(value as usize).copied().unwrap_or_default()),
        Values::Files(files) => json!(files.name(value).unwrap_or_default()),
        Values::Range(..) => json!(value),
    }
}

/// A value from a message, as [`shown`] has it, or `None` when it cannot be one.
#[must_use]
pub fn value_of(values: Values, given: &Value) -> Option<i32> {
    match (values, given) {
        (Values::Toggle, Value::Bool(on)) => Some(i32::from(*on)),
        (Values::Toggle, Value::Number(n)) => {
            n.as_i64().filter(|n| (0..=1).contains(n)).map(|n| n as i32)
        }
        (Values::Choice(_) | Values::Files(_), Value::String(name)) => {
            let names = values.names()?;
            names.iter().position(|n| n.eq_ignore_ascii_case(name)).map(|n| n as i32)
        }
        (Values::Choice(_) | Values::Files(_), Value::Number(n)) => {
            let names = values.names()?;
            n.as_u64().filter(|&n| (n as usize) < names.len()).map(|n| n as i32)
        }
        (Values::Range(first, last, step, _), Value::Number(n)) => {
            let n = i32::try_from(n.as_i64()?).ok()?;
            ((first..=last).contains(&n) && (n - first) % step.max(1) == 0).then_some(n)
        }
        _ => None,
    }
}

/// A setting as a message.
#[must_use]
pub fn setting_json(setting: &SettingNow) -> Value {
    let mut all = json!({
        "id": setting.id,
        "name": setting.name,
        "owner": match setting.owner { Owner::Core => "core", Owner::App => "app" },
        "default": shown(setting.values, setting.default),
        "value": shown(setting.values, setting.value),
        "at_reset": setting.at_reset,
    });
    let more = match setting.values {
        Values::Toggle => json!({"kind": "toggle"}),
        // A front end sees the player's files as more choices
        Values::Choice(_) | Values::Files(_) => {
            json!({"kind": "choice", "choices": setting.values.names()})
        }
        Values::Range(min, max, step, unit) => {
            json!({"kind": "range", "min": min, "max": max, "step": step, "unit": unit})
        }
    };
    if let (Value::Object(all), Value::Object(more)) = (&mut all, more) {
        all.extend(more);
    }
    all
}

/// The settings that a host shows: the core's own, and the app's when it has them.
pub fn settings_of(host: &dyn Control) -> Vec<SettingNow> {
    let app = host.has_app_settings();
    host.session().settings().into_iter().filter(|s| app || s.owner == Owner::Core).collect()
}

/// **Answers one call** with a host, or says what is wrong.
///
/// # Errors
/// The call cannot be done, with what kind of error it is and why.
pub fn answer(host: &mut dyn Control, call: &Map<String, Value>) -> Result<Value, Error> {
    let name = call.get("call").and_then(Value::as_str).ok_or(Error::bad("no \"call\""))?;
    let number = |key: &str| {
        call.get(key).and_then(Value::as_u64).ok_or_else(|| Error::bad(format!("no \"{key}\"")))
    };
    let text = |key: &str| call.get(key).and_then(Value::as_str);
    let stopped = |host: &dyn Control| match host.session().stopped() {
        Some(why) => Err(Error::new(Code::Stopped, why)),
        None => Ok(()),
    };
    Ok(match name {
        "hello" => hello(host.session().emulator()),
        "info" => {
            let session = host.session();
            json!({
                "game": {
                    "title": session.title(),
                    "id": session.id(),
                    "path": session.path().to_string_lossy(),
                },
                "hints": session.hints().into_iter().map(|(control, does)| json!({"control": control, "does": does})).collect::<Vec<_>>(),
                "paused": host.paused(),
                "stopped": session.stopped(),
                "frame": host.frame(),
                "frame_rate": session_rate(host),
                "square": host.session().console_ref().square(),
                "controller": host.session().console_ref().controller(),
                "slot": host.slot(),
                "axes": host.session().console_ref().axes().iter()
                    .map(|axis| json!({"names": axis.names, "pad": axis.pad, "keys": axis.keys}))
                    .collect::<Vec<_>>(),
                "changes_discs": host.session().changes_discs(),
                "discs": host.session().discs().iter().map(|d| d.to_string_lossy()).collect::<Vec<_>>(),
            })
        }
        "settings" => Value::Array(settings_of(host).iter().map(setting_json).collect()),
        "set" => {
            let id = text("setting").ok_or(Error::bad("no \"setting\""))?;
            let given = call.get("value").ok_or(Error::bad("no \"value\""))?;
            let settings = settings_of(host);
            let setting = settings
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| Error::bad(format!("there is no setting \"{id}\"")))?;
            let value = value_of(setting.values, given)
                .ok_or_else(|| Error::bad(format!("\"{id}\" cannot be {given}")))?;
            host.set(setting.index, value);
            let waits = setting.at_reset;
            json!({ "waits": waits })
        }
        "controls" => Value::Array(
            (host.session().controls().iter())
                .map(|c| json!({"name": c.name, "gamepad": c.is[0], "keyboard": c.is[1]}))
                .collect(),
        ),
        "default_controls" => {
            host.default_controls();
            json!({})
        }
        "input" | "press" => {
            stopped(host)?;
            let player = match call.get("player") {
                None => 0usize,
                Some(v) => {
                    let p = v.as_u64().ok_or_else(|| Error::bad("\"player\" must be an integer"))?
                        as usize;
                    if p >= crate::standalone::PLAYERS {
                        return Err(Error::bad(format!(
                            "players are 0 to {}",
                            crate::standalone::PLAYERS - 1
                        )));
                    }
                    p
                }
            };
            let emulator_buttons = host.session().emulator().buttons;
            let analog_buttons = host.session().analog();
            let console_axes = host.session().console_ref().axes();
            let mut input = crate::standalone::Input::default();
            let mut held_buttons: Vec<&str> = Vec::new();
            let mut held_axes = Map::new();

            let mut apply_button = |btn_name: &str| -> Result<(), Error> {
                if let Some(bit) =
                    emulator_buttons.iter().position(|b| b.name.eq_ignore_ascii_case(btn_name))
                {
                    input.buttons |= 1u32 << bit;
                    if let Some(pos) = analog_buttons.iter().position(|&b| b == bit)
                        && pos < input.pressure.len()
                    {
                        input.pressure[pos] = u8::MAX;
                    }
                    let canonical = emulator_buttons[bit].name;
                    if !held_buttons.contains(&canonical) {
                        held_buttons.push(canonical);
                    }
                    return Ok(());
                }
                for (axis_idx, axis) in console_axes.iter().enumerate() {
                    if axis_idx >= input.axes.len() {
                        break;
                    }
                    if axis.names[0].eq_ignore_ascii_case(btn_name) {
                        input.axes[axis_idx] = -i16::MAX;
                        held_axes.insert(axis.pad.to_owned(), json!(-1.0));
                        return Ok(());
                    }
                    if axis.names[1].eq_ignore_ascii_case(btn_name) {
                        input.axes[axis_idx] = i16::MAX;
                        held_axes.insert(axis.pad.to_owned(), json!(1.0));
                        return Ok(());
                    }
                }
                let mut valid: Vec<&str> = emulator_buttons.iter().map(|b| b.name).collect();
                for axis in console_axes {
                    valid.push(axis.names[0]);
                    valid.push(axis.names[1]);
                }
                Err(Error::bad(format!(
                    "unknown button \"{btn_name}\" (valid: {})",
                    valid.join(", ")
                )))
            };

            if let Some(single) = call.get("button") {
                let s = single.as_str().ok_or_else(|| Error::bad("\"button\" must be a string"))?;
                apply_button(s)?;
            }
            if let Some(list) = call.get("buttons") {
                let arr = list
                    .as_array()
                    .ok_or_else(|| Error::bad("\"buttons\" must be an array of strings"))?;
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or_else(|| Error::bad("\"buttons\" entries must be strings"))?;
                    apply_button(s)?;
                }
            }
            if let Some(axes_val) = call.get("axes") {
                let obj =
                    axes_val.as_object().ok_or_else(|| Error::bad("\"axes\" must be an object"))?;
                for (axis_name, raw_val) in obj {
                    let axis_idx = console_axes
                        .iter()
                        .position(|a| a.pad.eq_ignore_ascii_case(axis_name))
                        .ok_or_else(|| {
                            let valid: Vec<&str> = console_axes.iter().map(|a| a.pad).collect();
                            Error::bad(format!(
                                "unknown axis \"{axis_name}\" (valid: {})",
                                valid.join(", ")
                            ))
                        })?;
                    let v = raw_val
                        .as_f64()
                        .ok_or_else(|| {
                            Error::bad(format!("axis \"{axis_name}\" must be a number"))
                        })?
                        .clamp(-1.0, 1.0);
                    let scaled = (v * f64::from(i16::MAX)).round() as i16;
                    input.axes[axis_idx] = scaled.max(-i16::MAX);
                    held_axes.insert(console_axes[axis_idx].pad.to_owned(), json!(v));
                }
            }

            if name == "press" && held_buttons.is_empty() && held_axes.is_empty() {
                return Err(Error::bad("\"press\" requires \"button\", \"buttons\", or \"axes\""));
            }

            let frames_opt = call.get("frames");
            let ms_opt = call.get("ms");
            if frames_opt.is_some() && ms_opt.is_some() {
                return Err(Error::bad("give either \"frames\" or \"ms\", not both"));
            }
            let release = if let Some(v) = frames_opt {
                let n = v
                    .as_u64()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| Error::bad("\"frames\" must be a positive integer"))?;
                InputRelease::Frames(n)
            } else if let Some(v) = ms_opt {
                let ms = v
                    .as_u64()
                    .filter(|&ms| ms > 0)
                    .ok_or_else(|| Error::bad("\"ms\" must be a positive integer"))?;
                InputRelease::Millis(ms)
            } else if name == "press" {
                InputRelease::Millis(DEFAULT_PRESS_MS)
            } else {
                InputRelease::Hold
            };

            host.set_input(player, input, release)?;

            let mut out = Map::new();
            out.insert("player".into(), json!(player));
            out.insert("buttons".into(), json!(held_buttons));
            out.insert("axes".into(), Value::Object(held_axes));
            match release {
                InputRelease::Hold => {}
                InputRelease::Frames(n) => {
                    out.insert("frames".into(), json!(n));
                }
                InputRelease::Millis(ms) => {
                    out.insert("ms".into(), json!(ms));
                }
            }
            Value::Object(out)
        }
        "slots" => Value::Array(
            (host.session().slots().iter())
                .map(|slot| {
                    let saved = slot.saved.and_then(|at| at.duration_since(UNIX_EPOCH).ok());
                    json!({
                        "slot": slot.slot,
                        "used": slot.saved.is_some(),
                        "saved": saved.map(|at| at.as_secs()),
                        "state": slot.state.to_string_lossy(),
                        "picture": slot.picture.to_string_lossy(),
                    })
                })
                .collect(),
        ),
        "save_state" | "load_state" => {
            let target = match (call.get("slot"), text("path")) {
                (Some(_), _) => {
                    let slot = number("slot")? as usize;
                    if slot >= SLOTS {
                        return Err(Error::bad(format!("the slots are 0 to {}", SLOTS - 1)));
                    }
                    Target::Slot(slot)
                }
                (None, Some(path)) => Target::Path(path.into()),
                (None, None) => return Err(Error::bad("no \"slot\" or \"path\"")),
            };
            if name == "save_state" {
                stopped(host)?;
                host.save_state(&target).map_err(Error::failed)?;
                let (key, value) = target.json();
                json!({ key: value })
            } else {
                if let Target::Slot(slot) = target
                    && !host.session().is_used(slot)
                {
                    return Err(Error::new(Code::EmptySlot, format!("Slot {slot} is empty")));
                }
                let differs = host.load_state(&target).map_err(Error::failed)?;
                json!({ "saves_differ": differs })
            }
        }
        "paths" => {
            let paths = host.session().paths();
            let path = |path: &Path| json!(path.to_string_lossy());
            json!({
                "data": path(&paths.data),
                "save": paths.save.as_deref().map(path),
                "cards": paths.cards.iter().map(|p| path(p)).collect::<Vec<_>>(),
                "states": path(&paths.states),
                "screenshots": path(&paths.screenshots),
                "settings": paths.settings.as_deref().map(path),
            })
        }
        "pause" | "resume" => {
            host.pause(name == "pause");
            json!({ "paused": host.paused() })
        }
        "reset" => {
            let hard = call.get("hard").and_then(Value::as_bool).unwrap_or(false);
            let how = host.reset(hard).map_err(Error::failed)?;
            json!({ "how": reset_name(how) })
        }
        "insert_disc" => {
            let path = text("path").ok_or(Error::bad("no \"path\""))?;
            stopped(host)?;
            if !host.session().changes_discs() {
                return Err(Error::new(Code::NotSupported, "this core does not change discs"));
            }
            host.session_mut().insert_disc(std::path::Path::new(path)).map_err(Error::failed)?;
            json!({ "id": host.session().id(), "title": host.session().title(), "path": path })
        }
        "screenshot" => {
            #[cfg(not(target_family = "wasm"))]
            {
                let path = text("path").map_or_else(|| host.screenshot_file(), PathBuf::from);
                let (size, rgba) = host.picture();
                if size.0 == 0 || size.1 == 0 {
                    return Err(Error::failed("there is no picture yet"));
                }
                crate::files::write_png(&path, size, &rgba).map_err(Error::failed)?;
                json!({ "path": path.to_string_lossy() })
            }
            #[cfg(target_family = "wasm")]
            {
                return Err(Error::new(
                    Code::NotSupported,
                    "screenshots to files are not supported on WebAssembly",
                ));
            }
        }
        "memory" => Value::Array(
            (host.session().memory().iter())
                .map(|m| json!({"name": m.name, "size": m.size, "about": m.about}))
                .collect(),
        ),
        "read_memory" | "write_memory" => {
            let region = text("region").ok_or(Error::bad("no \"region\""))?;
            let address = number("address")?;
            if host.session().memory().is_empty() {
                return Err(Error::new(Code::NotSupported, "this core has no memory to read"));
            }
            if name == "read_memory" {
                let length = number("length")?;
                if length > MOST_MEMORY {
                    return Err(Error::bad(format!("at most {MOST_MEMORY} bytes at a time")));
                }
                let mut data = vec![0; length as usize];
                host.session_mut().read_memory(region, address, &mut data).map_err(Error::bad)?;
                json!({ "data": hex(&data) })
            } else {
                let data =
                    text("data").and_then(unhex).ok_or(Error::bad("no hexadecimal \"data\""))?;
                host.session_mut().write_memory(region, address, &data).map_err(Error::bad)?;
                json!({ "written": data.len() })
            }
        }
        "quit" => {
            host.quit();
            json!({})
        }
        "load" | "unload" => {
            return Err(Error::new(Code::NotSupported, format!("\"{name}\" is only for --core")));
        }
        other => return Err(Error::bad(format!("there is no call \"{other}\""))),
    })
}

fn session_rate(host: &mut dyn Control) -> f64 {
    host.session_mut().console().frame_rate()
}

/// **Answers one line:** parses it, gives the call to `answer`, and gives the answer as a line,
/// without its end.
pub fn respond(
    line: &str,
    answer: impl FnOnce(&Map<String, Value>) -> Result<Value, Error>,
) -> String {
    let (id, result) = match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(call)) => (call.get("id").cloned(), answer(&call)),
        Ok(_) => (None, Err(Error::bad("a call is a JSON object"))),
        Err(e) => (None, Err(Error::bad(format!("not JSON: {e}")))),
    };
    let mut message = Map::new();
    if let Some(id) = id {
        message.insert("id".into(), id);
    }
    match result {
        Ok(ok) => message.insert("ok".into(), ok),
        Err(e) => message.insert("error".into(), json!({"code": e.code.name(), "text": e.text})),
    };
    Value::Object(message).to_string()
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_what_a_player_sees_both_ways() {
        let choice = Values::Choice(&["Auto", "Europe"]);
        assert_eq!(shown(choice, 1), json!("Europe"));
        assert_eq!(value_of(choice, &json!("europe")), Some(1));
        assert_eq!(value_of(choice, &json!("Mars")), None);
        assert_eq!(shown(Values::Toggle, 1), json!(true));
        assert_eq!(value_of(Values::Toggle, &json!(false)), Some(0));
        let range = Values::Range(0, 100, 5, "%");
        assert_eq!(value_of(range, &json!(35)), Some(35));
        assert_eq!(value_of(range, &json!(36)), None, "between two steps");
        assert_eq!(value_of(range, &json!(105)), None);
    }

    #[test]
    fn a_line_that_is_not_a_call_is_a_bad_request_and_the_id_comes_back() {
        let answer = respond("{nope", |_| Ok(json!({})));
        assert!(answer.contains("\"code\":\"bad_request\""), "{answer}");
        let answer = respond(r#"{"id": "x", "call": "a"}"#, |_| Ok(json!({"b": 1})));
        assert_eq!(answer, r#"{"id":"x","ok":{"b":1}}"#);
    }

    #[test]
    fn memory_is_hexadecimal() {
        assert_eq!(hex(&[0, 0xab, 0x10]), "00ab10");
        assert_eq!(unhex("00AB10"), Some(vec![0, 0xab, 0x10]));
        assert_eq!(unhex("0"), None);
        assert_eq!(unhex("zz"), None);
    }

    #[test]
    fn events_have_their_names_and_what_they_say() {
        let saved = Event::StateSaved(Target::Slot(3)).json();
        assert_eq!(saved, json!({"event": "state_saved", "slot": 3}));
        let reset = Event::Reset(ResetHow::Power).json();
        assert_eq!(reset, json!({"event": "reset", "how": "power"}));
        for event in [Event::Paused, Event::GameEnded, Event::Stopped("x".into())] {
            let name = event.json()["event"].as_str().unwrap().to_owned();
            assert!(EVENTS.contains(&name.as_str()), "{name}");
        }
    }
}
