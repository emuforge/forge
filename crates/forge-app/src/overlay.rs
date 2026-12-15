//! What is over the picture: the menu, or a line. It is drawn only when it changes.

use forge_menu::canvas::Canvas;
use forge_menu::{Menu, draw_line};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum What {
    #[default]
    Nothing,
    Menu,
    Line(String),
}

/// What has to be done about the image over the picture.
#[derive(Debug, PartialEq, Eq)]
pub enum Change<'a> {
    /// Nothing: it is the same as before.
    None,
    /// It is gone.
    Hide,
    /// This is the new one, and its size.
    Show(&'a [u8], (u32, u32)),
}

/// Keeps the image over the picture.
#[derive(Debug, Default)]
pub struct Overlay {
    what: What,
    size: (u32, u32),
    pixels: Vec<u8>,
}

impl Overlay {
    /// Draws the menu if it is open, or else this line, when that or the image's size has
    /// changed since the last time.
    pub fn update(&mut self, menu: &mut Menu, line: &str, size: (u32, u32)) -> Change<'_> {
        let is_menu = menu.is_open();
        let dirty = is_menu && menu.take_dirty();
        let same_what = match &self.what {
            What::Menu => is_menu,
            What::Nothing => !is_menu && line.is_empty(),
            What::Line(prev) => !is_menu && prev == line,
        };
        if same_what && !dirty && (size == self.size || matches!(self.what, What::Nothing)) {
            return Change::None;
        }
        self.what = if is_menu {
            What::Menu
        } else if line.is_empty() {
            What::Nothing
        } else {
            What::Line(line.to_owned())
        };
        self.size = size;
        if self.what == What::Nothing {
            return Change::Hide;
        }
        self.pixels.resize(size.0 as usize * size.1 as usize * 4, 0);
        if let Some(mut canvas) = Canvas::new(&mut self.pixels, size.0, size.1) {
            match &self.what {
                What::Line(line) => draw_line(&mut canvas, line),
                _ => menu.render(&mut canvas),
            }
        }
        Change::Show(&self.pixels, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_menu::{Press, Row};

    #[test]
    fn it_is_drawn_only_when_it_changes() {
        let items = [("Resume", Row::Resume), ("Controls", Row::Controls)];
        let mut menu = Menu::new("test", &items, &[]);
        let mut overlay = Overlay::default();
        let (size, larger) = ((640, 480), (960, 720));
        let mut step = |menu: &mut Menu, line: &str, size| match overlay.update(menu, line, size) {
            Change::None => "none",
            Change::Hide => "hide",
            Change::Show(pixels, (w, h)) => {
                assert_eq!(pixels.len(), (w * h * 4) as usize);
                "show"
            }
        };
        assert_eq!(step(&mut menu, "", size), "none");
        assert_eq!(step(&mut menu, "", larger), "none", "nothing has no size");
        assert_eq!(["60 FPS"; 2].map(|line| step(&mut menu, line, size)), ["show", "none"]);
        assert_eq!(step(&mut menu, "60 FPS", larger), "show");
        menu.open();
        assert_eq!([(); 2].map(|()| step(&mut menu, "60 FPS", larger)), ["show", "none"]);
        menu.press(Press::Down);
        assert_eq!(step(&mut menu, "61 FPS", larger), "show");
        assert_eq!(step(&mut menu, "62 FPS", larger), "none", "the line is not seen");
        menu.close();
        assert_eq!([(); 2].map(|()| step(&mut menu, "", larger)), ["hide", "none"]);
    }
}
