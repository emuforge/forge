//! Which keys and gamepad buttons are which of the console's, and the file that says so.
//!
//! A gamepad's buttons have names by position, as in emuforge's button mapping. There is one
//! mapping for all games and gamepads until all of that is there.

use forge_menu::Control;
use gilrs::{Axis, Button as PadButton, Gamepad};
use winit::keyboard::KeyCode;

use crate::basics::standard_keys;

/// A button of the console's controller. Its bit is its place in the list.
#[derive(Clone, Copy, Debug)]
pub struct Button {
    /// Its name, in lower case, for the file and the menu.
    pub name: &'static str,
    /// Which one it is on the standard pad, by position. Its keys are that one's.
    pub pad: &'static str,
}

/// The directions, and which way the left stick goes for them.
const DIRECTIONS: [&str; 4] = ["up", "down", "left", "right"];

const PAD: [(&str, PadButton); 17] = [
    ("south", PadButton::South),
    ("east", PadButton::East),
    ("west", PadButton::West),
    ("north", PadButton::North),
    ("up", PadButton::DPadUp),
    ("down", PadButton::DPadDown),
    ("left", PadButton::DPadLeft),
    ("right", PadButton::DPadRight),
    ("l1", PadButton::LeftTrigger),
    ("r1", PadButton::RightTrigger),
    ("l2", PadButton::LeftTrigger2),
    ("r2", PadButton::RightTrigger2),
    ("l3", PadButton::LeftThumb),
    ("r3", PadButton::RightThumb),
    ("start", PadButton::Start),
    ("select", PadButton::Select),
    ("none", PadButton::Unknown),
];

macro_rules! keys {
    ($($key:ident)*) => { [$((stringify!($key), KeyCode::$key)),*] };
}
/// The keys that can be chosen, by position. The app's own are not here.
const KEYS: &[(&str, KeyCode)] = &keys!(
    KeyA KeyB KeyC KeyD KeyE KeyF KeyG KeyH KeyI KeyJ KeyK KeyL KeyM KeyN KeyO KeyP KeyQ KeyR KeyS
    KeyT KeyU KeyV KeyW KeyX KeyY KeyZ Digit0 Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7
    Digit8 Digit9 ArrowUp ArrowDown ArrowLeft ArrowRight Enter Backspace Space ShiftLeft ShiftRight
    ControlLeft ControlRight AltRight Comma Period Slash Semicolon Quote BracketLeft BracketRight
    Minus Equal Numpad0 Numpad1 Numpad2 Numpad3 Numpad4 Numpad5 Numpad6 Numpad7 Numpad8 Numpad9
    NumpadEnter NumpadAdd NumpadDecimal Backquote Backslash Insert Delete Home End PageUp PageDown
    AltLeft
);

/// How far a stick has to be moved to count as a direction.
const STICK: f32 = 0.5;

/// What each of the console's buttons is.
#[derive(Clone, Debug)]
pub struct Controls {
    buttons: &'static [Button],
    emulator: &'static str,
    pad: Vec<Vec<PadButton>>,
    keys: Vec<Vec<KeyCode>>,
}

impl Controls {
    /// The defaults, which go by position.
    pub fn new(emulator: &'static str, buttons: &'static [Button]) -> Self {
        assert!(buttons.len() <= 16, "the buttons that are held are 16 bits");
        let pad = |button: &Button| {
            PAD.iter().filter(|(name, _)| *name == button.pad).map(|(_, pad)| *pad).collect()
        };
        let keys = |button: &Button| {
            let mut keys = standard_keys(button.pad);
            if DIRECTIONS.contains(&button.pad) {
                keys.extend(standard_keys(&format!("left_{}", button.pad)));
            }
            keys
        };
        let (pad, keys) = (buttons.iter().map(pad).collect(), buttons.iter().map(keys).collect());
        Self { buttons, emulator, pad, keys }
    }

    /// Changes what a controls file names, and nothing else.
    ///
    /// # Errors
    /// Which line is wrong, and why.
    pub fn read(mut self, text: &str) -> Result<Self, String> {
        for (i, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            let wrong = |what: &str| format!("line {}: {what}", i + 1);
            let (name, values) = line.split_once('=').ok_or(wrong("there is no ="))?;
            let (kind, name) =
                name.trim().split_once(' ').ok_or(wrong("pad or key comes first"))?;
            let button = self.buttons.iter().position(|b| b.name == name.trim());
            let button = button.ok_or(wrong("the console does not have that button"))?;
            let values = values.split_whitespace();
            match kind {
                "pad" => self.pad[button] = find(&PAD, values).map_err(|v| wrong(&v))?,
                "key" => self.keys[button] = find(KEYS, values).map_err(|v| wrong(&v))?,
                _ => return Err(wrong("pad or key comes first")),
            }
        }
        Ok(self)
    }

    /// The controls as a file that explains itself.
    pub fn write(&self) -> String {
        let mut text = format!(
            "\
# {}'s controls, version 1. A button can have several, with spaces between them.
# The menu changes this file. Delete it to get the defaults back.
#
# Gamepad buttons, by where they are: south (Xbox A, PlayStation cross), east, west, north, up,
# down, left, right, l1, r1, l2, r2, l3, r3, start, select, or none.
# The left stick is always the D-pad too.
",
            self.emulator
        );
        for (button, pad) in self.buttons.iter().zip(&self.pad) {
            let names = if pad.is_empty() { "none".into() } else { names(&PAD, pad) };
            text += &format!("pad {} = {names}\n", button.name);
        }
        text += "\
#
# Keys, by where they are on a US keyboard: KeyA, Digit1, ArrowUp, Enter, Space, ShiftLeft,
# Numpad1 and so on. They are the first player's.
";
        for (button, keys) in self.buttons.iter().zip(&self.keys) {
            text += &format!("key {} = {}\n", button.name, names(KEYS, keys));
        }
        text
    }

    /// What the menu shows.
    pub fn shown(&self) -> Vec<Control> {
        let shown = |i: usize| Control {
            name: self.buttons[i].name[..1].to_uppercase() + &self.buttons[i].name[1..],
            is: [names(&PAD, &self.pad[i]), names(KEYS, &self.keys[i])],
        };
        (0..self.buttons.len()).map(shown).collect()
    }

    /// Makes a gamepad's button this one of the console's, if it can be chosen.
    pub fn set_pad(&mut self, button: usize, to: PadButton) -> bool {
        let known = to != PadButton::Unknown && PAD.iter().any(|(_, b)| *b == to);
        known && replace(&mut self.pad, button, to)
    }

    /// Makes a key this one of the console's buttons, if it can be chosen.
    pub fn set_key(&mut self, button: usize, to: KeyCode) -> bool {
        KEYS.iter().any(|(_, k)| *k == to) && replace(&mut self.keys, button, to)
    }

    /// The console's buttons that this key is.
    pub fn key(&self, key: KeyCode) -> u16 {
        self.bits(|i| self.keys[i].contains(&key))
    }

    /// The console's buttons that are held on a gamepad.
    pub fn gamepad(&self, pad: &Gamepad<'_>) -> u16 {
        self.held(|b| pad.is_pressed(b), (pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)))
    }

    fn held(&self, pressed: impl Fn(PadButton) -> bool, (x, y): (f32, f32)) -> u16 {
        let stick = [y > STICK, y < -STICK, x < -STICK, x > STICK];
        self.bits(|i| {
            self.pad[i].iter().any(|&b| b != PadButton::Unknown && pressed(b))
                || DIRECTIONS.iter().zip(stick).any(|(d, held)| held && *d == self.buttons[i].pad)
        })
    }

    fn bits(&self, on: impl Fn(usize) -> bool) -> u16 {
        (0..self.buttons.len()).fold(0, |all, i| all | u16::from(on(i)) << i)
    }
}

/// Which of the keys with these names are held, with the first one in bit 0.
///
/// # Panics
/// When there is no such key, or there are more than 128, as they are written in the emulator.
pub fn held_keys(names: &[&str], held: &[KeyCode]) -> u128 {
    assert!(names.len() <= 128, "the keys that are held are 128 bits");
    names.iter().enumerate().fold(0, |all, (i, name)| {
        let key = KEYS.iter().find(|(known, _)| known == name);
        let (_, key) = key.unwrap_or_else(|| panic!("there is no key {name}"));
        all | u128::from(held.contains(key)) << i
    })
}

/// Gives a button something new. What else had it gets what this one had, if it would have
/// nothing left, so that every button can still be pressed.
fn replace<T: Copy + PartialEq>(all: &mut [Vec<T>], button: usize, to: T) -> bool {
    let old = std::mem::replace(&mut all[button], vec![to]);
    for (i, other) in all.iter_mut().enumerate() {
        if i != button && other.contains(&to) {
            other.retain(|b| *b != to);
            if other.is_empty() {
                other.clone_from(&old);
                other.retain(|b| *b != to);
            }
        }
    }
    true
}

fn names<T: PartialEq>(all: &[(&str, T)], values: &[T]) -> String {
    let name = |v: &T| all.iter().find(|(_, known)| known == v).map(|(name, _)| *name);
    values.iter().filter_map(name).collect::<Vec<_>>().join(" ")
}

fn find<'a, T: Copy>(
    all: &[(&str, T)],
    mut names: impl Iterator<Item = &'a str>,
) -> Result<Vec<T>, String> {
    names.try_fold(Vec::new(), |mut found, name| {
        let value = all.iter().find(|(n, _)| n.eq_ignore_ascii_case(name));
        found.push(value.ok_or(format!("{name} is not known"))?.1);
        Ok(found)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUTTONS: [Button; 6] = [
        Button { name: "a", pad: "east" },
        Button { name: "b", pad: "south" },
        Button { name: "start", pad: "start" },
        Button { name: "fire", pad: "l1" },
        Button { name: "down", pad: "down" },
        Button { name: "right", pad: "right" },
    ];

    fn controls() -> Controls {
        Controls::new("testemu", &BUTTONS)
    }

    /// What the parts of two are, as text.
    fn same(one: &Controls, two: &Controls) -> bool {
        (&one.pad, &one.keys) == (&two.pad, &two.keys)
    }

    #[test]
    fn every_button_can_be_reached_by_default_on_a_gamepad_and_the_keyboard() {
        let controls = controls();
        assert!(controls.pad.iter().all(|pad| pad.len() == 1));
        assert!(controls.keys.iter().all(|keys| !keys.is_empty()));
        assert_eq!(controls.held(|b| b == PadButton::South, (0.0, 0.0)), 2);
        assert_eq!(controls.held(|_| false, (1.0, -1.0)), 0x30, "down and right, with the stick");
    }

    #[test]
    fn the_default_keys_are_the_standard_keyboard_s() {
        let controls = controls();
        for (key, bit) in [
            (KeyCode::KeyX, 0x01),
            (KeyCode::KeyZ, 0x02),
            (KeyCode::NumpadEnter, 0x04),
            (KeyCode::Digit1, 0x08),
            (KeyCode::ArrowDown, 0x10),
            (KeyCode::KeyD, 0x20),
        ] {
            assert_eq!(controls.key(key), bit, "{key:?}");
        }
    }

    #[test]
    fn a_file_changes_only_what_it_names() {
        let text = "pad a = south west # two\nkey start=Space\npad b = none";
        let controls = controls().read(text).unwrap();
        assert_eq!(controls.held(|b| b == PadButton::West, (0.0, 0.0)), 1);
        assert_eq!(controls.held(|b| b == PadButton::East, (0.0, 0.0)), 0);
        assert_eq!((controls.key(KeyCode::Space), controls.key(KeyCode::Enter)), (4, 0));
        assert_eq!(controls.key(KeyCode::ArrowDown), 0x10);
    }

    #[test]
    fn controls_are_the_same_after_they_are_written_and_read() {
        let mut changed = controls();
        assert!(changed.set_pad(0, PadButton::West) && changed.set_key(2, KeyCode::Space));
        assert!(!same(&changed, &controls()));
        assert!(same(&controls().read(&changed.write()).unwrap(), &changed));
        assert_eq!(changed.shown()[0].is, ["west", "KeyX"]);
        assert_eq!(changed.shown()[3].name, "Fire");
    }

    #[test]
    fn two_buttons_that_trade_places_can_both_still_be_pressed() {
        let mut controls = controls();
        assert!(controls.set_pad(0, PadButton::South));
        assert_eq!(controls.pad[..2], [vec![PadButton::South], vec![PadButton::East]]);
        assert!(controls.set_key(0, KeyCode::Enter), "start still has the other Enter");
        assert_eq!(controls.keys[2], [KeyCode::NumpadEnter]);
        assert!(!controls.set_key(0, KeyCode::F1) && !controls.set_pad(0, PadButton::Mode));
    }

    #[test]
    fn a_mistake_says_which_line_it_is_on() {
        for text in ["\npad c = east", "\npad a = easst", "\npad a", "\nmouse a = east"] {
            assert!(controls().read(text).unwrap_err().starts_with("line 2"), "{text}");
        }
    }

    #[test]
    fn more_keys_are_bits_in_the_order_of_their_names() {
        let names = ["Digit7", "KeyU", "Semicolon"];
        assert_eq!(held_keys(&names, &[]), 0);
        assert_eq!(held_keys(&names, &[KeyCode::Semicolon, KeyCode::Digit7, KeyCode::KeyA]), 0b101);
        let many = [["Digit7"; 71].as_slice(), &["KeyU"]].concat();
        assert_eq!(held_keys(&many, &[KeyCode::KeyU]), 1 << 71, "as many as a keyboard has");
    }

    #[test]
    #[should_panic(expected = "there is no key F1")]
    fn a_key_that_is_the_apps_cannot_be_one_of_them() {
        held_keys(&["F1"], &[]);
    }
}
