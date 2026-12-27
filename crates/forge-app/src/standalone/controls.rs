//! Which keys and gamepad buttons are which of the console's, and the file that says so.
//!
//! A gamepad's buttons have names by position, as in emuforge's button mapping, and so do the
//! directions of its sticks (`left_up`, `right_left` and so on). There is one mapping for all
//! games and gamepads until all of that is there.
//!
//! The console's controls are its buttons, and then the two directions of each of its axes: the
//! one below zero first. Each can be any of a gamepad's buttons or a stick's directions, and keys.

use super::{ANALOG, AXES, Input};
use crate::names::{KeyCode, PadAxis, PadButton, PadRead, standard_keys};
use forge_menu::Control;

/// A button of the console's controller. Its bit is its place in the list.
#[derive(Clone, Copy, Debug)]
pub struct Button {
    /// Its name, in lower case, for the file and the menu.
    pub name: &'static str,
    /// Which one it is on the standard pad, by position. Its keys are that one's. It can be a
    /// direction of a stick too, such as `right_up`: then it is held while the stick is pushed
    /// more than half of the way.
    pub pad: &'static str,
}

/// An axis of the console's controller, such as a stick's x. Its value is in [`Input::axes`], in
/// the order of the console's list.
///
/// A value goes from -32767 to 32767, and up and right are above zero. **The console scales it
/// to what its own controller gives.** A gamepad's stick gives all of that range, with a round
/// dead zone in the middle, a button gives an end, and a key gives [`Axis::keys`].
#[derive(Clone, Copy, Debug)]
pub struct Axis {
    /// Its two directions, for the file and the menu: the one below zero first, such as
    /// `["stick_left", "stick_right"]`. Each can be mapped again like a button.
    pub names: [&'static str; 2],
    /// Which axis of the standard pad it is by default: `left_x`, `left_y`, `right_x` or
    /// `right_y`. Its keys are where the standard keyboard has that stick.
    pub pad: &'static str,
    /// How far a key moves it, in the same units as the axis: 32767 is all of the way. A
    /// console whose controller is seldom at its very end can choose less.
    pub keys: i16,
}

/// Where a control can come from on a gamepad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// One of its buttons. `Unknown` is none.
    Button(PadButton),
    /// A stick's axis, and whether it is the direction above zero.
    Stick(PadAxis, bool),
}

use Source::{Button as B, Stick as S};

const PAD: [(&str, Source); 25] = [
    ("south", B(PadButton::South)),
    ("east", B(PadButton::East)),
    ("west", B(PadButton::West)),
    ("north", B(PadButton::North)),
    ("up", B(PadButton::DPadUp)),
    ("down", B(PadButton::DPadDown)),
    ("left", B(PadButton::DPadLeft)),
    ("right", B(PadButton::DPadRight)),
    ("l1", B(PadButton::LeftTrigger)),
    ("r1", B(PadButton::RightTrigger)),
    ("l2", B(PadButton::LeftTrigger2)),
    ("r2", B(PadButton::RightTrigger2)),
    ("l3", B(PadButton::LeftThumb)),
    ("r3", B(PadButton::RightThumb)),
    ("start", B(PadButton::Start)),
    ("select", B(PadButton::Select)),
    ("left_up", S(PadAxis::LeftStickY, true)),
    ("left_down", S(PadAxis::LeftStickY, false)),
    ("left_left", S(PadAxis::LeftStickX, false)),
    ("left_right", S(PadAxis::LeftStickX, true)),
    ("right_up", S(PadAxis::RightStickY, true)),
    ("right_down", S(PadAxis::RightStickY, false)),
    ("right_left", S(PadAxis::RightStickX, false)),
    ("right_right", S(PadAxis::RightStickX, true)),
    ("none", B(PadButton::Unknown)),
];

/// The standard pad's axes, and the names of their directions: the one below zero first.
const PAD_AXES: [(&str, [&str; 2]); 4] = [
    ("left_x", ["left_left", "left_right"]),
    ("left_y", ["left_down", "left_up"]),
    ("right_x", ["right_left", "right_right"]),
    ("right_y", ["right_down", "right_up"]),
];

/// The sticks' axes, in the order of [`Sticks`].
pub const STICK_AXES: [PadAxis; 4] =
    [PadAxis::LeftStickX, PadAxis::LeftStickY, PadAxis::RightStickX, PadAxis::RightStickY];

/// Where the left stick is the D-pad too, the directions that it is.
const DIRECTIONS: [&str; 4] = ["up", "down", "left", "right"];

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
    NumpadEnter NumpadAdd NumpadSubtract NumpadMultiply NumpadDivide NumpadDecimal Backquote Backslash Insert Delete Home End PageUp PageDown
    AltLeft
);

/// How far a stick has to be moved to be a button.
const STICK: f32 = 0.5;
/// How far a stick has to be moved to be chosen in the menu as a control.
pub const CHOOSE: f32 = 0.75;
/// The middle of a stick that is nothing, as a part of the whole way. It is round, so a stick
/// keeps its direction, and what is outside it is stretched to all of the way.
pub const DEAD_ZONE: f32 = 0.15;
/// The end of an axis.
const END: i16 = i16::MAX;

/// Where the two sticks of a gamepad are: left x and y, right x and y, from -1 to 1, with up
/// above zero.
pub type Sticks = [f32; 4];

/// A stick without its dead zone: the same direction, with the rest of the way stretched to all
/// of it. Beyond the edge it is at the edge.
pub fn without_dead_zone(x: f32, y: f32) -> (f32, f32) {
    without_dead_zone_and_range(x, y, DEAD_ZONE, 1.0)
}

/// A stick with configurable circular `deadzone` (0.0..0.9) and outer `range` scaling (0.5..1.5).
pub fn without_dead_zone_and_range(x: f32, y: f32, deadzone: f32, range: f32) -> (f32, f32) {
    let dz = deadzone.clamp(0.0, 0.9);
    let length = x.hypot(y);
    if length <= dz || !length.is_finite() {
        return (0.0, 0.0);
    }
    let scaled_len = ((length - dz) / (1.0 - dz) * range.clamp(0.5, 1.5)).min(1.0);
    let scale = scaled_len / length;
    (x * scale, y * scale)
}

/// What each of the console's controls is.
#[derive(Clone, Debug)]
pub struct Controls {
    buttons: &'static [Button],
    axes: &'static [Axis],
    emulator: &'static str,
    /// For each control: the buttons, and then two for each axis.
    pad: Vec<Vec<Source>>,
    keys: Vec<Vec<KeyCode>>,
    /// Whether the left stick is the D-pad too, as no axis is on it.
    stick_is_dpad: bool,
    /// Which of [`STICK_AXES`] something reads. The others are not read.
    read: [bool; 4],
    /// The buttons that say how far they are pressed, by their places ([`super::Console::analog`]).
    analog: &'static [usize],
    /// Analog stick inner deadzone (percentage 0..=50, default 15).
    deadzone_pct: u8,
    /// Analog stick outer range scaling (percentage 50..=150, default 100).
    range_pct: u8,
    /// Analog trigger digital actuation threshold (percentage 10..=95, default 50).
    trigger_pct: u8,
}

/// The keys of a machine that takes coins, which are MAME's where MAME has one for every player: 5 to
/// 8 for the coins and 1 to 4 for the starts. What else is on these keys goes to B and N, beside
/// the other buttons.
fn cabinet_keys(button: &str, keys: &mut Vec<KeyCode>) {
    let of_player = |name: &str, all: [KeyCode; 4]| {
        let player = match button.strip_prefix(name)? {
            "" => 1,
            number => number.parse().ok()?,
        };
        all.get(usize::checked_sub(player, 1)?).copied()
    };
    let coins = [KeyCode::Digit5, KeyCode::Digit6, KeyCode::Digit7, KeyCode::Digit8];
    let starts = [KeyCode::Digit1, KeyCode::Digit2, KeyCode::Digit3, KeyCode::Digit4];
    if let Some(key) = of_player("coin", coins).or_else(|| of_player("start", starts)) {
        keys.retain(|key| !matches!(key, KeyCode::Digit1 | KeyCode::Digit2));
        keys.insert(0, key);
        return;
    }
    for key in keys {
        match key {
            KeyCode::Digit1 => *key = KeyCode::KeyB,
            KeyCode::Digit2 => *key = KeyCode::KeyN,
            _ => {}
        }
    }
}

/// Gives each button that is nothing on a gamepad a key of its own: a keypad's number that number, and
/// the others the next free letter.
fn keys_for_all(buttons: &[Button], keys: &mut [Vec<KeyCode>]) {
    let numbers = [
        KeyCode::Digit0,
        KeyCode::Digit1,
        KeyCode::Digit2,
        KeyCode::Digit3,
        KeyCode::Digit4,
        KeyCode::Digit5,
        KeyCode::Digit6,
        KeyCode::Digit7,
        KeyCode::Digit8,
        KeyCode::Digit9,
    ];
    let letters =
        [KeyCode::KeyG, KeyCode::KeyT, KeyCode::KeyY, KeyCode::KeyU, KeyCode::KeyR, KeyCode::KeyM];
    for (i, button) in buttons.iter().enumerate() {
        if !keys[i].is_empty() {
            continue;
        }
        let number = button.name.parse::<usize>().ok().and_then(|n| numbers.get(n));
        let free = |key: &&KeyCode| !keys.iter().flatten().any(|taken| taken == *key);
        if let Some(&key) = number.into_iter().chain(&letters).find(free) {
            keys[i].push(key);
        }
    }
}

impl Controls {
    /// The defaults, which go by position.
    ///
    /// # Panics
    /// When there are more than 32 buttons or 4 axes, or a name on the standard pad is not
    /// known, as they are written in the emulator.
    pub fn new(emulator: &'static str, buttons: &'static [Button], axes: &'static [Axis]) -> Self {
        assert!(buttons.len() <= 32, "the buttons that are held are 32 bits");
        assert!(axes.len() <= AXES, "a controller has at most {AXES} axes");
        let stick_is_dpad = !axes.iter().any(|axis| axis.pad.starts_with("left_"));
        let mut names: Vec<&str> = buttons.iter().map(|button| button.pad).collect();
        for axis in axes {
            let known = PAD_AXES.iter().find(|(name, _)| *name == axis.pad);
            let (_, halves) = known.unwrap_or_else(|| panic!("there is no axis {}", axis.pad));
            names.extend(halves);
        }
        let pad = |name: &&str| {
            let found = PAD.iter().find(|(known, _)| known == name);
            let (_, source) = found.unwrap_or_else(|| panic!("there is no {name} on a gamepad"));
            vec![*source]
        };
        let cabinet = buttons.iter().any(|button| button.name == "coin");
        let keys = |(i, name): (usize, &&str)| {
            let mut keys = standard_keys(name);
            if cabinet && let Some(button) = buttons.get(i) {
                cabinet_keys(button.name, &mut keys);
            }
            if stick_is_dpad && i < buttons.len() && DIRECTIONS.contains(name) {
                keys.extend(standard_keys(&format!("left_{name}")));
            }
            keys
        };
        let pad = names.iter().map(pad).collect();
        let mut keys: Vec<Vec<KeyCode>> = names.iter().enumerate().map(keys).collect();
        keys_for_all(buttons, &mut keys);
        let mut controls = Self {
            buttons,
            axes,
            emulator,
            pad,
            keys,
            stick_is_dpad,
            read: [false; 4],
            analog: &[],
            deadzone_pct: 15,
            range_pct: 100,
            trigger_pct: 50,
        };
        controls.find_read();
        controls
    }

    /// Which buttons say how far they are pressed, in [`Input::pressure`].
    ///
    /// # Panics
    /// When there are more than [`ANALOG`], or one is not a button, as they are written in the
    /// emulator.
    #[must_use]
    pub fn with_analog(mut self, analog: &'static [usize]) -> Self {
        assert!(analog.len() <= ANALOG, "at most {ANALOG} buttons say how far they are pressed");
        assert!(analog.iter().all(|&b| b < self.buttons.len()), "only a button is pressed");
        self.analog = analog;
        self
    }

    /// Finds which sticks are read: the left one where it is the console's D-pad, and those that
    /// a control is on. The other stick of a gamepad is never asked for.
    fn find_read(&mut self) {
        let on = |axis: PadAxis| {
            self.pad.iter().flatten().any(|source| matches!(source, S(a, _) if *a == axis))
        };
        let read = STICK_AXES.map(on);
        let dpad = self.buttons.iter().any(|button| DIRECTIONS.contains(&button.pad));
        let left = self.stick_is_dpad && dpad || read[0] || read[1];
        let right = read[2] || read[3];
        self.read = [left, left, right, right];
    }

    /// The name of a control.
    fn name(&self, control: usize) -> &'static str {
        match control.checked_sub(self.buttons.len()) {
            None => self.buttons[control].name,
            Some(half) => self.axes[half / 2].names[half % 2],
        }
    }

    fn count(&self) -> usize {
        self.buttons.len() + 2 * self.axes.len()
    }

    /// Changes what a controls file names, and nothing else.
    ///
    /// # Errors
    /// Which line is wrong, and why.
    pub fn read(mut self, text: &str) -> Result<Self, String> {
        // Version 2 had the standard keys only. Those that the player did not change are today's.
        let old = text.lines().next().is_some_and(|line| line.contains("controls, version 2."));
        for (i, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            let wrong = |what: &str| format!("line {}: {what}", i + 1);
            let (name, values) = line.split_once('=').ok_or(wrong("there is no ="))?;
            let left = name.trim();
            match left {
                "deadzone" => {
                    if let Ok(v) = values.trim().parse::<u8>() {
                        self.deadzone_pct = v.min(50);
                    }
                    continue;
                }
                "range" => {
                    if let Ok(v) = values.trim().parse::<u8>() {
                        self.range_pct = v.clamp(50, 150);
                    }
                    continue;
                }
                "trigger" => {
                    if let Ok(v) = values.trim().parse::<u8>() {
                        self.trigger_pct = v.clamp(10, 95);
                    }
                    continue;
                }
                _ => {}
            }
            let (kind, name) = left.split_once(' ').ok_or(wrong("pad or key comes first"))?;
            let control = (0..self.count()).find(|&c| self.name(c) == name.trim());
            let control = control.ok_or(wrong("the console does not have that button"))?;
            let values = values.split_whitespace();
            match kind {
                "pad" => {
                    self.pad[control] = find(&PAD, values).map_err(|v| wrong(&v))?;
                    self.find_read();
                }
                "key" => {
                    let keys = find(KEYS, values).map_err(|v| wrong(&v))?;
                    if !(old && self.is_old_default(control, &keys)) {
                        self.keys[control] = keys;
                    }
                }
                _ => return Err(wrong("pad or key comes first")),
            }
        }
        Ok(self)
    }

    /// Whether these were a button's default keys in version 2 of the file.
    fn is_old_default(&self, control: usize, keys: &[KeyCode]) -> bool {
        self.buttons.get(control).is_some_and(|button| {
            let mut standard = standard_keys(button.pad);
            let same = keys == standard;
            standard.extend(standard_keys(&format!("left_{}", button.pad)));
            same || keys == standard
        })
    }

    /// The controls as a file that explains itself.
    pub fn write(&self) -> String {
        let mut text = format!(
            "\
# {}'s controls, version 3. A button can have several, with spaces between them.
# The menu changes this file. Delete it to get the defaults back.
#
# Gamepad buttons, by where they are: south (Xbox A, PlayStation cross), east, west, north, up,
# down, left, right, l1, r1, l2, r2, l3, r3, start, select, or none. The sticks' directions are
# left_up, left_down, left_left, left_right, right_up, right_down, right_left and right_right.
",
            self.emulator
        );
        if self.stick_is_dpad {
            text += "# The left stick is always the D-pad too.\n";
        }
        if !self.axes.is_empty() {
            text += "\
# A stick of the console has a line for each way. A button or a key moves it to its end,
# or as far as the console says, and a gamepad's stick as far as that goes.
";
        }
        for (control, pad) in self.pad.iter().enumerate() {
            let names = if pad.is_empty() { "none".into() } else { names(&PAD, pad) };
            text += &format!("pad {} = {names}\n", self.name(control));
        }
        text += "\
#
# Keys, by where they are on a US keyboard: KeyA, Digit1, ArrowUp, Enter, Space, ShiftLeft,
# Numpad1 and so on. They are the first player's.
";
        for (control, keys) in self.keys.iter().enumerate() {
            text += &format!("key {} = {}\n", self.name(control), names(KEYS, keys));
        }
        if self.deadzone_pct != 15 {
            text += &format!("deadzone = {}\n", self.deadzone_pct);
        }
        if self.range_pct != 100 {
            text += &format!("range = {}\n", self.range_pct);
        }
        if self.trigger_pct != 50 {
            text += &format!("trigger = {}\n", self.trigger_pct);
        }
        text
    }

    /// Names of all controls (buttons, then low/high halves of each axis) in index order.
    #[must_use]
    pub fn control_names(&self) -> Vec<&'static str> {
        (0..self.count()).map(|i| self.name(i)).collect()
    }

    /// Current gamepad binding string for `control`.
    #[must_use]
    pub fn pad_binding(&self, control: usize) -> String {
        self.pad.get(control).map_or_else(String::new, |p| names(&PAD, p))
    }

    /// Current keyboard binding string for `control`.
    #[must_use]
    pub fn key_binding(&self, control: usize) -> String {
        self.keys.get(control).map_or_else(String::new, |k| names(KEYS, k))
    }

    /// Sets `control`'s gamepad binding from a standard pad name (e.g. `"south"`, `"left_up"`).
    pub fn set_pad_name(&mut self, control: usize, name: &str) -> bool {
        if control >= self.count() {
            return false;
        }
        if name.eq_ignore_ascii_case("none") || name.is_empty() {
            self.pad[control].clear();
            self.find_read();
            return true;
        }
        let Some(&(_, src)) = PAD.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) else {
            return false;
        };
        self.set_pad(control, src)
    }

    /// Clears `control`'s gamepad binding.
    pub fn clear_pad(&mut self, control: usize) {
        if let Some(slot) = self.pad.get_mut(control) {
            slot.clear();
            self.find_read();
        }
    }

    /// Sets `control`'s keyboard binding from a key name (e.g. `"KeyZ"`, `"Space"`).
    pub fn set_key_name(&mut self, control: usize, name: &str) -> bool {
        if control >= self.count() {
            return false;
        }
        if name.eq_ignore_ascii_case("none") || name.is_empty() {
            self.keys[control].clear();
            return true;
        }
        let Some(&(_, key)) = KEYS.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) else {
            return false;
        };
        self.set_key(control, key)
    }

    /// Clears `control`'s keyboard binding.
    pub fn clear_key(&mut self, control: usize) {
        if let Some(slot) = self.keys.get_mut(control) {
            slot.clear();
        }
    }

    /// Analog stick deadzone percentage (0..=50, default 15).
    #[must_use]
    pub const fn deadzone(&self) -> u8 {
        self.deadzone_pct
    }

    /// Sets the analog stick deadzone percentage (clamped 0..=50).
    pub fn set_deadzone(&mut self, pct: u8) {
        self.deadzone_pct = pct.min(50);
    }

    /// Analog stick outer range percentage (50..=150, default 100).
    #[must_use]
    pub const fn range(&self) -> u8 {
        self.range_pct
    }

    /// Sets the analog stick outer range percentage (clamped 50..=150).
    pub fn set_range(&mut self, pct: u8) {
        self.range_pct = pct.clamp(50, 150);
    }

    /// Analog trigger actuation threshold percentage (10..=95, default 50).
    #[must_use]
    pub const fn trigger_threshold(&self) -> u8 {
        self.trigger_pct
    }

    /// Sets the analog trigger actuation threshold percentage (clamped 10..=95).
    pub fn set_trigger_threshold(&mut self, pct: u8) {
        self.trigger_pct = pct.clamp(10, 95);
    }

    /// The key that has this name in `controls.txt`, which is also a browser's name for it.
    pub fn key_named(name: &str) -> Option<KeyCode> {
        KEYS.iter().find(|(known, _)| *known == name).map(|(_, key)| *key)
    }

    /// Canonical name of a bindable `KeyCode` (if allowed in `controls.txt`).
    #[must_use]
    pub fn key_code_name(key: KeyCode) -> Option<&'static str> {
        KEYS.iter().find(|(_, k)| *k == key).map(|(name, _)| *name)
    }

    /// Canonical standard-pad name of a [`Source`].
    #[must_use]
    pub fn pad_source_name(source: Source) -> &'static str {
        PAD.iter().find(|(_, s)| *s == source).map_or("none", |(name, _)| *name)
    }

    /// What the menu shows.
    pub fn shown(&self) -> Vec<Control> {
        let shown = |i: usize| {
            let name = self.name(i).replace('_', " ");
            Control {
                name: name[..1].to_uppercase() + &name[1..],
                is: [names(&PAD, &self.pad[i]), names(KEYS, &self.keys[i])],
            }
        };
        (0..self.count()).map(shown).collect()
    }

    /// Makes a gamepad's button or a stick's direction this control, if it can be chosen.
    pub fn set_pad(&mut self, control: usize, to: Source) -> bool {
        let known = to != B(PadButton::Unknown) && PAD.iter().any(|(_, b)| *b == to);
        let changed = known && replace(&mut self.pad, control, to);
        self.find_read();
        changed
    }

    /// Makes a key this control, if it can be chosen.
    pub fn set_key(&mut self, control: usize, to: KeyCode) -> bool {
        KEYS.iter().any(|(_, k)| *k == to) && replace(&mut self.keys, control, to)
    }

    /// Whether the console has axes. Without any, nothing is done for them.
    pub fn has_axes(&self) -> bool {
        !self.axes.is_empty()
    }

    /// What the keys that are held give: the console's buttons, and its axes.
    pub fn keyboard(&self, held: &[KeyCode]) -> Input {
        let pressed = |c: usize| held.iter().any(|key| self.keys[c].contains(key));
        let mut input = Input { buttons: self.bits(pressed), ..Input::default() };
        for (pressure, &button) in input.pressure.iter_mut().zip(self.analog) {
            *pressure = if pressed(button) { u8::MAX } else { 0 };
        }
        for (a, axis) in self.axes.iter().enumerate() {
            let [low, high] = [0, 1].map(|side| pressed(self.buttons.len() + 2 * a + side));
            input.axes[a] = axis.keys * (i16::from(high) - i16::from(low));
        }
        input
    }

    /// What a gamepad gives.
    pub fn gamepad(&self, pad: &(impl PadRead + ?Sized)) -> Input {
        let dz = f32::from(self.deadzone_pct) / 100.0;
        let rng = f32::from(self.range_pct) / 100.0;
        self.gamepad_tuned(pad, dz, rng)
    }

    /// What a gamepad gives, using explicit per-port stick `deadzone` (0.0..=0.9) and outer
    /// `range` (0.5..=1.5) tuning.
    ///
    /// Analog triggers (`LeftTrigger2` and `RightTrigger2`) evaluate their digital press bit
    /// against `self.trigger_pct` whenever the gamepad reports continuous trigger pressure, while
    /// preserving the exact analog pressure in [`Input::pressure`]. Digital-only triggers (which
    /// report `pressure == 0.0` while held) fall back to [`PadRead::is_pressed`].
    pub fn gamepad_tuned(&self, pad: &(impl PadRead + ?Sized), deadzone: f32, range: f32) -> Input {
        let mut sticks = [0.0; 4];
        for ((stick, axis), read) in sticks.iter_mut().zip(STICK_AXES).zip(self.read) {
            if read {
                *stick = pad.value(axis);
            }
        }
        let trigger_thresh = f32::from(self.trigger_pct) / 100.0;
        let is_pressed = |b: PadButton| match b {
            PadButton::LeftTrigger2 | PadButton::RightTrigger2 => {
                let p = pad.pressure(b);
                if p > 0.0 { p >= trigger_thresh } else { pad.is_pressed(b) }
            }
            _ => pad.is_pressed(b),
        };
        let mut input = self.held_tuned(is_pressed, sticks, deadzone, range);
        if !self.analog.is_empty() {
            let value = |b| pad.pressure(b);
            self.press(&mut input, value, sticks);
        }
        input
    }

    /// How far each of the buttons in [`Controls::with_analog`] is pressed, from the gamepad's
    /// buttons' values (from 0 to 1: a trigger gives all of them) and its sticks. A purely digital
    /// button that is held is pressed at least past the middle, whereas a thresholded analog
    /// trigger keeps its exact continuous pressure.
    pub fn press(&self, input: &mut Input, value: impl Fn(PadButton) -> f32, sticks: Sticks) {
        let amount = |source: &Source| match *source {
            B(PadButton::Unknown) => 0.0,
            B(button) => value(button),
            S(axis, up) => {
                let at = STICK_AXES.iter().position(|a| *a == axis).map_or(0.0, |i| sticks[i]);
                if up { at } else { -at }
            }
        };
        for (pressure, &button) in input.pressure.iter_mut().zip(self.analog) {
            let most = self.pad[button].iter().map(amount).fold(0.0, f32::max).clamp(0.0, 1.0);
            let mut at = (most * f32::from(u8::MAX)).round() as u8;
            let trigger_most = self.pad[button]
                .iter()
                .filter_map(|source| match *source {
                    B(b @ (PadButton::LeftTrigger2 | PadButton::RightTrigger2)) => {
                        Some(value(b).clamp(0.0, 1.0))
                    }
                    _ => None,
                })
                .fold(0.0, f32::max);
            let from_analog_trigger = trigger_most > 0.0 && trigger_most >= most;
            if input.buttons >> button & 1 != 0 && !from_analog_trigger {
                at = at.max(u8::MAX / 2 + 1);
            }
            *pressure = at;
        }
    }

    /// What a gamepad gives, when these of its buttons are pressed and its sticks are here.
    pub fn held(&self, pressed: impl Fn(PadButton) -> bool, sticks: Sticks) -> Input {
        let dz = f32::from(self.deadzone_pct) / 100.0;
        let rng = f32::from(self.range_pct) / 100.0;
        self.held_tuned(pressed, sticks, dz, rng)
    }

    /// Like [`Controls::held`], using explicit `deadzone` and outer `range` tuning.
    pub fn held_tuned(
        &self,
        pressed: impl Fn(PadButton) -> bool,
        sticks: Sticks,
        deadzone: f32,
        range: f32,
    ) -> Input {
        let at = |axis: PadAxis, up: bool, sticks: &Sticks| {
            let at = STICK_AXES.iter().position(|a| *a == axis).map_or(0.0, |i| sticks[i]);
            if up { at } else { -at }
        };
        let on = |source: &Source| match *source {
            B(PadButton::Unknown) => false,
            B(button) => pressed(button),
            S(axis, up) => at(axis, up, &sticks) > STICK,
        };
        let (x, y) = (sticks[0], sticks[1]);
        let dpad = [y > STICK, y < -STICK, x < -STICK, x > STICK];
        let buttons = self.bits(|i| {
            self.pad[i].iter().any(on)
                || self.stick_is_dpad
                    && DIRECTIONS
                        .iter()
                        .zip(dpad)
                        .any(|(d, held)| held && *d == self.buttons[i].pad)
        });
        let mut input = Input { buttons, ..Input::default() };
        if self.axes.is_empty() {
            return input;
        }
        let (lx, ly) = without_dead_zone_and_range(sticks[0], sticks[1], deadzone, range);
        let (rx, ry) = without_dead_zone_and_range(sticks[2], sticks[3], deadzone, range);
        let live = [lx, ly, rx, ry];
        // How far one way goes, from 0 to 1.
        let amount = |source: &Source| match *source {
            B(PadButton::Unknown) => 0.0,
            B(button) => f32::from(u8::from(pressed(button))),
            S(axis, up) => at(axis, up, &live).max(0.0),
        };
        for a in 0..self.axes.len() {
            let [low, high] = [0, 1].map(|side| {
                let sources = &self.pad[self.buttons.len() + 2 * a + side];
                sources.iter().map(amount).fold(0.0, f32::max).min(1.0)
            });
            input.axes[a] = ((high - low) * f32::from(END)).round() as i16;
        }
        input
    }

    fn bits(&self, on: impl Fn(usize) -> bool) -> u32 {
        (0..self.buttons.len()).fold(0, |all, i| all | u32::from(on(i)) << i)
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

/// Gives a control something new. What else had it gets what this one had, if it would have
/// nothing left, so that every control can still be used.
fn replace<T: Copy + PartialEq>(all: &mut [Vec<T>], control: usize, to: T) -> bool {
    let old = std::mem::replace(&mut all[control], vec![to]);
    for (i, other) in all.iter_mut().enumerate() {
        if i != control && other.contains(&to) {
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

    /// A controller like the N64's: a D-pad, buttons on the right stick, and a stick.
    const STICK_BUTTONS: [Button; 4] = [
        Button { name: "up", pad: "up" },
        Button { name: "c_up", pad: "right_up" },
        Button { name: "c_left", pad: "right_left" },
        Button { name: "a", pad: "south" },
    ];
    const AXES_XY: [Axis; 2] = [
        Axis { names: ["stick_left", "stick_right"], pad: "left_x", keys: 20_000 },
        Axis { names: ["stick_down", "stick_up"], pad: "left_y", keys: 20_000 },
    ];

    const NO_STICKS: Sticks = [0.0; 4];

    #[test]
    fn a_button_that_a_gamepad_does_not_have_has_a_key() {
        const fn button(name: &'static str, pad: &'static str) -> Button {
            Button { name, pad }
        }
        static ALL: [Button; 5] = [
            button("a", "south"),
            button("lid", "none"),
            button("5", "none"),
            button("1", "none"),
            button("fire", "l1"),
        ];
        let controls = Controls::new("testemu", &ALL, &[]);
        let keys = [
            vec![KeyCode::KeyZ],
            vec![KeyCode::KeyG],
            vec![KeyCode::Digit5],
            vec![KeyCode::KeyT],
            vec![KeyCode::Digit1],
        ];
        assert_eq!(controls.keys, keys, "and no key is two buttons");
        let old = "# testemu's controls, version 2. A\nkey lid =\nkey 5 =\nkey 1 = KeyP\n";
        let read = controls.read(old).expect("it is one").keys;
        assert_eq!((&read[1], &read[2], &read[3]), (&keys[1], &keys[2], &vec![KeyCode::KeyP]));
    }

    #[test]
    fn a_machine_with_coins_has_mames_keys_for_them() {
        const fn button(name: &'static str, pad: &'static str) -> Button {
            Button { name, pad }
        }
        static CABINET: [Button; 8] = [
            button("up", "up"),
            button("button1", "south"),
            button("button5", "l1"),
            button("button6", "r1"),
            button("start", "start"),
            button("coin", "select"),
            button("start2", "none"),
            button("coin2", "none"),
        ];
        let keys = |controls: &Controls| controls.keys.clone();
        let controls = Controls::new("cabemu", &CABINET, &[]);
        assert_eq!(
            keys(&controls),
            [
                vec![KeyCode::ArrowUp, KeyCode::KeyW],
                vec![KeyCode::KeyZ],
                vec![KeyCode::KeyB],
                vec![KeyCode::KeyN],
                vec![KeyCode::Digit1, KeyCode::Enter, KeyCode::NumpadEnter],
                vec![KeyCode::Digit5, KeyCode::Backspace],
                vec![KeyCode::Digit2],
                vec![KeyCode::Digit6],
            ]
        );
        // What an older file has as it was made is as it is made now, and what was chosen stays.
        let old = "# cabemu's controls, version 2. A button can have several, with spaces.\n\
                   key button1 = KeyG\nkey button5 = Digit1\nkey start = Enter NumpadEnter\n\
                   key coin = Backspace\nkey up = ArrowUp KeyW\n";
        let read = controls.clone().read(old).expect("it is one");
        let mut chosen = keys(&controls);
        chosen[1] = vec![KeyCode::KeyG];
        assert_eq!(keys(&read), chosen);
        let again = controls.clone().read(&read.write()).expect("it is one");
        assert_eq!(keys(&again), chosen);
        // In a file of today, the old ones are a choice.
        let today = controls.clone().read("key coin = Backspace\n").expect("it is one");
        assert_eq!(keys(&today)[5], [KeyCode::Backspace]);
    }

    #[test]
    fn a_button_says_how_far_it_is_pressed_by_a_trigger_a_stick_a_button_or_a_key() {
        static PRESSURE: [Button; 3] = [
            Button { name: "trigger", pad: "r2" },
            Button { name: "a", pad: "south" },
            Button { name: "c_up", pad: "right_up" },
        ];
        let controls = Controls::new("emu", &PRESSURE, &[]).with_analog(&[0, 2]);
        let sticks = [0.0, 0.0, 0.0, 0.5];
        let mut input = controls.held(|b| b == PadButton::South, sticks);
        let value = |b| if b == PadButton::RightTrigger2 { 0.25 } else { 0.0 };
        controls.press(&mut input, value, sticks);
        assert_eq!(input.pressure[..3], [64, 128, 0], "c up is under half, a is not analog");
        let keys = controls.keyboard(&[KeyCode::KeyI, KeyCode::KeyQ]);
        assert_eq!(keys.pressure[..2], [0, 255]);
    }

    struct MockPad {
        l2_pressed: bool,
        l2_pressure: f32,
        r2_pressed: bool,
        r2_pressure: f32,
        south_pressed: bool,
    }

    impl PadRead for MockPad {
        fn is_pressed(&self, button: PadButton) -> bool {
            match button {
                PadButton::LeftTrigger2 => self.l2_pressed,
                PadButton::RightTrigger2 => self.r2_pressed,
                PadButton::South => self.south_pressed,
                _ => false,
            }
        }

        fn value(&self, _axis: PadAxis) -> f32 {
            0.0
        }

        fn pressure(&self, button: PadButton) -> f32 {
            match button {
                PadButton::LeftTrigger2 => self.l2_pressure,
                PadButton::RightTrigger2 => self.r2_pressure,
                _ => 0.0,
            }
        }
    }

    #[test]
    fn analog_triggers_respect_trigger_pct_without_clamping_pressure() {
        static GC_TRIGGERS: [Button; 3] = [
            Button { name: "l", pad: "l2" },
            Button { name: "r", pad: "r2" },
            Button { name: "a", pad: "south" },
        ];
        let mut controls = Controls::new("gcemu", &GC_TRIGGERS, &[]).with_analog(&[0, 1, 2]);
        controls.set_trigger_threshold(90);

        // Partial analog pull (60%): gilrs may report is_pressed=true at 50%, but trigger_pct=90
        // keeps the digital click bit clear while preserving smooth analog pressure (153).
        let partial = MockPad {
            l2_pressed: true,
            l2_pressure: 0.60,
            r2_pressed: true,
            r2_pressure: 0.92,
            south_pressed: false,
        };
        let input = controls.gamepad(&partial);
        assert_eq!(input.buttons & 1, 0, "L at 60% must not click at 90% threshold");
        assert_eq!(input.pressure[0], 153);
        assert_eq!(input.buttons & 2, 2, "R at 92% must click at 90% threshold");
        assert_eq!(input.pressure[1], 235);

        // Low trigger threshold (20%) with 25% pull: clicks digitally without forcing pressure up
        // to 128.
        controls.set_trigger_threshold(20);
        let light = MockPad {
            l2_pressed: false,
            l2_pressure: 0.25,
            r2_pressed: false,
            r2_pressure: 0.0,
            south_pressed: true,
        };
        let input = controls.gamepad(&light);
        assert_eq!(input.buttons & 1, 1, "L at 25% must click at 20% threshold");
        assert_eq!(input.pressure[0], 64, "analog trigger pressure must stay exact (not 128)");
        assert_eq!(input.buttons & 4, 4, "digital A button must still register");
        assert_eq!(input.pressure[2], 128, "digital button without pressure gets >= 128");

        // Digital-only trigger (pressure == 0.0 while is_pressed == true) still works.
        controls.set_trigger_threshold(90);
        let digital = MockPad {
            l2_pressed: true,
            l2_pressure: 0.0,
            r2_pressed: false,
            r2_pressure: 0.0,
            south_pressed: false,
        };
        let input = controls.gamepad(&digital);
        assert_eq!(input.buttons & 1, 1, "digital-only trigger must fall back to is_pressed");
        assert_eq!(input.pressure[0], 128);
    }

    fn controls() -> Controls {
        Controls::new("testemu", &BUTTONS, &[])
    }

    fn stick() -> Controls {
        Controls::new("n64", &STICK_BUTTONS, &AXES_XY)
    }

    /// What the parts of two are, as text.
    fn same(one: &Controls, two: &Controls) -> bool {
        (&one.pad, &one.keys) == (&two.pad, &two.keys)
    }

    fn buttons(controls: &Controls, pressed: impl Fn(PadButton) -> bool, sticks: Sticks) -> u32 {
        controls.held(pressed, sticks).buttons
    }

    #[test]
    fn every_button_can_be_reached_by_default_on_a_gamepad_and_the_keyboard() {
        let controls = controls();
        assert!(controls.pad.iter().all(|pad| pad.len() == 1));
        assert!(controls.keys.iter().all(|keys| !keys.is_empty()));
        assert_eq!(buttons(&controls, |b| b == PadButton::South, NO_STICKS), 2);
        let down_right = [1.0, -1.0, 0.0, 0.0];
        assert_eq!(buttons(&controls, |_| false, down_right), 0x30, "with the stick");
        assert_eq!(controls.held(|_| false, down_right).axes, [0; 4], "it has no axes");
        let stick = stick();
        assert!(stick.pad.iter().all(|pad| pad.len() == 1));
        assert!(stick.keys.iter().all(|keys| !keys.is_empty()));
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
            assert_eq!(controls.keyboard(&[key]).buttons, bit, "{key:?}");
        }
    }

    #[test]
    fn a_file_changes_only_what_it_names() {
        let text = "pad a = south west # two\nkey start=Space\npad b = none";
        let controls = controls().read(text).unwrap();
        assert_eq!(buttons(&controls, |b| b == PadButton::West, NO_STICKS), 1);
        assert_eq!(buttons(&controls, |b| b == PadButton::East, NO_STICKS), 0);
        let key = |key| controls.keyboard(&[key]).buttons;
        assert_eq!((key(KeyCode::Space), key(KeyCode::Enter)), (4, 0));
        assert_eq!(key(KeyCode::ArrowDown), 0x10);
    }

    /// What forge wrote before there were axes, at 226274a, for the buttons above, after the
    /// player chose west for a and Space for start.
    const FILE_OF_226274A: &str = "\
# testemu's controls, version 1. A button can have several, with spaces between them.
# The menu changes this file. Delete it to get the defaults back.
#
# Gamepad buttons, by where they are: south (Xbox A, PlayStation cross), east, west, north, up,
# down, left, right, l1, r1, l2, r2, l3, r3, start, select, or none.
# The left stick is always the D-pad too.
pad a = west
pad b = south
pad start = start
pad fire = l1
pad down = down
pad right = right
#
# Keys, by where they are on a US keyboard: KeyA, Digit1, ArrowUp, Enter, Space, ShiftLeft,
# Numpad1 and so on. They are the first player's.
key a = KeyX
key b = KeyZ
key start = Space
key fire = Digit1
key down = ArrowDown KeyS
key right = ArrowRight KeyD
";

    #[test]
    fn a_file_from_before_axes_is_read_as_it_was() {
        let read = controls().read(FILE_OF_226274A).unwrap();
        let mut expected = controls();
        assert!(expected.set_pad(0, B(PadButton::West)) && expected.set_key(2, KeyCode::Space));
        assert!(same(&read, &expected));
        // The left stick is still the D-pad, as it was not in the file
        assert_eq!(buttons(&read, |_| false, [0.0, -0.9, 0.0, 0.0]), 0x10);
        // What is written now has the same lines for the controls, which forge read before
        let lines = |text: &str| -> Vec<String> {
            text.lines().filter(|l| !l.starts_with('#')).map(str::to_owned).collect()
        };
        assert_eq!(lines(&read.write()), lines(FILE_OF_226274A));
    }

    #[test]
    fn controls_are_the_same_after_they_are_written_and_read() {
        let mut changed = controls();
        assert!(changed.set_pad(0, B(PadButton::West)) && changed.set_key(2, KeyCode::Space));
        assert!(!same(&changed, &controls()));
        assert!(same(&controls().read(&changed.write()).unwrap(), &changed));
        assert_eq!(changed.shown()[0].is, ["west", "KeyX"]);
        assert_eq!(changed.shown()[3].name, "Fire");

        let mut stick = stick();
        assert!(stick.set_pad(5, S(PadAxis::RightStickY, true)));
        assert!(stick.set_key(4, KeyCode::KeyQ));
        assert!(same(&self::stick().read(&stick.write()).unwrap(), &stick));
        assert_eq!(stick.shown()[5].name, "Stick right");
        assert_eq!(stick.shown()[5].is, ["right_up", "KeyD"]);
        assert_eq!(stick.shown()[1].name, "C up");
    }

    #[test]
    fn two_buttons_that_trade_places_can_both_still_be_pressed() {
        let mut controls = controls();
        assert!(controls.set_pad(0, B(PadButton::South)));
        assert_eq!(controls.pad[..2], [vec![B(PadButton::South)], vec![B(PadButton::East)]]);
        assert!(controls.set_key(0, KeyCode::Enter), "start still has the other Enter");
        assert_eq!(controls.keys[2], [KeyCode::NumpadEnter]);
        assert!(!controls.set_key(0, KeyCode::F1) && !controls.set_pad(0, B(PadButton::Mode)));
        assert!(!controls.set_pad(0, S(PadAxis::LeftZ, true)), "only the sticks");
    }

    #[test]
    fn a_mistake_says_which_line_it_is_on() {
        for text in ["\npad c = east", "\npad a = easst", "\npad a", "\nmouse a = east"] {
            assert!(controls().read(text).unwrap_err().starts_with("line 2"), "{text}");
        }
        assert!(controls().read("\n\npad stick_up = left_up").unwrap_err().starts_with("line 3"));
    }

    #[test]
    fn only_the_sticks_that_something_is_on_are_read() {
        assert_eq!(controls().read, [true, true, false, false], "the left one is the D-pad");
        assert_eq!(stick().read, [true; 4]);
        static PLAIN: [Button; 1] = [Button { name: "a", pad: "south" }];
        static RIGHT: [Axis; 1] = [Axis { names: ["l", "r"], pad: "right_x", keys: 1 }];
        let mut right = Controls::new("right", &PLAIN, &RIGHT);
        assert_eq!(right.read, [false, false, true, true]);
        assert!(right.set_pad(0, S(PadAxis::LeftStickY, true)));
        assert_eq!(right.read, [true; 4]);
        let read = Controls::new("right", &PLAIN, &RIGHT).read("pad a = left_down").unwrap();
        assert_eq!(read.read, [true; 4]);
    }

    #[test]
    fn a_stick_s_direction_can_be_a_button() {
        let controls = stick();
        let at = |sticks| buttons(&controls, |_| false, sticks);
        assert_eq!(at([0.0, 0.0, 0.0, 0.51]), 0b0010, "c up");
        assert_eq!(at([0.0, 0.0, -0.6, 0.6]), 0b0110, "c up and c left");
        assert_eq!(at([0.0, 0.0, 0.0, 0.49]), 0, "not half of the way");
        assert_eq!(controls.keyboard(&[KeyCode::KeyI, KeyCode::KeyJ]).buttons, 0b0110);
    }

    #[test]
    fn with_an_axis_on_the_left_stick_it_is_not_the_d_pad() {
        let controls = stick();
        assert!(!controls.stick_is_dpad);
        assert_eq!(buttons(&controls, |_| false, [0.0, 1.0, 0.0, 0.0]), 0, "up is the D-pad's");
        assert_eq!(buttons(&controls, |b| b == PadButton::DPadUp, NO_STICKS), 1);
        assert_eq!(controls.keys[0], [KeyCode::ArrowUp], "W is the stick's");
        assert!(!controls.write().contains("always the D-pad"));
        assert!(self::controls().write().contains("always the D-pad"));
    }

    #[test]
    fn a_gamepad_s_stick_is_an_axis_and_a_button_is_its_end() {
        let controls = stick();
        let axes = |sticks| controls.held(|_| false, sticks).axes;
        assert_eq!(axes([1.0, 0.0, 0.0, 0.0]), [END, 0, 0, 0]);
        assert_eq!(axes([0.0, -1.0, 0.0, 0.0]), [0, -END, 0, 0]);
        assert_eq!(axes([0.0, 0.0, 1.0, 1.0]), [0; 4], "the other stick");
        let mut controls = controls.clone();
        assert!(controls.set_pad(5, B(PadButton::DPadRight)), "the stick's right is a button");
        assert_eq!(controls.held(|b| b == PadButton::DPadRight, NO_STICKS).axes[0], END);
        // Two things that push one way are never past the end
        assert!(controls.set_key(5, KeyCode::KeyL));
        let both = controls.held(|b| b == PadButton::DPadRight, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(both.axes[0], END);
    }

    #[test]
    fn keys_move_an_axis_as_far_as_the_console_says_and_two_ways_are_none() {
        let controls = stick();
        let axes = |keys: &[KeyCode]| controls.keyboard(keys).axes;
        assert_eq!(axes(&[KeyCode::KeyD]), [20_000, 0, 0, 0]);
        assert_eq!(axes(&[KeyCode::KeyA, KeyCode::KeyS]), [-20_000, -20_000, 0, 0]);
        assert_eq!(axes(&[KeyCode::KeyA, KeyCode::KeyD]), [0; 4]);
        assert_eq!(axes(&[KeyCode::KeyW]), [0, 20_000, 0, 0]);
    }

    #[test]
    fn the_dead_zone_is_round_and_the_rest_reaches_the_end() {
        let length = |(x, y): (f32, f32)| x.hypot(y);
        assert_eq!(without_dead_zone(0.0, 0.0), (0.0, 0.0));
        // Just inside it, in any direction, is nothing
        let inside = DEAD_ZONE - 0.001;
        let half = inside / 2f32.sqrt();
        for (x, y) in [(inside, 0.0), (0.0, -inside), (half, half), (-half, half)] {
            assert_eq!(without_dead_zone(x, y), (0.0, 0.0), "{x} {y}");
        }
        // A diagonal that is in it, though each of its axes is near its edge
        let (x, y) = (DEAD_ZONE * 0.75, DEAD_ZONE * 0.65);
        assert_eq!(without_dead_zone(x, y), (0.0, 0.0));
        // Just outside it is a little, and keeps its direction
        let (x, y) = without_dead_zone(0.0, DEAD_ZONE + 0.01);
        assert!(x == 0.0 && y > 0.0 && y < 0.02, "{y}");
        let just = (DEAD_ZONE + 0.01) / 2f32.sqrt();
        let (x, y) = without_dead_zone(-just, just);
        assert!(x < 0.0 && (x + y).abs() < 1e-6 && length((x, y)) < 0.02, "{x} {y}");
        // A diagonal that is all of the way is at the edge, and so is more than that
        let corner = 1.0 / 2f32.sqrt();
        let (x, y) = without_dead_zone(corner, -corner);
        assert!((length((x, y)) - 1.0).abs() < 1e-5 && (x + y).abs() < 1e-6, "{x} {y}");
        let (x, y) = without_dead_zone(1.0, 1.0);
        assert!((length((x, y)) - 1.0).abs() < 1e-5 && (x - y).abs() < 1e-6, "{x} {y}");
        assert_eq!(without_dead_zone(f32::NAN, 0.0), (0.0, 0.0));
        // The most of each way gives the end of the axis, and never more
        let controls = stick();
        let ends = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (-1.0, -1.0), (1.0, 1.0)];
        for (x, y) in ends {
            let axes = controls.held(|_| false, [x, y, 0.0, 0.0]).axes;
            assert!(axes[..2].iter().all(|v| *v != i16::MIN), "{axes:?}");
        }
        for (x, y) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
            let axes = controls.held(|_| false, [x, y, 0.0, 0.0]).axes;
            assert!(axes[..2].iter().any(|v| v.abs() == END), "{x} {y} {axes:?}");
        }
        let diagonal = controls.held(|_| false, [corner, corner, 0.0, 0.0]).axes;
        assert!((f32::from(diagonal[0]) - f32::from(END) * corner).abs() < 2.0, "{diagonal:?}");
    }

    #[test]
    fn more_than_16_buttons_have_their_own_bits() {
        static MANY: [Button; 32] = [Button { name: "b", pad: "south" }; 32];
        let controls = Controls::new("many", &MANY, &[]);
        assert_eq!(controls.keyboard(&[KeyCode::KeyZ]).buttons, u32::MAX);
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

    #[test]
    #[should_panic(expected = "there is no axis left_z")]
    fn an_axis_is_one_of_a_stick_s() {
        static ODD: [Axis; 1] = [Axis { names: ["a", "b"], pad: "left_z", keys: 1 }];
        Controls::new("odd", &[], &ODD);
    }
}
