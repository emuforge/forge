//! **A list to pick from**, in the menu's look: rows of text, one of them chosen, and a press
//! that picks it. A front end shows its games with it. Like [`Menu`](crate::Menu), it knows no
//! console, window or files; [`List::render`] draws it and [`List::row_at`] says which row a tap
//! is on.

use crate::Press;

/// What a press did to the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    /// Nothing that anybody else has to do anything about.
    None,
    /// This row was picked.
    Row(usize),
    /// Back was pressed.
    Back,
}

/// A list of rows, each with its text and a shorter one on its right, such as a game and its
/// system.
#[derive(Clone, Debug)]
pub struct List {
    pub(crate) title: String,
    pub(crate) rows: Vec<(String, String)>,
    pub(crate) selected: usize,
    /// Lines under the rows, or in their place when there are none.
    pub(crate) note: Vec<String>,
    pub(crate) hints: &'static str,
    dirty: bool,
}

impl List {
    /// A list with this title and these rows: each one's text, and what is on its right.
    pub fn new(title: &str, rows: Vec<(String, String)>) -> Self {
        Self {
            title: title.to_owned(),
            rows,
            selected: 0,
            note: Vec::new(),
            hints: "A select",
            dirty: true,
        }
    }

    /// Says these lines under the rows, or in their place when there are none.
    pub fn set_note(&mut self, note: Vec<String>) {
        self.note = note;
        self.dirty = true;
    }

    /// Says what the buttons do, at the bottom.
    pub fn set_hints(&mut self, hints: &'static str) {
        self.hints = hints;
        self.dirty = true;
    }

    /// How many rows it has.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether it has no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The row that is chosen. It is 0 when there are none.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Chooses this row, or the last one when there are fewer.
    pub fn select(&mut self, row: usize) {
        let row = row.min(self.rows.len().saturating_sub(1));
        if row != self.selected {
            self.selected = row;
            self.dirty = true;
        }
    }

    /// Whether it has changed since it was last drawn. It says so once.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Makes it be drawn again, as when the window changed.
    pub fn touch(&mut self) {
        self.dirty = true;
    }

    /// The first row that is shown: as many as there is room for, around the chosen one.
    pub(crate) fn first(&self) -> usize {
        (self.selected + 1).saturating_sub(crate::MOST_ROWS)
    }

    /// Does what a press does. Up and down go around the ends, and left and right go a page.
    pub fn press(&mut self, press: Press) -> Picked {
        let count = self.rows.len();
        let page = crate::MOST_ROWS;
        match press {
            Press::Back => return Picked::Back,
            Press::Select if count > 0 => return Picked::Row(self.selected),
            _ if count == 0 => {}
            Press::Up => self.select((self.selected + count - 1) % count),
            Press::Down => self.select((self.selected + 1) % count),
            Press::Left => self.select(self.selected.saturating_sub(page)),
            Press::Right => self.select(self.selected + page),
            _ => {}
        }
        Picked::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Canvas;
    use crate::{HEIGHT, MOST_ROWS, WIDTH};

    fn list(count: usize) -> List {
        let rows = (0..count).map(|i| (format!("Game {i}"), "NES".to_owned())).collect();
        List::new("emuforge", rows)
    }

    #[test]
    fn up_and_down_go_around_and_select_picks_the_chosen_row() {
        let mut list = list(3);
        assert_eq!(list.press(Press::Up), Picked::None);
        assert_eq!(list.selected(), 2);
        assert_eq!(list.press(Press::Down), Picked::None);
        assert_eq!(list.press(Press::Down), Picked::None);
        assert_eq!(list.press(Press::Select), Picked::Row(1));
        assert_eq!(list.press(Press::Back), Picked::Back);
    }

    #[test]
    fn an_empty_list_picks_nothing() {
        let mut list = list(0);
        for press in [Press::Up, Press::Down, Press::Left, Press::Right, Press::Select] {
            assert_eq!(list.press(press), Picked::None);
        }
        assert_eq!(list.press(Press::Back), Picked::Back);
    }

    #[test]
    fn left_and_right_go_a_page_and_stop_at_the_ends() {
        let mut list = list(40);
        list.press(Press::Right);
        assert_eq!(list.selected(), MOST_ROWS);
        list.press(Press::Right);
        list.press(Press::Right);
        assert_eq!(list.selected(), 39);
        list.press(Press::Left);
        assert_eq!(list.selected(), 39 - MOST_ROWS);
    }

    #[test]
    fn a_tap_finds_the_row_that_is_drawn_there() {
        let mut list = list(40);
        list.select(20);
        let (w, h) = (WIDTH * 3, HEIGHT * 3);
        let mut pixels = vec![0; (w * h * 4) as usize];
        let mut canvas = Canvas::new(&mut pixels, w, h).expect("a canvas");
        list.render(&mut canvas);
        // The chosen row is the last one shown, and it is drawn in the chosen colour.
        let first = list.first();
        let (x, y) = (40.0 * 3.0, f64::from(list.row_y(MOST_ROWS - 1) + 4) * 3.0);
        assert_eq!(list.row_at(w, h, (x, y)), Some(first + MOST_ROWS - 1));
        assert_eq!(list.row_at(w, h, (x, 2.0)), None);
        let row = list.row_at(w, h, (x, f64::from(list.row_y(0) + 4) * 3.0));
        assert_eq!(row, Some(first));
    }
}
