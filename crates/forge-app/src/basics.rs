//! The basics that are the same in every app: the app's keys, the double click, the standard
//! keyboard, what is held for the menu, the messages and the window's title.

use std::time::{Duration, Instant};

use forge_menu::{Press, SLOTS, nav, stick_nav};
use gilrs::{Axis, Button, Gamepad};
use winit::keyboard::{KeyCode, ModifiersState};

/// **What is read of a gamepad**, in gilrs' names, whatever reads it: gilrs, or the app's own
/// gamepads on Android, which gilrs does not have.
pub trait PadRead {
    /// Whether the button is held.
    fn is_pressed(&self, button: Button) -> bool;
    /// Where the axis is, from -1 to 1 (up and right are above 0).
    fn value(&self, axis: Axis) -> f32;
    /// How far the button is pressed, from 0 to 1.
    fn pressure(&self, button: Button) -> f32;
}

impl PadRead for Gamepad<'_> {
    fn is_pressed(&self, button: Button) -> bool {
        Gamepad::is_pressed(self, button)
    }

    fn value(&self, axis: Axis) -> f32 {
        Gamepad::value(self, axis)
    }

    fn pressure(&self, button: Button) -> f32 {
        self.button_data(button).map_or(0.0, gilrs::ev::state::ButtonData::value)
    }
}

/// What one of the app's own keys does. They work while the menu is open too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// F1 and Escape, and the guide button: opens the menu, or closes it.
    Menu,
    /// F2.
    SaveState,
    /// F4.
    LoadState,
    /// F6.
    SlotBefore,
    /// F7.
    NextSlot,
    /// F9: the console's reset button, where it has one.
    Reset,
    /// F11, Alt with either Enter, and a double click.
    Fullscreen,
    /// F12.
    Screenshot,
    /// Toggle fast-forward on or off.
    FastForwardToggle,
    /// Quit the running game.
    Quit,
}

/// What a key does, if it is one of the app's. The game never sees such a press.
pub fn action(key: KeyCode, modifiers: ModifiersState) -> Option<Action> {
    Some(match key {
        KeyCode::F1 | KeyCode::Escape => Action::Menu,
        KeyCode::F2 => Action::SaveState,
        KeyCode::F4 => Action::LoadState,
        KeyCode::F6 => Action::SlotBefore,
        KeyCode::F7 => Action::NextSlot,
        KeyCode::F9 => Action::Reset,
        KeyCode::F11 => Action::Fullscreen,
        KeyCode::F12 => Action::Screenshot,
        KeyCode::Enter | KeyCode::NumpadEnter if modifiers.alt_key() => Action::Fullscreen,
        _ => return None,
    })
}

/// What a key does in the menu. Letters are where the standard keyboard has the gamepad's
/// buttons, and W, A, S and D are its left stick.
pub fn menu_press(key: KeyCode) -> Option<Press> {
    Some(match key {
        KeyCode::ArrowUp | KeyCode::KeyW => Press::Up,
        KeyCode::ArrowDown | KeyCode::KeyS => Press::Down,
        KeyCode::ArrowLeft | KeyCode::KeyA => Press::Left,
        KeyCode::ArrowRight | KeyCode::KeyD => Press::Right,
        KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::KeyZ => Press::Select,
        KeyCode::Backspace | KeyCode::KeyX => Press::Back,
        KeyCode::KeyC => Press::Save,
        _ => return None,
    })
}

/// The directions of the standard keyboard's two sticks, as names in mappings.
const STICKS: [(KeyCode, &str); 8] = [
    (KeyCode::KeyW, "left_up"),
    (KeyCode::KeyS, "left_down"),
    (KeyCode::KeyA, "left_left"),
    (KeyCode::KeyD, "left_right"),
    (KeyCode::KeyI, "right_up"),
    (KeyCode::KeyK, "right_down"),
    (KeyCode::KeyJ, "right_left"),
    (KeyCode::KeyL, "right_right"),
];

/// The standard keyboard: which of the standard pad's buttons each key is, by where it is on a
/// US keyboard. A core's default for a key is its default for that button.
const BUTTONS: [(KeyCode, &str); 17] = [
    (KeyCode::ArrowUp, "up"),
    (KeyCode::ArrowDown, "down"),
    (KeyCode::ArrowLeft, "left"),
    (KeyCode::ArrowRight, "right"),
    (KeyCode::KeyZ, "south"),
    (KeyCode::KeyX, "east"),
    (KeyCode::KeyC, "west"),
    (KeyCode::KeyV, "north"),
    (KeyCode::Digit1, "l1"),
    (KeyCode::Digit2, "r1"),
    (KeyCode::KeyQ, "l2"),
    (KeyCode::KeyE, "r2"),
    (KeyCode::KeyF, "l3"),
    (KeyCode::KeyH, "r3"),
    (KeyCode::Enter, "start"),
    (KeyCode::NumpadEnter, "start"),
    (KeyCode::Backspace, "select"),
];

/// The keys that are one of the standard pad's buttons, or a direction of one of its sticks
/// (such as `left_up`).
pub fn standard_keys(name: &str) -> Vec<KeyCode> {
    let all = BUTTONS.iter().chain(&STICKS);
    all.filter(|(_, known)| *known == name).map(|(key, _)| *key).collect()
}

/// Whether the app reads gamepads: not when `FORGE_NO_GAMEPADS` is set, as it is for a test on a
/// hidden screen (`tools/drive.py`), which must not take presses from the gamepad of the person
/// at the computer.
pub fn gamepads_allowed() -> bool {
    std::env::var_os("FORGE_NO_GAMEPADS").is_none()
}

/// Whether the app plays sound: not when `FORGE_NO_SOUND` is set, as it is for a test on a hidden
/// screen (`tools/drive.py`), which must not play on the speakers of the person at the computer.
pub fn sound_allowed() -> bool {
    std::env::var_os("FORGE_NO_SOUND").is_none()
}

/// What is held on a gamepad, for the menu. It is by position, and no mapping changes it.
/// `before` is what was held.
pub fn gamepad_nav(pad: &(impl PadRead + ?Sized), before: u8) -> u8 {
    [
        (nav::UP, Button::DPadUp),
        (nav::DOWN, Button::DPadDown),
        (nav::LEFT, Button::DPadLeft),
        (nav::RIGHT, Button::DPadRight),
        (nav::SELECT, Button::South),
        (nav::BACK, Button::East),
        (nav::SAVE, Button::West),
        (nav::CLOSE, Button::Start),
    ]
    .into_iter()
    .filter(|&(_, button)| pad.is_pressed(button))
    .fold(
        stick_nav(pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY), before),
        |all, (bit, _)| all | bit,
    )
}

/// Two presses this close in time are a double click, if the pointer did not move more than
/// [`SLOP`] between them.
const DOUBLE: Duration = Duration::from_millis(400);
const SLOP: f64 = 8.0;

/// Finds double clicks of the left button.
#[derive(Clone, Copy, Debug, Default)]
pub struct Clicks {
    pointer: (f64, f64),
    last: Option<(Instant, (f64, f64))>,
}

impl Clicks {
    /// The pointer is here now.
    pub fn moved(&mut self, x: f64, y: f64) {
        self.pointer = (x, y);
    }

    /// The left button was pressed. It says whether that completes a double click. A third press
    /// starts over.
    pub fn pressed(&mut self, at: Instant) -> bool {
        let (x, y) = self.pointer;
        let double = self.last.is_some_and(|(before, (bx, by))| {
            at.duration_since(before) <= DOUBLE && (x - bx).abs() <= SLOP && (y - by).abs() <= SLOP
        });
        self.last = (!double).then_some((at, self.pointer));
        double
    }
}

/// How long a message is shown.
const MESSAGE: Duration = Duration::from_secs(2);

/// What the line on the picture says: a message for two seconds, or the frame rate.
#[derive(Clone, Debug, Default)]
pub struct Line {
    message: Option<(String, Instant)>,
}

impl Line {
    /// Shows a message from now on.
    pub fn say(&mut self, message: impl Into<String>, now: Instant) {
        self.message = Some((message.into(), now + MESSAGE));
    }

    /// Whether a message is shown now.
    pub fn is_saying(&self, now: Instant) -> bool {
        self.message.as_ref().is_some_and(|(_, until)| now < *until)
    }

    /// What the line says now. The frame rate is `None` when it is not to be shown.
    pub fn text(&self, now: Instant, fps: Option<u32>) -> String {
        match (&self.message, fps) {
            (Some((message, until)), _) if now < *until => message.clone(),
            (_, Some(fps)) => format!("{fps} FPS"),
            _ => String::new(),
        }
    }
}

/// The slot that F6 and F7 choose: around both ends.
pub fn step_slot(slot: usize, forward: bool) -> usize {
    (slot + if forward { 1 } else { SLOTS - 1 }) % SLOTS
}

/// The message when a slot is chosen.
pub fn slot_message(slot: usize, used: bool) -> String {
    format!("Slot {slot}{}", if used { "" } else { " (empty)" })
}

/// When a state was saved, in few letters.
pub fn ago(time: Duration) -> String {
    match time.as_secs() {
        0..60 => "just now".into(),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..86_400 => format!("{} h ago", s / 3600),
        s => format!("{} d ago", s / 86_400),
    }
}

/// The window's title. It changes once a second.
pub fn window_title(emulator: &str, game: &str, fps: u32) -> String {
    format!("{game} - {fps} FPS - {emulator}")
}

/// Counts frames, and says the rate once a second.
#[derive(Clone, Copy, Debug)]
pub struct Rate {
    since: Instant,
    frames: u32,
    /// The last rate. It stays while the game is paused.
    pub fps: u32,
}

impl Rate {
    /// Nothing is counted yet.
    pub fn new(now: Instant) -> Self {
        Self { since: now, frames: 0, fps: 0 }
    }

    /// Starts a new second, after a pause.
    pub fn restart(&mut self, now: Instant) {
        (self.since, self.frames) = (now, 0);
    }

    /// Counts a frame, and says whether there is a new rate.
    pub fn frame(&mut self, now: Instant) -> bool {
        self.frames += 1;
        let time = now.duration_since(self.since);
        if time < Duration::from_secs(1) {
            return false;
        }
        self.fps = (f64::from(self.frames) / time.as_secs_f64()).round() as u32;
        self.restart(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_s_keys_are_those_of_xbemu() {
        let none = ModifiersState::empty();
        for (key, expected) in [
            (KeyCode::F1, Action::Menu),
            (KeyCode::Escape, Action::Menu),
            (KeyCode::F2, Action::SaveState),
            (KeyCode::F4, Action::LoadState),
            (KeyCode::F6, Action::SlotBefore),
            (KeyCode::F7, Action::NextSlot),
            (KeyCode::F9, Action::Reset),
            (KeyCode::F11, Action::Fullscreen),
            (KeyCode::F12, Action::Screenshot),
        ] {
            assert_eq!(action(key, none), Some(expected));
        }
        for enter in [KeyCode::Enter, KeyCode::NumpadEnter] {
            assert_eq!(action(enter, none), None);
            assert_eq!(action(enter, ModifiersState::ALT), Some(Action::Fullscreen));
        }
    }

    #[test]
    fn no_key_is_both_the_app_s_and_the_game_s_or_two_of_the_pad_s() {
        let mut seen = std::collections::HashSet::new();
        for (key, name) in BUTTONS.iter().chain(&STICKS) {
            assert!(seen.insert(key), "{key:?}");
            assert_eq!(action(*key, ModifiersState::empty()), None);
            assert!(standard_keys(name).contains(key));
        }
    }

    #[test]
    fn two_quick_presses_in_one_place_are_a_double_click_and_a_third_starts_over() {
        let at = Instant::now();
        let press = |clicks: &mut Clicks, ms: u64| clicks.pressed(at + Duration::from_millis(ms));
        let mut clicks = Clicks::default();
        assert_eq!([0, 400, 500, 900].map(|ms| press(&mut clicks, ms)), [false, true, false, true]);
        let mut slow = Clicks::default();
        assert_eq!([0, 401].map(|ms| press(&mut slow, ms)), [false, false]);
        let mut moved = Clicks::default();
        assert!(!press(&mut moved, 0));
        moved.moved(8.0, 0.0);
        assert!(press(&mut moved, 100));
        assert!(!press(&mut moved, 200));
        moved.moved(17.0, 0.0);
        assert!(!press(&mut moved, 300));
    }

    #[test]
    fn a_message_comes_before_the_frame_rate_for_two_seconds() {
        let now = Instant::now();
        let mut line = Line::default();
        assert_eq!((line.text(now, None), line.text(now, Some(60))), ("".into(), "60 FPS".into()));
        line.say("Saved to slot 3", now);
        assert_eq!(line.text(now + Duration::from_millis(1999), Some(60)), "Saved to slot 3");
        assert!(line.is_saying(now + Duration::from_millis(1999)));
        assert_eq!(line.text(now + MESSAGE, Some(60)), "60 FPS");
        assert!(!line.is_saying(now + MESSAGE));
    }

    #[test]
    fn the_rate_is_worked_out_once_a_second() {
        let now = Instant::now();
        let mut rate = Rate::new(now);
        let at = |n: u64| now + Duration::from_micros(n * 16_667);
        assert_eq!((1..=60).filter(|&n| rate.frame(at(n))).count(), 1);
        assert_eq!(rate.fps, 60);
        rate.restart(now + Duration::from_secs(90));
        assert!(!rate.frame(now + Duration::from_secs(90)));
        assert_eq!(window_title("emu", "Game", rate.fps), "Game - 60 FPS - emu");
    }

    #[test]
    fn slots_go_around_both_ends() {
        assert_eq!((step_slot(0, false), step_slot(9, true)), (9, 0));
        assert_eq!(
            (slot_message(3, true), slot_message(4, false)),
            ("Slot 3".into(), "Slot 4 (empty)".into())
        );
    }
}
