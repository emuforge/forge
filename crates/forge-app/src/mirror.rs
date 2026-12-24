//! **A session that stands for one elsewhere**, as a page has for the game that its worker runs: it
//! says what that game is, its settings and its slots, so that a menu made for a [`Session`] is the
//! same over it. What is asked of it, its host asks of the game
//! ([`crate::control::Control`]). It runs no frames.

use std::sync::{Mutex, PoisonError};

use forge_menu::Values;
use serde_json::{Value, json};

use crate::control::value_of;
use crate::session::{Owner, Session};
use crate::standalone::{
    ANALOG, Axis, Button, Console, Core, Emulator, Input, Opens, PLAYERS, Setting,
};

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

/// The sticks that a running game reads, from its `info` ([`crate::control::answer`]), or nothing from
/// a core that does not say.
#[must_use]
pub fn axes(info: &Value) -> Option<&'static [Axis]> {
    static KNOWN: Mutex<Vec<&'static [Axis]>> = Mutex::new(Vec::new());
    let axis = |of: &Value| {
        let name = |at: usize| of["names"][at].as_str().map(leak);
        let keys = of["keys"].as_i64().and_then(|keys| keys.try_into().ok()).unwrap_or(i16::MAX);
        Some(Axis { names: [name(0)?, name(1)?], pad: leak(of["pad"].as_str()?), keys })
    };
    let told = info["axes"].as_array()?;
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    let same = |axes: &&&'static [Axis]| {
        axes.len() == told.len()
            && axes.iter().zip(told).all(|(a, b)| {
                a.names[0] == b["names"][0] && a.names[1] == b["names"][1] && a.pad == b["pad"]
            })
    };
    if let Some(axes) = known.iter().find(same) {
        return Some(axes);
    }
    let axes: &'static [Axis] = Box::leak(told.iter().filter_map(axis).collect());
    known.push(axes);
    Some(axes)
}

/// The buttons of a running game that say how far they are pressed ([`Console::analog`]), from its
/// core's `hello` and its `info`.
#[must_use]
pub fn analog(hello: &Value, info: &Value) -> &'static [usize] {
    static KNOWN: Mutex<Vec<&'static [usize]>> = Mutex::new(Vec::new());
    let told = info["analog"].as_array().into_iter().flatten().filter_map(Value::as_u64);
    let buttons = hello["buttons"].as_array().map_or(0, Vec::len);
    let told = told.filter_map(|at| at.try_into().ok()).filter(|&at: &usize| at < buttons);
    let told: Vec<usize> = told.take(ANALOG).collect();
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(list) = known.iter().find(|list| **list == told) {
        return list;
    }
    let list: &'static [usize] = Box::leak(told.into_boxed_slice());
    known.push(list);
    list
}

fn names(list: &Value) -> &'static [&'static str] {
    let names = list.as_array().into_iter().flatten().filter_map(Value::as_str).map(leak);
    Box::leak(names.collect::<Vec<_>>().into_boxed_slice())
}

/// A setting from a message ([`crate::control::setting_json`]).
fn setting(of: &Value) -> Option<Setting> {
    let number = |name: &str, or: i64| of[name].as_i64().unwrap_or(or) as i32;
    let values = match of["kind"].as_str()? {
        "toggle" => Values::Toggle,
        "choice" => Values::Choice(names(&of["choices"])),
        "range" => {
            let unit = leak(of["unit"].as_str().unwrap_or_default());
            Values::Range(number("min", 0), number("max", 100), number("step", 1), unit)
        }
        _ => return None,
    };
    let id = of["id"].as_str()?;
    Some(Setting {
        name: leak(id),
        label: leak(of["name"].as_str().unwrap_or(id)),
        values,
        default: value_of(values, &of["default"]).unwrap_or_default(),
        at_reset: of["at_reset"].as_bool().unwrap_or_default(),
        on_controls: false,
        excludes: "",
        per_game: false,
    })
}

/// Whether a `hello` setting object describes the same static [`Setting`] as `existing`.
fn same_setting(existing: &Setting, of: &Value) -> bool {
    let number = |name: &str, or: i64| of[name].as_i64().unwrap_or(or) as i32;
    let Some(id) = of["id"].as_str() else {
        return false;
    };
    if existing.name != id
        || existing.label != of["name"].as_str().unwrap_or(id)
        || existing.at_reset != of["at_reset"].as_bool().unwrap_or_default()
    {
        return false;
    }
    let values_match = match (existing.values, of["kind"].as_str()) {
        (Values::Toggle, Some("toggle")) => true,
        (Values::Choice(existing_choices), Some("choice")) => {
            let incoming = of["choices"].as_array().into_iter().flatten().filter_map(Value::as_str);
            existing_choices.iter().copied().eq(incoming)
        }
        (Values::Range(min, max, step, unit), Some("range")) => {
            min == number("min", 0)
                && max == number("max", 100)
                && step == number("step", 1)
                && unit == of["unit"].as_str().unwrap_or_default()
        }
        _ => false,
    };
    values_match
        && existing.default == value_of(existing.values, &of["default"]).unwrap_or_default()
}

/// Whether `of` is a valid core setting entry that [`setting`] will parse.
fn is_core_setting(of: &Value) -> bool {
    of["owner"] == "core"
        && matches!(of["kind"].as_str(), Some("toggle" | "choice" | "range"))
        && of["id"].as_str().is_some()
}

/// Whether a cached [`Emulator`] matches every static field parsed from `hello`.
///
/// Two builds with the same `(name, version, commit)` can still expose different settings or
/// supported file extensions (for example a WASM build without native-only GPU/render-scale
/// settings vs a native build streamed from `emuserver`).
fn same_emulator(existing: &Emulator, hello: &Value, name: &str, version: &str) -> bool {
    let its = &hello["emulator"];
    if (existing.name, existing.version, existing.commit) != (name, version, its["commit"].as_str())
    {
        return false;
    }
    let settings = hello["settings"].as_array().map(Vec::as_slice).unwrap_or_default();
    let own_screen = settings.iter().any(|s| s["id"] == "aspect" && s["default"] == "Console");
    if existing.own_screen != own_screen {
        return false;
    }
    let files = its["files"].as_array().into_iter().flatten().filter_map(Value::as_str);
    if !existing.files.iter().copied().eq(files) {
        return false;
    }
    let buttons = hello["buttons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|of| Some((of["name"].as_str()?, of["pad"].as_str().unwrap_or("none"))));
    if !existing.buttons.iter().map(|b| (b.name, b.pad)).eq(buttons) {
        return false;
    }
    let core_settings = settings.iter().filter(|s| is_core_setting(s));
    let mut existing_iter = existing.settings.iter();
    for of in core_settings {
        let Some(cur) = existing_iter.next() else {
            return false;
        };
        if !same_setting(cur, of) {
            return false;
        }
    }
    existing_iter.next().is_none()
}

/// **The emulator that a core's `hello` is of.** It is made once for each distinct descriptor and
/// kept.
///
/// # Errors
/// It is no `hello`.
pub fn emulator(hello: &Value) -> Result<&'static Emulator, String> {
    static KNOWN: Mutex<Vec<&'static Emulator>> = Mutex::new(Vec::new());
    let its = &hello["emulator"];
    let text = |name: &str| its[name].as_str();
    let (name, version) = (text("name").ok_or("it has no name")?, text("version").unwrap_or("0"));
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(emulator) = known.iter().find(|e| same_emulator(e, hello, name, version)) {
        return Ok(emulator);
    }
    let all = |list: &Value| list.as_array().cloned().unwrap_or_default();
    let button = |of: Value| {
        let pad = of["pad"].as_str().unwrap_or("none");
        Some(Button { name: leak(of["name"].as_str()?), pad: leak(pad) })
    };
    let buttons: Vec<Button> = all(&hello["buttons"]).into_iter().filter_map(button).collect();
    let settings = all(&hello["settings"]).into_iter().filter(|s| s["owner"] == "core");
    let settings: Vec<Setting> = settings.filter_map(|s| setting(&s)).collect();
    let emulator: &'static Emulator = Box::leak(Box::new(Emulator {
        name: leak(name),
        version: leak(version),
        commit: text("commit").map(leak),
        files: names(&its["files"]),
        buttons: Box::leak(buttons.into_boxed_slice()),
        own_screen: (all(&hello["settings"]).iter())
            .any(|s| s["id"] == "aspect" && s["default"] == "Console"),
        settings: Box::leak(settings.into_boxed_slice()),
        help: "",
        load: |game, _| Ok(Box::new(Far::read(game)?)),
    }));
    known.push(emulator);
    Ok(emulator)
}

/// What is told of the game that runs elsewhere.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Game {
    /// Its id.
    pub id: String,
    /// Its name.
    pub title: String,
    /// How many frames it has in a second.
    pub frame_rate: f64,
    /// Whether another disc can be put in.
    pub changes_discs: bool,
}

/// **Opens the session that stands for a game**, with these values of its settings, by their ids.
///
/// # Errors
/// The `hello` is none.
pub fn open(hello: &Value, game: &Game, settings: &[(String, Value)]) -> Result<Session, String> {
    let emulator = emulator(hello)?;
    let told = json!({
        "id": game.id,
        "title": game.title,
        "frame_rate": game.frame_rate,
        "changes_discs": game.changes_discs,
    });
    let core = Core { emulator, opens: Opens::Files };
    let name = format!("game.{}", emulator.files.first().unwrap_or(&"bin"));
    let mut session = Session::open_bytes(core, told.to_string().as_bytes(), &name, &[])?;
    for now in session.settings() {
        let given = settings.iter().find(|(id, _)| id == now.id);
        // A slider of the app's, such as the volume, also stops between two steps.
        let values = match now.values {
            Values::Range(first, last, _, unit) if now.owner == Owner::App => {
                Values::Range(first, last, 1, unit)
            }
            values => values,
        };
        if let Some(value) = given.and_then(|(_, value)| value_of(values, value)) {
            session.set(now.index, value);
        }
    }
    Ok(session)
}

struct Far(Value);

impl Far {
    fn read(told: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(told).map(Self).map_err(|e| e.to_string())
    }
}

impl Console for Far {
    fn data(&self) -> Vec<u8> {
        self.0["id"].as_str().unwrap_or_default().into()
    }

    fn game_id(&self) -> Option<String> {
        self.0["id"].as_str().map(str::to_owned)
    }

    fn title(&self) -> Option<String> {
        self.0["title"].as_str().map(str::to_owned)
    }

    fn about(&self) -> (&'static str, String) {
        ("GAME", String::new())
    }

    fn step(&mut self, _input: &[Input; PLAYERS]) -> Result<(), String> {
        Err("the game runs elsewhere".into())
    }

    fn draw(&mut self, rgba: &mut Vec<u8>) -> Result<(u32, u32), String> {
        rgba.clear();
        rgba.resize(4, 0);
        Ok((1, 1))
    }

    fn save(&mut self) -> Result<Vec<u8>, String> {
        Err("the game runs elsewhere".into())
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
        self.0["frame_rate"].as_f64().unwrap_or(60.0)
    }

    fn set(&mut self, _setting: usize, _value: i32) {}

    fn changes_discs(&self) -> bool {
        self.0["changes_discs"].as_bool().unwrap_or_default()
    }

    fn insert_disc_at(&mut self, _path: &std::path::Path) -> Result<(), String> {
        Ok(())
    }

    fn load_state(&mut self, _state: &[u8]) -> Result<(), String> {
        Err("the game runs elsewhere".into())
    }

    fn battery(&self) -> Option<&[u8]> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_game_says_which_sticks_it_reads() {
        let stick = json!({"names": ["stick_left", "stick_right"], "pad": "left_x", "keys": 32767});
        let info = json!({ "axes": [stick] });
        let is = axes(&info).expect("it says so");
        assert_eq!((is.len(), is[0].names[1], is[0].pad), (1, "stick_right", "left_x"));
        assert!(std::ptr::eq(is, axes(&info).expect("it says so")), "the same ones are kept once");
        assert_eq!(axes(&json!({ "axes": [] })).map(<[Axis]>::len), Some(0), "it reads none");
        assert!(axes(&json!({})).is_none(), "an older core does not say");
    }

    #[test]
    fn a_running_game_says_which_buttons_it_reads_in_steps() {
        let hello = json!({"buttons": [{"name": "a"}, {"name": "gas"}]});
        let of = |list: Value| analog(&hello, &json!({ "analog": list }));
        assert_eq!(of(json!([1])), [1]);
        assert!(std::ptr::eq(of(json!([1])), of(json!([1]))), "the same ones are kept once");
        assert_eq!(of(json!([0, 2, -1, "a", 1])), [0, 1], "only its own buttons");
        assert!(analog(&hello, &json!({})).is_empty(), "an older core does not say");
    }

    #[test]
    fn it_says_what_the_game_elsewhere_says() {
        let hello = json!({
            "emulator": {"name": "faremu", "version": "1.2.3", "commit": null, "files": ["far"]},
            "buttons": [{"name": "a", "pad": "south"}],
            "settings": [
                {"id": "volume", "owner": "app", "kind": "range"},
                {"id": "palette", "name": "Palette", "owner": "core", "kind": "choice",
                 "choices": ["warm", "cold"], "default": "warm", "value": "warm"},
                {"id": "region", "name": "Region", "owner": "core", "kind": "toggle",
                 "default": true, "value": true, "at_reset": true},
            ],
        });
        let game = Game {
            id: "0123456789abcdef".into(),
            title: "Far Game".into(),
            frame_rate: 50.0,
            changes_discs: true,
        };
        let given = [("palette".to_owned(), json!("cold")), ("volume".to_owned(), json!(43))];
        let mut session = open(&hello, &game, &given).expect("a session");
        assert_eq!((session.id(), session.title()), ("0123456789abcdef", "Far Game"));
        assert_eq!(session.emulator().name, "faremu");
        assert_eq!(session.console().frame_rate(), 50.0);
        assert!(session.changes_discs());
        let value = |id: &str| {
            let all = session.settings();
            let found = all.iter().find(|s| s.id == id).expect("a setting");
            crate::control::shown(found.values, found.value)
        };
        assert_eq!(
            (value("palette"), value("volume"), value("region")),
            (json!("cold"), json!(43), json!(true))
        );
        let again = emulator(&hello).expect("an emulator");
        assert!(std::ptr::eq(again, session.emulator()), "it is made once");
    }

    #[test]
    fn wasm_and_native_hellos_with_same_version_do_not_collide() {
        let wasm_hello = json!({
            "emulator": {"name": "dualemu", "version": "0.1.2", "commit": "0.1.2", "files": ["chd"]},
            "buttons": [{"name": "cross", "pad": "south"}],
            "settings": [
                {"id": "region", "name": "Region", "owner": "core", "kind": "choice",
                 "choices": ["Auto", "NTSC"], "default": "Auto", "value": "Auto"},
            ],
        });
        let native_hello = json!({
            "emulator": {"name": "dualemu", "version": "0.1.2", "commit": "0.1.2", "files": ["cue", "chd"]},
            "buttons": [{"name": "cross", "pad": "south"}],
            "settings": [
                {"id": "render_scale", "name": "Render scale", "owner": "core", "kind": "choice",
                 "choices": ["1x", "2x", "4x"], "default": "1x", "value": "1x"},
                {"id": "region", "name": "Region", "owner": "core", "kind": "choice",
                 "choices": ["Auto", "NTSC"], "default": "Auto", "value": "Auto"},
            ],
        });

        let wasm = emulator(&wasm_hello).expect("wasm emulator");
        let native = emulator(&native_hello).expect("native emulator");
        assert!(!std::ptr::eq(wasm, native), "distinct setting sets must not alias");
        assert!(wasm.settings.iter().all(|s| s.name != "render_scale"));
        assert!(native.settings.iter().any(|s| s.name == "render_scale"));
        assert_eq!(wasm.files, &["chd"]);
        assert_eq!(native.files, &["cue", "chd"]);

        assert!(std::ptr::eq(wasm, emulator(&wasm_hello).expect("wasm cached")));
        assert!(std::ptr::eq(native, emulator(&native_hello).expect("native cached")));
    }
}
