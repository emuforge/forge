//! Presses, from what is held on gamepads.

use std::time::Duration;

/// How long a direction is held before it repeats, and how long it is from then on.
const DELAY: Duration = Duration::from_millis(400);
const INTERVAL: Duration = Duration::from_millis(100);

/// Something that the menu understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// To the row above.
    Up,
    /// To the row below.
    Down,
    /// To the left, or the value before.
    Left,
    /// To the right, or the next value.
    Right,
    /// Does what the row does.
    Select,
    /// Back to the page before, or out of the menu.
    Back,
    /// Saves a state in this slot.
    Save,
    /// Out of the menu.
    Close,
}

/// What can be held, as bits. They are in the order of [`Press`].
pub mod nav {
    /// Up.
    pub const UP: u8 = 1;
    /// Down.
    pub const DOWN: u8 = 2;
    /// Left.
    pub const LEFT: u8 = 4;
    /// Right.
    pub const RIGHT: u8 = 8;
    /// Select.
    pub const SELECT: u8 = 16;
    /// Back.
    pub const BACK: u8 = 32;
    /// Save.
    pub const SAVE: u8 = 64;
    /// Close.
    pub const CLOSE: u8 = 128;
    /// Those that repeat while they are held.
    pub(super) const DIRECTIONS: u8 = 15;
}

/// How far a stick is moved to count, and how far back for it to end. The second is less, so
/// that a stick near the first does not flicker.
const STICK_ON: f32 = 20000.0 / 32768.0;
const STICK_OFF: f32 = 12000.0 / 32768.0;

/// What a stick holds ([`nav`]), from -1 to 1 to the right and up. `before` is what it held. It
/// points one way at a time, so that it does not change the row and its value together.
pub fn stick_nav(x: f32, y: f32, before: u8) -> u8 {
    [(nav::UP, y, x), (nav::DOWN, -y, x), (nav::LEFT, -x, y), (nav::RIGHT, x, y)]
        .into_iter()
        .filter(|&(bit, along, across)| {
            let far = if before & bit != 0 { STICK_OFF } else { STICK_ON };
            along >= far && along >= across.abs()
        })
        .fold(0, |all, (bit, ..)| all | bit)
}

const PRESSES: [Press; 8] = [
    Press::Up,
    Press::Down,
    Press::Left,
    Press::Right,
    Press::Select,
    Press::Back,
    Press::Save,
    Press::Close,
];

/// Makes presses of what is held. It is told that all the time, also while the menu is closed,
/// so that a button that was held when it opened is not a press.
#[derive(Clone, Copy, Debug, Default)]
pub struct Navigator {
    held: u8,
    /// The direction that repeats, and how long until it does.
    direction: u8,
    wait: Duration,
}

impl Navigator {
    /// Says what is held ([`nav`]), and how long it is since this was last called.
    pub fn update(&mut self, held: u8, since: Duration) -> Option<Press> {
        let new = held & !self.held;
        self.held = held;
        let mut pressed = 0;
        if new & nav::DIRECTIONS != 0 {
            self.direction = lowest(new & nav::DIRECTIONS);
            self.wait = DELAY;
            pressed = self.direction;
        } else if held & self.direction == 0 {
            self.direction = 0;
        } else if since < self.wait {
            self.wait -= since;
        } else {
            self.wait = INTERVAL;
            pressed = self.direction;
        }
        // A button comes before a direction.
        let buttons = new & !nav::DIRECTIONS;
        if buttons != 0 {
            pressed = lowest(buttons);
        }
        (pressed != 0).then(|| PRESSES[pressed.trailing_zeros() as usize])
    }
}

fn lowest(bits: u8) -> u8 {
    bits & bits.wrapping_neg()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(20);

    #[test]
    fn a_button_is_one_press_however_long_it_is_held() {
        let mut n = Navigator::default();
        assert_eq!(n.update(nav::SELECT, FRAME), Some(Press::Select));
        assert!((0..100).all(|_| n.update(nav::SELECT, FRAME).is_none()));
        assert_eq!(n.update(0, FRAME), None);
        assert_eq!(n.update(nav::CLOSE, FRAME), Some(Press::Close));
    }

    #[test]
    fn a_direction_repeats_after_a_while_until_it_is_let_go() {
        let mut n = Navigator::default();
        let presses = (0..40).filter(|_| n.update(nav::DOWN, FRAME) == Some(Press::Down)).count();
        // At 0 ms, at 420 ms, and then about each 120 ms up to 780 ms.
        assert!((4..=5).contains(&presses), "{presses}");
        assert_eq!(n.update(0, Duration::from_secs(9)), None);
        assert_eq!(n.update(nav::UP, FRAME), Some(Press::Up));
    }

    #[test]
    fn a_stick_points_one_way_and_does_not_flicker() {
        assert_eq!(stick_nav(0.5, 0.5, 0), 0);
        assert_eq!(stick_nav(0.9, 0.7, 0), nav::RIGHT);
        assert_eq!(stick_nav(-0.2, -1.0, 0), nav::DOWN);
        assert_eq!((stick_nav(0.0, 0.5, nav::UP), stick_nav(0.0, 0.5, 0)), (nav::UP, 0));
        assert_eq!(stick_nav(0.0, 0.3, nav::UP), 0);
    }

    #[test]
    fn a_long_time_is_not_many_presses() {
        let mut n = Navigator::default();
        n.update(nav::DOWN, FRAME);
        assert_eq!(n.update(nav::DOWN, Duration::from_secs(60)), Some(Press::Down));
        assert_eq!(n.update(nav::DOWN, FRAME), None);
    }
}
