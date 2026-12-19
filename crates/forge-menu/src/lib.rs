//! The menu overlay: what presses do to it, and its picture.
//!
//! Its rows are data that it is given, and it knows no console. It has no clock, window or
//! files: the time that passes is given to it ([`Menu::tick`]), as it is to [`Navigator`].
//!
//! **No text is drawn outside its place.** A label or a value that does not fit is cut, with
//! `..` where more is. The chosen row's text scrolls sideways, slowly and with a pause at each
//! end, so that all of it can be read. What fits is drawn as it always was. It is xbemu's menu, dot for dot: its layout, font and canvas are from xbemu's commit
//! 1b98463. `font.rs` says where the font is from: it is in the public domain.
#![forbid(unsafe_code)]

pub mod canvas;
pub mod font;
mod input;
mod list;
mod render;

use std::time::Duration;

pub use input::{Navigator, Press, nav, stick_nav};
pub use list::{List, Picked};
pub use render::{HEIGHT, MOST_ROWS, WIDTH, canvas_size, draw_line};

/// How many savestate slots there are.
pub const SLOTS: usize = 10;

/// The values of a setting. They are numbers here, and shown as this says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Values {
    /// Off (0) or on (1).
    Toggle,
    /// One of these, by its place in the list.
    Choice(&'static [&'static str]),
    /// A number from the first to the second in steps of the third, with this after it.
    Range(i32, i32, i32, &'static str),
    /// Choices of the console's own, and then the files that the player put in a folder: one
    /// of them, by its place in both lists ([`Files`]).
    Files(Files),
}

/// **Choices of the console's own, and then the player's files in a folder,** such as palettes.
/// The console names the choices and the folder ([`Files::new`]). The app finds the files when it
/// opens a game, and puts them after the choices, by name. Until then there are only the choices.
/// They are data, such as palettes, and never code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Files {
    /// The console's own choices, which come first.
    pub choices: &'static [&'static str],
    /// The folder: a plain name, in the app's data folder, until the app finds the files. Then
    /// the whole path of it.
    pub folder: &'static str,
    /// The names of the files that were found in it, after the choices.
    pub found: &'static [&'static str],
}

impl Files {
    /// These choices, and then the files in this folder of the app's data folder.
    #[must_use]
    pub const fn new(choices: &'static [&'static str], folder: &'static str) -> Self {
        Self { choices, folder, found: &[] }
    }

    /// How many there are, the choices and the files.
    #[must_use]
    pub const fn len(self) -> usize {
        self.choices.len() + self.found.len()
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// The name of a value: a choice's, or a file's.
    #[must_use]
    pub fn name(self, value: i32) -> Option<&'static str> {
        let at = usize::try_from(value).ok()?;
        self.choices.get(at).or_else(|| self.found.get(at - self.choices.len())).copied()
    }

    /// **The file that a value is,** with its whole path, or None for one of the console's own
    /// choices.
    #[must_use]
    pub fn path(self, value: i32) -> Option<std::path::PathBuf> {
        let at = usize::try_from(value).ok()?.checked_sub(self.choices.len())?;
        self.found.get(at).map(|name| std::path::Path::new(self.folder).join(name))
    }
}

impl Values {
    fn ends(self) -> (i32, i32, i32) {
        match self {
            Self::Toggle => (0, 1, 1),
            Self::Choice(names) => (0, names.len() as i32 - 1, 1),
            Self::Range(first, last, step, _) => (first, last, step),
            Self::Files(files) => (0, files.len() as i32 - 1, 1),
        }
    }

    /// The names of all of its values, for a choice or files; None for the others.
    #[must_use]
    pub fn names(self) -> Option<Vec<&'static str>> {
        match self {
            Self::Choice(names) => Some(names.to_vec()),
            Self::Files(files) => Some(files.choices.iter().chain(files.found).copied().collect()),
            Self::Toggle | Self::Range(..) => None,
        }
    }

    /// The value one step up or down: from one between two steps, to the next of them. At an end it
    /// stays, or goes on from the other end.
    pub fn step(self, value: i32, up: bool, wrap: bool) -> i32 {
        let (first, last, step) = self.ends();
        let value = value.clamp(first, last);
        match (self, up) {
            (Self::Toggle, _) => 1 - value,
            (_, true) if value == last && wrap => first,
            (_, true) => (value - (value - first) % step + step).min(last),
            (_, false) if value == first && wrap => last,
            (_, false) => (value - 1 - (value - first - 1) % step).max(first),
        }
    }

    /// Whether it is a volume, which a menu shows as a slider.
    #[must_use]
    pub fn is_volume(self, id: &str) -> bool {
        matches!(self, Self::Range(..)) && (id == "volume" || id.ends_with("_volume"))
    }

    /// How many letters [`Values::show`] has for a value. It allocates nothing.
    pub fn shown_len(self, value: i32) -> usize {
        let (first, last, _) = self.ends();
        let value = value.clamp(first, last);
        match self {
            Self::Toggle => {
                if value != 0 {
                    2
                } else {
                    3
                }
            }
            Self::Choice(names) => names[value as usize].chars().count(),
            Self::Files(files) => files.name(value).unwrap_or_default().chars().count(),
            Self::Range(_, _, _, unit) => {
                let digits = value.unsigned_abs().checked_ilog10().unwrap_or(0) as usize + 1;
                digits + usize::from(value < 0) + unit.chars().count()
            }
        }
    }

    /// How a value is shown.
    pub fn show(self, value: i32) -> String {
        let (first, last, _) = self.ends();
        let value = value.clamp(first, last);
        match self {
            Self::Toggle => if value != 0 { "On" } else { "Off" }.to_owned(),
            Self::Choice(names) => names[value as usize].to_owned(),
            Self::Files(files) => files.name(value).unwrap_or_default().to_owned(),
            Self::Range(_, _, _, unit) => format!("{value}{unit}"),
        }
    }
}

/// What a row of the menu does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// Closes the menu.
    Resume,
    /// Opens the savestates.
    Slots,
    /// Opens the controls.
    Controls,
    /// Opens how the game is played: what each control does in it ([`Menu::set_hints`]).
    Hints,
    /// Changes a setting, which has this number.
    Setting(usize, Values),
    /// Shows information, which has this number. It cannot be selected.
    Info(usize),
    /// Asks this question first, and then reports this number.
    Ask(usize, &'static str),
}

/// A row of the menu, with its text.
pub type Item = (&'static str, Row);

/// A button of the console: its name, and what it is on a gamepad and on the keyboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Control {
    /// The button's name.
    pub name: String,
    /// What it is on a gamepad, and on the keyboard.
    pub is: [String; 2],
}

/// A savestate slot that has a state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    /// When it was saved, such as "5 min ago".
    pub when: String,
    /// Its picture: its width and height, and four bytes for each dot.
    pub picture: (u32, u32, Vec<u8>),
}

/// What a press did that somebody else has to do something about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing.
    None,
    /// The menu is closed: the game goes on.
    Closed,
    /// This setting has this value now.
    Changed(usize, i32),
    /// Save the state in this slot. The menu is closed.
    Save(usize),
    /// Load this slot's state. The menu is closed.
    Load(usize),
    /// What was asked was answered with yes. The menu is closed.
    Do(usize),
    /// The next button pressed is to be this control, on a gamepad (0) or the keyboard (1).
    /// [`Menu::heard`] says that it is done.
    Listen(usize, usize),
    /// All controls go back to their defaults.
    DefaultControls,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Main,
    /// What is asked, its number, and whether yes is chosen.
    Ask(&'static str, usize, bool),
    Slots(usize),
    /// The row, the column, and whether it waits for a button.
    Controls(usize, usize, bool),
    Hints,
}

/// The menu.
#[derive(Clone, Debug)]
pub struct Menu {
    title: String,
    /// Two lines under the rows: what they are, and what they say.
    status: [(&'static str, String); 2],
    fps: u32,
    items: Vec<Item>,
    /// The settings' values, by their numbers.
    values: Vec<i32>,
    /// The settings that need a restart, by their numbers.
    restarts: Vec<usize>,
    info: Vec<String>,
    /// Settings that are shown at the top of the controls, such as what is plugged into a controller: rows of [`Row::Setting`].
    pads: Vec<Item>,
    controls: Vec<Control>,
    /// How the game is played: a control and what it does, a line each.
    hints: Vec<(String, String)>,
    slots: [Option<Slot>; SLOTS],
    /// What is said under the savestates.
    slots_note: &'static str,
    /// The display width-for-height of the slot pictures, or `None` to use each picture's own dot size.
    slots_shape: Option<f64>,
    selected: usize,
    page: Option<Page>,
    dirty: bool,
    scroll: Scroll,
}

/// How long the chosen row's text that does not fit waits at each end, and for each letter.
const PAUSE: Duration = Duration::from_millis(1500);
const STEP: Duration = Duration::from_millis(200);

/// How far the chosen row's text that does not fit has scrolled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Scroll {
    /// What it is for: the page, the row and its value. Another starts again.
    on: (Option<Page>, usize, i32),
    /// How many letters it has moved.
    at: usize,
    waited: Duration,
}

impl Menu {
    /// A closed menu of these rows, for the emulator with this name. The first is not
    /// information. [`MOST_ROWS`] are seen at once, and the page scrolls when there are more.
    pub fn new(title: &str, items: &[Item], values: &[i32]) -> Self {
        assert!(items.first().is_none_or(|i| selectable(i.1)), "the first row is information");
        Self {
            title: title.to_owned(),
            status: Default::default(),
            fps: 0,
            items: items.to_vec(),
            values: values.to_vec(),
            restarts: Vec::new(),
            info: Vec::new(),
            pads: Vec::new(),
            controls: Vec::new(),
            hints: Vec::new(),
            slots: Default::default(),
            slots_note: "",
            slots_shape: None,
            selected: 0,
            page: None,
            dirty: true,
            scroll: Scroll::default(),
        }
    }

    /// Whether it is open. The game is paused then.
    pub fn is_open(&self) -> bool {
        self.page.is_some()
    }

    /// Whether it waits for a button: the control, and 0 for a gamepad or 1 for the keyboard.
    pub fn listens(&self) -> Option<(usize, usize)> {
        match self.page {
            Some(Page::Controls(row, column, true)) => Some((row - self.pads.len(), column)),
            _ => None,
        }
    }

    /// Whether it has changed since it was last drawn. It says so once.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Opens it on the main page, remembering the last selected row (starting at row 0).
    pub fn open(&mut self) {
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        self.go(Some(Page::Main));
    }

    /// Closes it.
    pub fn close(&mut self) {
        self.go(None);
    }

    /// Follows a setting that something else has changed.
    pub fn set_value(&mut self, setting: usize, value: i32) {
        self.values[setting] = value;
        self.dirty = true;
    }

    /// Sets which settings only change at the next start. They are marked.
    pub fn set_restarts(&mut self, settings: &[usize]) {
        self.restarts = settings.to_vec();
        self.dirty = true;
    }

    /// Sets the information, by its numbers.
    pub fn set_info(&mut self, info: Vec<String>) {
        self.dirty |= self.info != info;
        self.info = info;
    }

    /// Sets the two lines under the rows. What they are has up to six letters.
    pub fn set_status(&mut self, status: [(&'static str, String); 2]) {
        self.dirty |= self.status != status;
        self.status = status;
    }

    /// Sets the frame rate that the game ran at.
    pub fn set_fps(&mut self, fps: u32) {
        self.dirty |= self.fps != fps;
        self.fps = fps;
    }

    /// **Settings shown at the top of the controls** (rows of [`Row::Setting`], such as what is plugged into each controller), and not
    /// on the main page. Left and Right change them, as on the main page.
    pub fn set_control_settings(&mut self, items: Vec<Item>) {
        assert!(items.iter().all(|item| matches!(item.1, Row::Setting(..))), "only settings");
        self.pads = items;
        self.dirty = true;
    }

    /// Follows the controls.
    pub fn set_controls(&mut self, controls: Vec<Control>) {
        self.controls = controls;
        self.dirty = true;
    }

    /// Sets how the game is played: a control and what it does in this game, a line each, such
    /// as `("R2 or A", "gas")`. With any, a "How to play" row comes before "Controls" (or
    /// last) and opens a page of them, of which [`MOST_ROWS`] are shown. Without, there is no
    /// such row.
    pub fn set_hints(&mut self, hints: Vec<(String, String)>) {
        let row = self.items.iter().position(|(_, row)| *row == Row::Hints);
        match (row, hints.is_empty()) {
            (Some(at), true) => {
                self.items.remove(at);
                if self.selected >= at && self.selected > 0 {
                    self.selected -= 1;
                }
            }
            (None, false) => {
                let at = self
                    .items
                    .iter()
                    .position(|(_, row)| *row == Row::Controls)
                    .unwrap_or(self.items.len());
                self.items.insert(at, ("How to play", Row::Hints));
                if self.selected >= at && at > 0 {
                    self.selected += 1;
                }
            }
            _ => {}
        }
        if self.page == Some(Page::Hints) && hints.is_empty() {
            self.page = Some(Page::Main);
        }
        self.hints = hints;
        self.dirty = true;
    }

    /// Follows the savestates, with something to say about them.
    pub fn set_slots(&mut self, slots: [Option<Slot>; SLOTS], note: &'static str) {
        self.slots = slots;
        self.slots_note = note;
        self.dirty = true;
    }

    /// Sets the display width-for-height used to draw slot previews, for consoles whose dots are not square (such as 640 by 240 on a
    /// 4:3 television). `None` uses each picture's own dot ratio.
    pub fn set_slots_shape(&mut self, shape: Option<f64>) {
        let shape = shape.filter(|s| s.is_finite() && *s > 0.0);
        if self.slots_shape != shape {
            self.slots_shape = shape;
            self.dirty = true;
        }
    }

    /// Lets time pass, and says whether the menu has to be drawn again: the chosen row's text
    /// that does not fit scrolls by one letter at a time, and waits at each end. It allocates
    /// nothing, and does nothing while all of it fits.
    pub fn tick(&mut self, elapsed: Duration) -> bool {
        let value = match self.items.get(self.selected) {
            Some((_, Row::Setting(setting, _))) => self.values[*setting],
            _ => 0,
        };
        let on = (self.page, self.selected, value);
        if self.scroll.on != on {
            self.scroll = Scroll { on, ..Scroll::default() };
        }
        let last = self.scroll_end();
        if last == 0 {
            return false;
        }
        let scroll = &mut self.scroll;
        scroll.waited += elapsed;
        let wait = if scroll.at == 0 || scroll.at >= last { PAUSE } else { STEP };
        if scroll.waited < wait {
            return false;
        }
        scroll.waited = Duration::ZERO;
        scroll.at = if scroll.at >= last { 0 } else { scroll.at + 1 };
        self.dirty = true;
        true
    }

    /// It no longer waits for a button: there was one, or it was given up.
    pub fn heard(&mut self) {
        if let Some(Page::Controls(row, column, true)) = self.page {
            self.go(Some(Page::Controls(row, column, false)));
        }
    }

    fn go(&mut self, page: Option<Page>) {
        self.page = page;
        self.dirty = true;
    }

    fn finish(&mut self, outcome: Outcome) -> Outcome {
        self.close();
        outcome
    }

    /// Does what a press does.
    pub fn press(&mut self, press: Press) -> Outcome {
        let Some(page) = self.page else { return Outcome::None };
        if self.listens().is_some() {
            return Outcome::None;
        }
        if press == Press::Close {
            return self.finish(Outcome::Closed);
        }
        match page {
            Page::Main => self.press_main(press),
            Page::Ask(question, number, yes) => {
                match press {
                    Press::Left => self.go(Some(Page::Ask(question, number, false))),
                    Press::Right => self.go(Some(Page::Ask(question, number, true))),
                    Press::Select if yes => return self.finish(Outcome::Do(number)),
                    Press::Select | Press::Back => self.go(Some(Page::Main)),
                    _ => {}
                }
                Outcome::None
            }
            Page::Slots(slot) => {
                match press {
                    Press::Up | Press::Down => {
                        self.go(Some(Page::Slots(next(slot, SLOTS, press == Press::Down))));
                    }
                    Press::Select if self.slots[slot].is_some() => {
                        return self.finish(Outcome::Load(slot));
                    }
                    Press::Save => return self.finish(Outcome::Save(slot)),
                    Press::Back => self.go(Some(Page::Main)),
                    _ => {}
                }
                Outcome::None
            }
            Page::Controls(row, column, _) => self.press_controls(press, row, column),
            Page::Hints => {
                if matches!(press, Press::Select | Press::Back) {
                    self.go(Some(Page::Main));
                }
                Outcome::None
            }
        }
    }

    fn press_main(&mut self, press: Press) -> Outcome {
        let row = self.items[self.selected].1;
        match (press, row) {
            (Press::Up | Press::Down, _) => {
                // Information is skipped. The first row never is, so this ends.
                loop {
                    self.selected = next(self.selected, self.items.len(), press == Press::Down);
                    if selectable(self.items[self.selected].1) {
                        break;
                    }
                }
                self.dirty = true;
            }
            (Press::Back, _) | (Press::Select, Row::Resume) => {
                return self.finish(Outcome::Closed);
            }
            (Press::Left | Press::Right | Press::Select, Row::Setting(setting, values)) => {
                let before = self.values[setting];
                let select = press == Press::Select;
                let after = values.step(before, press != Press::Left, select);
                if after != before {
                    self.set_value(setting, after);
                    return Outcome::Changed(setting, after);
                }
            }
            (Press::Select, Row::Slots) => self.go(Some(Page::Slots(0))),
            (Press::Select, Row::Controls) => self.go(Some(Page::Controls(0, 0, false))),
            (Press::Select, Row::Hints) => self.go(Some(Page::Hints)),
            (Press::Select, Row::Ask(number, question)) => {
                self.go(Some(Page::Ask(question, number, false)));
            }
            _ => {}
        }
        Outcome::None
    }

    /// The settings come first, then the controls, and the row after the last control puts back the defaults.
    fn press_controls(&mut self, press: Press, row: usize, column: usize) -> Outcome {
        let pads = self.pads.len();
        let defaults = pads + self.controls.len();
        if let Some(&(_, Row::Setting(setting, values))) = self.pads.get(row) {
            let select = press == Press::Select;
            if matches!(press, Press::Left | Press::Right | Press::Select) {
                let before = self.values[setting];
                let after = values.step(before, press != Press::Left, select);
                if after != before {
                    self.set_value(setting, after);
                    return Outcome::Changed(setting, after);
                }
                return Outcome::None;
            }
        }
        match press {
            Press::Up | Press::Down => {
                let row = next(row, defaults + 1, press == Press::Down);
                self.go(Some(Page::Controls(row, column, false)));
            }
            Press::Left => self.go(Some(Page::Controls(row, 0, false))),
            Press::Right => self.go(Some(Page::Controls(row, 1, false))),
            Press::Back => self.go(Some(Page::Main)),
            Press::Select if row == defaults => return Outcome::DefaultControls,
            Press::Select => {
                self.go(Some(Page::Controls(row, column, true)));
                return Outcome::Listen(row - pads, column);
            }
            _ => {}
        }
        Outcome::None
    }
}

fn selectable(row: Row) -> bool {
    !matches!(row, Row::Info(_))
}

/// The next row, or the one before, around both ends.
fn next(at: usize, count: usize, down: bool) -> usize {
    (at + if down { 1 } else { count - 1 }) % count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_between_two_steps_goes_to_the_next_one() {
        let volume = Values::Range(0, 100, 5, "%");
        let step = |value, up| volume.step(value, up, false);
        assert_eq!((step(43, true), step(43, false)), (45, 40));
        assert_eq!((step(45, true), step(45, false)), (50, 40));
        assert_eq!((step(98, true), step(2, false)), (100, 0));
        assert_eq!((step(100, true), step(0, false)), (100, 0));
        let from = Values::Range(25, 100, 25, "%");
        assert_eq!((from.step(50, true, false), from.step(50, false, false)), (75, 25));
    }

    #[test]
    fn files_come_after_the_choices_and_only_they_have_a_path() {
        let files = Files {
            found: &["a.pal", "b.pal"],
            folder: "/data/palettes",
            ..Files::new(&["One", "Two"], "palettes")
        };
        let values = Values::Files(files);
        assert_eq!(values.names().unwrap(), ["One", "Two", "a.pal", "b.pal"]);
        assert_eq!(
            (values.show(1), values.show(3), values.shown_len(2)),
            ("Two".into(), "b.pal".into(), 5)
        );
        assert_eq!(values.step(3, true, true), 0);
        assert_eq!(files.path(1), None);
        assert_eq!(files.path(2), Some(std::path::PathBuf::from("/data/palettes/a.pal")));
        assert_eq!((files.path(4), files.name(-1)), (None, None));
        // Before the files are found, there are only the choices
        assert_eq!(Values::Files(Files::new(&["One", "Two"], "palettes")).step(1, true, false), 1);
    }

    const ITEMS: [Item; 6] = [
        ("Resume", Row::Resume),
        ("Save states", Row::Slots),
        ("Controls", Row::Controls),
        ("Volume", Row::Setting(0, Values::Range(0, 100, 5, "%"))),
        ("Shape", Row::Setting(1, Values::Choice(&["TV", "Square"]))),
        ("Quit", Row::Ask(7, "Quit?")),
    ];

    fn menu() -> Menu {
        let mut menu = Menu::new("test", &ITEMS, &[95, 0]);
        menu.set_controls(vec![Control::default(); 2]);
        menu.open();
        menu
    }

    fn select(menu: &mut Menu, row: usize) {
        (0..row).for_each(|_| assert_eq!(menu.press(Press::Down), Outcome::None));
    }

    #[test]
    fn the_length_of_a_value_is_that_of_what_is_shown() {
        let all = [
            Values::Toggle,
            Values::Choice(&["4:3", "Intel(R) Arc(tm)", "Région™"]),
            Values::Range(-120, 1000, 1, "%"),
            Values::Range(0, 9, 1, ""),
        ];
        for values in all {
            for value in -130..1010 {
                assert_eq!(values.shown_len(value), values.show(value).chars().count(), "{value}");
            }
        }
    }

    #[test]
    fn it_opens_at_the_first_row_then_remembers_the_last_selected_row() {
        for press in [Press::Select, Press::Back, Press::Close] {
            let mut menu = menu();
            assert_eq!(menu.press(press), Outcome::Closed);
            assert!(!menu.is_open());
            assert_eq!(menu.press(Press::Down), Outcome::None);
        }
        let mut menu = menu();
        select(&mut menu, 3);
        menu.close();
        menu.open();
        assert_eq!(menu.press(Press::Right), Outcome::Changed(0, 100));
    }

    #[test]
    fn left_and_right_stop_at_the_ends_and_select_goes_around() {
        let mut menu = menu();
        select(&mut menu, 3);
        assert_eq!(menu.press(Press::Right), Outcome::Changed(0, 100));
        assert_eq!(menu.press(Press::Right), Outcome::None);
        assert_eq!(menu.press(Press::Select), Outcome::Changed(0, 0));
        assert_eq!(menu.press(Press::Left), Outcome::None);
        menu.press(Press::Down);
        assert_eq!(menu.press(Press::Select), Outcome::Changed(1, 1));
        assert_eq!(menu.press(Press::Select), Outcome::Changed(1, 0));
    }

    #[test]
    fn hints_add_a_row_before_the_controls_that_opens_them_and_none_removes_it() {
        let mut menu = menu();
        let hints = vec![("R2 or A".to_owned(), "gas".to_owned())];
        menu.set_hints(hints.clone());
        menu.set_hints(hints);
        let rows: Vec<Row> = menu.items.iter().map(|item| item.1).collect();
        assert_eq!(&rows[..4], [Row::Resume, Row::Slots, Row::Hints, Row::Controls]);
        select(&mut menu, 2);
        assert_eq!(menu.press(Press::Select), Outcome::None);
        assert_eq!(menu.page, Some(Page::Hints));
        assert_eq!(menu.press(Press::Down), Outcome::None);
        assert_eq!(menu.press(Press::Back), Outcome::None);
        assert_eq!(menu.page, Some(Page::Main));
        menu.set_hints(Vec::new());
        assert!(menu.items.iter().all(|item| item.1 != Row::Hints));
        assert_eq!(menu.items[menu.selected].1, Row::Slots);
    }

    #[test]
    fn a_question_starts_at_no() {
        let mut menu = menu();
        assert_eq!(menu.press(Press::Up), Outcome::None, "around to the last row");
        menu.press(Press::Select);
        assert_eq!(menu.press(Press::Select), Outcome::None);
        assert!(menu.is_open());
        menu.press(Press::Select);
        menu.press(Press::Right);
        assert_eq!(menu.press(Press::Select), Outcome::Do(7));
        assert!(!menu.is_open());
    }

    #[test]
    fn an_empty_slot_can_be_saved_and_not_loaded() {
        let mut menu = menu();
        let slots = std::array::from_fn(|i| {
            (i == 9).then(|| Slot { when: "now".into(), picture: (1, 1, vec![0; 4]) })
        });
        menu.set_slots(slots, "");
        select(&mut menu, 1);
        menu.press(Press::Select);
        assert_eq!(menu.press(Press::Select), Outcome::None);
        menu.press(Press::Up);
        assert_eq!(menu.clone().press(Press::Save), Outcome::Save(9));
        assert_eq!(menu.press(Press::Select), Outcome::Load(9));
    }

    #[test]
    fn while_it_waits_for_a_button_no_press_does_anything() {
        let mut menu = menu();
        select(&mut menu, 2);
        menu.press(Press::Select);
        menu.press(Press::Down);
        menu.press(Press::Right);
        assert_eq!(menu.press(Press::Select), Outcome::Listen(1, 1));
        assert_eq!(menu.listens(), Some((1, 1)));
        assert_eq!(menu.press(Press::Close), Outcome::None);
        menu.heard();
        assert_eq!(menu.listens(), None);
        menu.press(Press::Down);
        assert_eq!(menu.press(Press::Select), Outcome::DefaultControls);
        menu.press(Press::Back);
        assert!(menu.is_open(), "back on the main page");
    }

    #[test]
    fn settings_on_the_controls_page_change_with_left_and_right_and_the_controls_keep_their_numbers()
     {
        let mut menu = menu();
        menu.set_control_settings(vec![("Player 1", Row::Setting(1, Values::Choice(&["A", "B"])))]);
        select(&mut menu, 2);
        menu.press(Press::Select);
        let before = menu.values[1];
        assert_eq!(menu.press(Press::Right), Outcome::Changed(1, 1 - before));
        assert_eq!(menu.press(Press::Left), Outcome::Changed(1, before));
        // The first control is below the setting, and is still control 0
        menu.press(Press::Down);
        assert_eq!(menu.press(Press::Select), Outcome::Listen(0, 0));
        assert_eq!(menu.listens(), Some((0, 0)));
    }

    #[test]
    fn information_cannot_be_selected() {
        let items =
            [("Resume", Row::Resume), ("now", Row::Info(0)), ("Quit", Row::Ask(3, "Quit?"))];
        for press in [Press::Down, Press::Up] {
            let mut menu = Menu::new("test", &items, &[]);
            menu.open();
            menu.press(press);
            menu.press(Press::Select);
            menu.press(Press::Right);
            assert_eq!(menu.press(Press::Select), Outcome::Do(3));
        }
    }

    #[test]
    fn it_is_drawn_again_only_after_a_change() {
        let mut menu = menu();
        assert!(menu.take_dirty() && !menu.take_dirty());
        menu.press(Press::Left);
        assert!(!menu.take_dirty(), "there is nothing to the left of Resume");
        menu.press(Press::Down);
        assert!(menu.take_dirty());
    }
}
