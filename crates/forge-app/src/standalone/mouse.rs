//! The mouse, for consoles with devices that it can be: light guns, paddles and the like. What it
//! is to the game is the console's to say.

/// Where the mouse is, and what is pressed on it, for one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pointer {
    /// The dot of the picture that it is at: how far right, and down. It can be beside the
    /// picture. There is none while the mouse is not in the window.
    pub dot: Option<(i32, i32)>,
    /// Whether the left and the right button are held, or were pressed since the last frame,
    /// however short that was.
    pub buttons: [bool; 2],
}

/// What the mouse does in the window.
#[derive(Debug, Default)]
pub struct Mouse {
    /// Where it is in the window, if it is there.
    pub at: Option<(f64, f64)>,
    held: [bool; 2],
    pressed: [bool; 2],
}

impl Mouse {
    /// The left button (0) or the right one (1) is pressed or let go.
    pub fn button(&mut self, button: usize, pressed: bool) {
        self.held[button] = pressed;
        self.pressed[button] |= pressed;
    }

    /// Lets go of the buttons, when nobody may hear of it: the window is not the one in use.
    pub fn let_go(&mut self) {
        self.held = [false; 2];
    }

    /// Forgets what was pressed, as it was the menu's.
    pub fn forget(&mut self) {
        (self.held, self.pressed) = ([false; 2], [false; 2]);
    }

    /// What it does in this frame, when it is at this dot of the picture.
    pub fn frame(&mut self, dot: Option<(i32, i32)>) -> Pointer {
        let pressed = std::mem::take(&mut self.pressed);
        Pointer { dot, buttons: [0, 1].map(|i| pressed[i] || self.held[i]) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_between_two_frames_is_seen_in_one_of_them() {
        let mut mouse = Mouse::default();
        mouse.button(0, true);
        mouse.button(0, false);
        let frames = [(); 2].map(|()| mouse.frame(Some((10, 20))));
        assert_eq!(frames.map(|frame| frame.buttons), [[true, false], [false; 2]]);
        assert_eq!(frames.map(|frame| frame.dot), [Some((10, 20)); 2]);
    }

    #[test]
    fn a_button_is_held_until_it_is_let_go_here_or_in_another_window() {
        let mut mouse = Mouse::default();
        mouse.button(1, true);
        assert_eq!([(); 2].map(|()| mouse.frame(None).buttons), [[false, true]; 2]);
        mouse.let_go();
        assert_eq!(mouse.frame(None).buttons, [false; 2]);
    }

    #[test]
    fn what_was_pressed_in_the_menu_is_forgotten_and_where_it_is_stays() {
        let mut mouse = Mouse { at: Some((1.0, 2.0)), ..Mouse::default() };
        mouse.button(0, true);
        mouse.forget();
        assert_eq!((mouse.frame(None).buttons, mouse.at), ([false; 2], Some((1.0, 2.0))));
    }
}
