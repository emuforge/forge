//! **The names of what a gamepad and a keyboard have**, for the mapping of a console's controls
//! ([`crate::standalone::Controls`]): those of gilrs and winit, and in a browser, which neither is
//! in, the same ones.

#[cfg(not(target_family = "wasm"))]
pub use gilrs::{Axis as PadAxis, Button as PadButton};
#[cfg(not(target_family = "wasm"))]
pub use winit::keyboard::KeyCode;

#[cfg(target_family = "wasm")]
pub use in_a_browser::{KeyCode, PadAxis, PadButton};

#[cfg(target_family = "wasm")]
mod in_a_browser {
    /// A gamepad's button, by position.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[allow(missing_docs, reason = "they are gilrs' names")]
    pub enum PadButton {
        South,
        East,
        North,
        West,
        LeftTrigger,
        LeftTrigger2,
        RightTrigger,
        RightTrigger2,
        Select,
        Start,
        Mode,
        LeftThumb,
        RightThumb,
        DPadUp,
        DPadDown,
        DPadLeft,
        DPadRight,
        Unknown,
    }

    /// An axis of a gamepad's sticks.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[allow(missing_docs, reason = "they are gilrs' names")]
    pub enum PadAxis {
        LeftStickX,
        LeftStickY,
        RightStickX,
        RightStickY,
    }

    /// A key, by where it is. The names are also a browser's (`KeyboardEvent.code`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[allow(missing_docs, reason = "they are winit's names")]
    pub enum KeyCode {
        KeyA,
        KeyB,
        KeyC,
        KeyD,
        KeyE,
        KeyF,
        KeyG,
        KeyH,
        KeyI,
        KeyJ,
        KeyK,
        KeyL,
        KeyM,
        KeyN,
        KeyO,
        KeyP,
        KeyQ,
        KeyR,
        KeyS,
        KeyT,
        KeyU,
        KeyV,
        KeyW,
        KeyX,
        KeyY,
        KeyZ,
        Digit0,
        Digit1,
        Digit2,
        Digit3,
        Digit4,
        Digit5,
        Digit6,
        Digit7,
        Digit8,
        Digit9,
        ArrowUp,
        ArrowDown,
        ArrowLeft,
        ArrowRight,
        Enter,
        Backspace,
        Space,
        ShiftLeft,
        ShiftRight,
        ControlLeft,
        ControlRight,
        AltRight,
        Comma,
        Period,
        Slash,
        Semicolon,
        Quote,
        BracketLeft,
        BracketRight,
        Minus,
        Equal,
        Numpad0,
        Numpad1,
        Numpad2,
        Numpad3,
        Numpad4,
        Numpad5,
        Numpad6,
        Numpad7,
        Numpad8,
        Numpad9,
        NumpadEnter,
        NumpadAdd,
        NumpadSubtract,
        NumpadMultiply,
        NumpadDivide,
        NumpadDecimal,
        Backquote,
        Backslash,
        Insert,
        Delete,
        Home,
        End,
        PageUp,
        PageDown,
        AltLeft,
        Escape,
        Tab,
        CapsLock,
        F1,
        F2,
        F3,
        F4,
        F5,
        F6,
        F7,
        F8,
        F9,
        F10,
        F11,
        F12,
    }
}

/// **What is read of a gamepad**, in gilrs' names, whatever reads it: gilrs, or the app's own
/// gamepads on Android, which gilrs does not have.
pub trait PadRead {
    /// Whether the button is held.
    fn is_pressed(&self, button: PadButton) -> bool;
    /// Where the axis is, from -1 to 1 (up and right are above 0).
    fn value(&self, axis: PadAxis) -> f32;
    /// How far the button is pressed, from 0 to 1.
    fn pressure(&self, button: PadButton) -> f32;
}

#[cfg(not(target_family = "wasm"))]
impl PadRead for gilrs::Gamepad<'_> {
    fn is_pressed(&self, button: PadButton) -> bool {
        gilrs::Gamepad::is_pressed(self, button)
    }

    fn value(&self, axis: PadAxis) -> f32 {
        gilrs::Gamepad::value(self, axis)
    }

    fn pressure(&self, button: PadButton) -> f32 {
        self.button_data(button).map_or(0.0, gilrs::ev::state::ButtonData::value)
    }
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

#[cfg(test)]
mod tests {
    use winit::keyboard::ModifiersState;

    use super::*;
    use crate::basics::action;

    #[test]
    fn no_key_is_both_the_app_s_and_the_game_s_or_two_of_the_pad_s() {
        let mut seen = std::collections::HashSet::new();
        for (key, name) in BUTTONS.iter().chain(&STICKS) {
            assert!(seen.insert(key), "{key:?}");
            assert_eq!(action(*key, ModifiersState::empty()), None);
            assert!(standard_keys(name).contains(key));
        }
    }
}
