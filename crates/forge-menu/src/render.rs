//! Drawing the menu into a [`Canvas`], and the one line that is shown while it is closed.
//!
//! **The layout and colours are xbemu's, dot for dot**, and a test keeps them so. They are on a
//! grid of [`WIDTH`] by [`HEIGHT`], drawn at the largest whole number of times its size that
//! fits the canvas, in its middle. The canvas has straight alpha: the game is seen through it.

use crate::canvas::{Canvas, Color, TRANSPARENT, text_width};
use crate::font::{GLYPH_H, GLYPH_W};
use crate::{Menu, Page, Row, SLOTS};

/// The grid's width: 40 letters.
pub const WIDTH: u32 = 320;
/// The grid's height: 30 letters.
pub const HEIGHT: u32 = 240;
/// The most rows that the menu shows at once. When there are more, it scrolls.
pub const MOST_ROWS: usize = 16;

const W: i32 = WIDTH as i32;
const H: i32 = HEIGHT as i32;

/// Over the whole picture, so that the paused game recedes.
const DIM: Color = [0, 0, 0, 0x60];
const PANEL: Color = [0x10, 0x14, 0x18, 0xe8];
const BORDER: Color = [0x4c, 0xb0, 0x50, 0xff];
const RULE: Color = [0x48, 0x50, 0x58, 0xff];
const TITLE: Color = [0x8c, 0xe8, 0x70, 0xff];
const TEXT: Color = [0xe8, 0xec, 0xf0, 0xff];
const FAINT: Color = [0x98, 0xa0, 0xa8, 0xff];
const CHOSEN: Color = [0x2c, 0x8c, 0x3c, 0xff];
const CHOSEN_TEXT: Color = [0xff; 4];
const NOTE: Color = [0xff, 0xc4, 0x48, 0xff];
const BOX: Color = [0x18, 0x1c, 0x22, 0xff];
const LINE_BACK: Color = [0, 0, 0, 0xb0];
const LINE_TEXT: Color = [0xf4, 0xf4, 0x60, 0xff];

const PANEL_X: i32 = 8;
const PANEL_Y: i32 = 4;
const PANEL_W: i32 = W - 2 * PANEL_X;
const PANEL_H: i32 = H - 2 * PANEL_Y;
const LEFT: i32 = 16;
const RIGHT: i32 = W - LEFT;
/// Where values end. After it is room for an arrow.
const VALUE_RIGHT: i32 = RIGHT - 2 * GLYPH_W;
const TITLE_Y: i32 = 10;
const ROWS_Y: i32 = 25;
const ROW_H: i32 = 10;
/// What is under the rows does not move with how many there are, so that it is in the same
/// place in every emulator.
const LEGEND_Y: i32 = ROWS_Y + MOST_ROWS as i32 * ROW_H + 3;
const STATUS_Y: i32 = LEGEND_Y + 13;
const STATUS_X: i32 = LEFT + 7 * GLYPH_W;
const FOOTER_Y: i32 = STATUS_Y + 25;
const BOX_W: i32 = 208;
const BOX_H: i32 = 60;
const BUTTON_W: i32 = 64;
const BUTTON_H: i32 = 14;
const SLOT_W: i32 = 136;
/// The height of a row of savestates or controls.
const TALL_ROW_H: i32 = 14;
const PIC_X: i32 = LEFT + SLOT_W + 8;
const PIC_Y: i32 = ROWS_Y + 2;
const PIC_W: i32 = RIGHT - PIC_X;
const PIC_H: i32 = PIC_W * 3 / 4;
/// The columns of the controls, for gamepads and for the keyboard.
const COLUMNS: [i32; 2] = [88, 200];
const COLUMN_W: i32 = 104;

const _: () = assert!(FOOTER_Y + GLYPH_H <= PANEL_Y + PANEL_H - 2);
const _: () = assert!(PIC_Y + SLOTS as i32 * TALL_ROW_H <= LEGEND_Y);

/// How large the canvas is for a picture that is shown at this size: a whole number of times the
/// grid's height (from 2 to 8), and as wide as the picture's shape, but not less than the grid.
/// It is stretched over the picture.
pub fn canvas_size(width: u32, height: u32) -> (u32, u32) {
    let scale = (height / HEIGHT).clamp(2, 8);
    let h = HEIGHT * scale;
    let w = (u64::from(h) * u64::from(width)).checked_div(u64::from(height));
    let w = w.unwrap_or_default().min(8192) as u32;
    (w.max(WIDTH * scale), h)
}

/// The grid's whole-number scale on a canvas, and where it starts.
fn placement(width: u32, height: u32) -> (i32, i32, i32) {
    let scale = (width / WIDTH).min(height / HEIGHT).clamp(1, 1 << 12) as i32;
    let middle = |size: u32, grid: i32| {
        let free = i64::from(size) - i64::from(grid) * i64::from(scale);
        (free / 2).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    };
    (scale, middle(width, W), middle(height, H))
}

/// A canvas that is drawn on in dots of the grid.
struct Painter<'c, 'p> {
    canvas: &'c mut Canvas<'p>,
    scale: i32,
    x0: i32,
    y0: i32,
}

impl<'c, 'p> Painter<'c, 'p> {
    fn new(canvas: &'c mut Canvas<'p>) -> Self {
        let (scale, x0, y0) = placement(canvas.width(), canvas.height());
        Self { canvas, scale, x0, y0 }
    }

    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        let s = self.scale;
        self.canvas.fill_rect(self.x0 + x * s, self.y0 + y * s, w * s, h * s, color);
    }

    fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, fill: Color, border: Color) {
        self.rect(x, y, w, h, border);
        self.rect(x + 1, y + 1, w - 2, h - 2, fill);
    }

    fn text(&mut self, x: i32, y: i32, text: &str, color: Color) {
        let s = self.scale;
        self.canvas.draw_text(self.x0 + x * s, self.y0 + y * s, s, text, color);
    }

    /// Text that ends at `right`. It says where it starts.
    fn text_right(&mut self, right: i32, y: i32, text: &str, color: Color) -> i32 {
        let x = right - text_width(text, 1);
        self.text(x, y, text, color);
        x
    }

    fn text_centered(&mut self, middle: i32, y: i32, text: &str, color: Color) {
        self.text(middle - text_width(text, 1) / 2, y, text, color);
    }

    /// The panel, with what is on every page.
    fn page(&mut self, title: &str, hints: &str, hint_color: Color) {
        self.frame(PANEL_X, PANEL_Y, PANEL_W, PANEL_H, PANEL, BORDER);
        self.text(LEFT, TITLE_Y, title, TITLE);
        self.rect(LEFT, TITLE_Y + 11, RIGHT - LEFT, 1, RULE);
        self.rect(LEFT, FOOTER_Y - 4, RIGHT - LEFT, 1, RULE);
        self.text(LEFT, FOOTER_Y, hints, hint_color);
    }
}

impl Menu {
    /// Draws the menu over the whole canvas, whatever was on it. A closed menu is transparent.
    pub fn render(&self, canvas: &mut Canvas<'_>) {
        let Some(page) = self.page else { return canvas.clear(TRANSPARENT) };
        canvas.clear(DIM);
        let mut p = Painter::new(canvas);
        match page {
            Page::Main => self.render_main(&mut p, "A/Enter select  B/Backspace back"),
            Page::Ask(question, _, yes) => {
                self.render_main(&mut p, "Left/Right  A/Enter accept  B cancel");
                render_question(&mut p, question, yes);
            }
            Page::Slots(slot) => self.render_slots(&mut p, slot),
            Page::Controls(row, column, waits) => {
                self.render_controls(&mut p, row, column, waits);
            }
        }
    }

    fn render_main(&self, p: &mut Painter<'_, '_>, hints: &str) {
        p.page(&self.title, hints, FAINT);
        p.text_right(RIGHT, TITLE_Y, &format!("{} fps", self.fps), FAINT);
        let mut restarts = false;
        // As many as there is room for, around the one that is chosen.
        let first = (self.selected + 1).saturating_sub(MOST_ROWS);
        let shown = self.items.iter().enumerate().skip(first).take(MOST_ROWS);
        for (y, (i, &(label, row))) in (ROWS_Y..).step_by(ROW_H as usize).zip(shown) {
            let chosen = i == self.selected;
            let ink = match (chosen, row) {
                (true, _) => CHOSEN_TEXT,
                (false, Row::Info(_)) => FAINT,
                (false, _) => TEXT,
            };
            if chosen {
                p.rect(PANEL_X + 4, y, PANEL_W - 8, ROW_H, CHOSEN);
            }
            let y = y + 1;
            p.text(LEFT, y, label, ink);
            match row {
                Row::Setting(setting, values) => {
                    if self.restarts.contains(&setting) {
                        restarts = true;
                        p.text(LEFT + text_width(label, 1) + GLYPH_W / 2, y, "*", NOTE);
                    }
                    let value = self.values[setting];
                    let left = p.text_right(VALUE_RIGHT, y, &values.show(value), ink);
                    if chosen && values.step(value, false, false) != value {
                        p.text(left - 2 * GLYPH_W, y, "<", ink);
                    }
                    if chosen && values.step(value, true, false) != value {
                        p.text(RIGHT - GLYPH_W, y, ">", ink);
                    }
                }
                Row::Info(info) => {
                    let value = self.info.get(info).map_or("", String::as_str);
                    p.text_right(VALUE_RIGHT, y, &or_dash(value, 16), ink);
                }
                _ => {}
            }
        }
        if restarts {
            p.text(LEFT, LEGEND_Y, "* applies at next boot", NOTE);
        }
        let count = self.items.len();
        if count > MOST_ROWS {
            let last = first + MOST_ROWS;
            p.text_right(RIGHT, LEGEND_Y, &format!("{}-{last} of {count}", first + 1), FAINT);
        }
        p.rect(LEFT, STATUS_Y - 4, RIGHT - LEFT, 1, RULE);
        let room = ((RIGHT - STATUS_X) / GLYPH_W) as usize;
        for (y, (label, value)) in [STATUS_Y, STATUS_Y + 10].into_iter().zip(&self.status) {
            p.text(LEFT, y, label, FAINT);
            p.text(STATUS_X, y, &or_dash(value, room), TEXT);
        }
    }

    fn render_slots(&self, p: &mut Painter<'_, '_>, selected: usize) {
        p.page("Save states", "A/Enter load  X/C save  B back", FAINT);
        for (y, (i, slot)) in
            (ROWS_Y + 2..).step_by(TALL_ROW_H as usize).zip(self.slots.iter().enumerate())
        {
            let chosen = i == selected;
            if chosen {
                p.rect(PANEL_X + 4, y, SLOT_W + 4, TALL_ROW_H - 2, CHOSEN);
            }
            let ink = match (chosen, slot) {
                (true, _) => CHOSEN_TEXT,
                (false, Some(_)) => TEXT,
                (false, None) => FAINT,
            };
            p.text(LEFT, y + 2, &format!("Slot {i}"), ink);
            let room = ((SLOT_W - 7 * GLYPH_W) / GLYPH_W) as usize;
            let when = slot.as_ref().map_or("empty".into(), |slot| fit(&slot.when, room));
            p.text_right(LEFT + SLOT_W, y + 2, &when, ink);
        }
        p.frame(PIC_X - 1, PIC_Y - 1, PIC_W + 2, PIC_H + 2, BOX, RULE);
        match &self.slots[selected] {
            Some(slot) if slot.picture.0 != 0 && slot.picture.1 != 0 => {
                // In its own shape, in the middle of the box.
                let (pw, ph, rgba) = &slot.picture;
                let (bw, bh) = (i64::from(PIC_W * p.scale), i64::from(PIC_H * p.scale));
                let (sw, sh) = (i64::from(*pw), i64::from(*ph));
                let (w, h) = if sw * bh >= sh * bw {
                    (bw, (sh * bw / sw).max(1))
                } else {
                    ((sw * bh / sh).max(1), bh)
                };
                let x = p.x0 + PIC_X * p.scale + ((bw - w) / 2) as i32;
                let y = p.y0 + PIC_Y * p.scale + ((bh - h) / 2) as i32;
                p.canvas.draw_picture(x, y, w as i32, h as i32, *pw, *ph, rgba);
            }
            slot => {
                let text = if slot.is_some() { "no picture" } else { "empty" };
                p.text_centered(PIC_X + PIC_W / 2, PIC_Y + PIC_H / 2 - 4, text, FAINT);
            }
        }
        p.text(LEFT, LEGEND_Y, &fit(self.slots_note, 36), NOTE);
    }

    fn render_controls(&self, p: &mut Painter<'_, '_>, row: usize, column: usize, waits: bool) {
        let (hints, color) = match (waits, column) {
            (false, _) => ("A/Enter change  B/Backspace back", FAINT),
            (true, 0) => ("Press a gamepad button. Esc cancels", NOTE),
            (true, _) => ("Press a key. Esc cancels", NOTE),
        };
        p.page("Controls", hints, color);
        for (x, name) in COLUMNS.into_iter().zip(["Gamepad", "Keyboard"]) {
            p.text(x + 4, ROWS_Y + 1, name, FAINT);
        }
        // As many as there is room for, around the one that is chosen.
        let count = self.controls.len() + 1;
        let shown = ((LEGEND_Y - ROWS_Y) / TALL_ROW_H - 1) as usize;
        let first = (row + 1).saturating_sub(shown);
        for (y, i) in (ROWS_Y + TALL_ROW_H..).step_by(TALL_ROW_H as usize).zip(first..count) {
            if i >= first + shown {
                break;
            }
            let Some(control) = self.controls.get(i) else {
                let ink = choose(p, PANEL_X + 4, y, PANEL_W - 8, i == row);
                p.text(LEFT, y + 2, "Back to the defaults", ink);
                continue;
            };
            p.text(LEFT, y + 2, &fit(&control.name, 8), TEXT);
            for (c, x) in COLUMNS.into_iter().enumerate() {
                let chosen = (i, c) == (row, column);
                let ink = choose(p, x, y, COLUMN_W, chosen);
                let is = if chosen && waits { "..." } else { &control.is[c] };
                p.text(x + 4, y + 2, &fit(is, 12), ink);
            }
        }
    }
}

/// Draws one line at the top left, and makes the rest of the canvas transparent. It is for
/// messages and the frame rate while the menu is closed.
pub fn draw_line(canvas: &mut Canvas<'_>, text: &str) {
    canvas.clear(TRANSPARENT);
    if text.is_empty() {
        return;
    }
    let (scale, ..) = placement(canvas.width(), canvas.height());
    let (at, pad) = (4 * scale, 2 * scale);
    let width = text_width(text, scale).saturating_add(2 * pad);
    canvas.fill_rect(at, at, width, GLYPH_H * scale + 2 * pad, LINE_BACK);
    canvas.draw_text(at + pad, at + pad, scale, text, LINE_TEXT);
}

/// Draws what is behind a tall row that is chosen, and says what colour its text has.
fn choose(p: &mut Painter<'_, '_>, x: i32, y: i32, width: i32, chosen: bool) -> Color {
    if !chosen {
        return TEXT;
    }
    p.rect(x, y, width, TALL_ROW_H - 2, CHOSEN);
    CHOSEN_TEXT
}

fn render_question(p: &mut Painter<'_, '_>, question: &str, yes: bool) {
    let (x, y) = ((W - BOX_W) / 2, (H - BOX_H) / 2);
    p.frame(x, y, BOX_W, BOX_H, BOX, BORDER);
    p.text_centered(W / 2, y + 12, question, TEXT);
    let y = y + BOX_H - BUTTON_H - 10;
    for (label, chosen, middle) in [("No", !yes, W / 2 - 44), ("Yes", yes, W / 2 + 44)] {
        let (fill, border, ink) =
            if chosen { (CHOSEN, BORDER, CHOSEN_TEXT) } else { (BOX, RULE, FAINT) };
        p.frame(middle - BUTTON_W / 2, y, BUTTON_W, BUTTON_H, fill, border);
        p.text_centered(middle, y + 3, label, ink);
    }
}

/// Text cut to this many letters, or a dash when there is none.
fn or_dash(text: &str, room: usize) -> String {
    if text.is_empty() { "-".into() } else { fit(text, room) }
}

/// Text cut to this many letters, with two dots at its end if it was cut.
fn fit(text: &str, room: usize) -> String {
    if text.chars().count() <= room {
        return text.to_owned();
    }
    text.chars().take(room.saturating_sub(2)).chain("..".chars()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Control, Item, Outcome, Press, Slot, Values};

    /// xbemu's rows.
    const XBEMU: [Item; 16] = [
        ("Resume", Row::Resume),
        ("Render scale", Row::Setting(0, Values::Range(1, 4, 1, "x"))),
        ("Fullscreen", Row::Setting(1, Values::Toggle)),
        ("Aspect", Row::Setting(2, Values::Choice(&["4:3", "16:9", "Stretch"]))),
        ("Widescreen", Row::Setting(3, Values::Toggle)),
        ("FXAA", Row::Setting(4, Values::Toggle)),
        ("Anisotropic filter", Row::Setting(5, Values::Choice(&["Game", "2x", "4x", "8x", "16x"]))),
        ("VSync", Row::Setting(6, Values::Toggle)),
        ("Show FPS", Row::Setting(7, Values::Toggle)),
        ("Disc speed", Row::Setting(8, Values::Choice(&["Console", "Fast"]))),
        ("Volume", Row::Setting(9, Values::Range(0, 100, 5, "%"))),
        ("CPU backend", Row::Setting(10, Values::Choice(&["Auto", "KVM", "Translator"]))),
        ("  running now", Row::Info(0)),
        ("Save states", Row::Slots),
        ("Reset game", Row::Ask(0, "Reset the game?")),
        ("Quit", Row::Ask(1, "Quit?")),
    ];

    fn xbemu() -> Menu {
        let mut menu = Menu::new("xbemu", &XBEMU, &[1, 0, 0, 0, 0, 0, 1, 0, 1, 100, 0]);
        menu.set_restarts(&[10, 3]);
        menu.set_info(vec!["KVM".into()]);
        menu.set_status([("Title", "Halo".into()), ("Game", "draws 4:3".into())]);
        menu.set_fps(60);
        menu.set_slots(
            std::array::from_fn(|i| {
                let picture = (64, 48, (0..64 * 48).flat_map(|i| [i as u8, 90, 7, 255]).collect());
                (i == 0).then(|| Slot { when: "5 min ago".into(), picture })
            }),
            "",
        );
        menu.open();
        menu
    }

    fn draw(menu: &Menu, width: u32, height: u32) -> Vec<u8> {
        let mut pixels = vec![9; (width * height * 4) as usize];
        menu.render(&mut Canvas::new(&mut pixels, width, height).unwrap());
        pixels
    }

    /// FNV-1a.
    fn hash(pixels: &[u8]) -> u64 {
        pixels
            .iter()
            .fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
    }

    /// The pages that xbemu has too, and the hashes of what its own menu draws for them.
    /// `tools/menu-parity.sh` makes these from a checkout of xbemu.
    #[test]
    fn every_page_is_what_xbemu_draws_dot_for_dot() {
        use Press::{Down, Right, Select, Up};
        let pages: [&[Press]; 5] =
            [&[], &[Down, Right], &[Up, Select], &[Up, Select, Right], &[Up, Up, Up, Select]];
        let mut hashes = Vec::new();
        for (width, height) in [(640, 480), (854, 480), (1280, 960)] {
            for presses in pages {
                let mut menu = xbemu();
                presses.iter().for_each(|&press| {
                    menu.press(press);
                });
                hashes.push(hash(&draw(&menu, width, height)));
            }
            let mut pixels = vec![9; (width * height * 4) as usize];
            draw_line(&mut Canvas::new(&mut pixels, width, height).unwrap(), "60 FPS");
            hashes.push(hash(&pixels));
        }
        let expected: Vec<u64> = include_str!("../xbemu.txt")
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| u64::from_str_radix(line, 16).unwrap())
            .collect();
        assert_eq!(hashes, expected);
    }

    #[test]
    fn the_canvas_is_a_whole_number_of_grids_high_in_the_shape_of_the_picture() {
        assert_eq!(canvas_size(960, 720), (960, 720));
        assert_eq!(canvas_size(1440, 1080), (1280, 960));
        assert_eq!(canvas_size(1920, 1080), (1706, 960));
        assert_eq!(canvas_size(100, 50), (960, 480));
        assert_eq!(canvas_size(0, 0), (640, 480));
        assert_eq!(canvas_size(720, 720), (960, 720), "never narrower than the grid");
    }

    #[test]
    fn all_controls_can_be_reached_however_many_there_are() {
        for count in [0, 8, 24] {
            let mut menu = Menu::new("test", &[("Controls", Row::Controls)], &[]);
            let control = |i| Control { name: format!("B{i}"), is: Default::default() };
            menu.set_controls((0..count).map(control).collect());
            menu.open();
            menu.press(Press::Select);
            let mut seen = std::collections::HashSet::new();
            for _ in 0..=count {
                assert!(seen.insert(hash(&draw(&menu, WIDTH, HEIGHT))), "{count}: not seen");
                menu.press(Press::Down);
            }
            assert!(!seen.insert(hash(&draw(&menu, WIDTH, HEIGHT))), "around to the first");
        }
    }

    #[test]
    fn all_rows_can_be_reached_however_many_there_are() {
        let labels: Vec<&'static str> =
            (0..40).map(|i| &*Box::leak(format!("Setting {i}").into_boxed_str())).collect();
        for count in [1, MOST_ROWS, MOST_ROWS + 1, 40] {
            let mut items = vec![("Resume", Row::Resume)];
            let values = Values::Range(0, 100, 1, "");
            items.extend((1..count).map(|i| (labels[i], Row::Setting(i, values))));
            let mut menu = Menu::new("test", &items, &vec![0; count]);
            menu.open();
            let mut seen = std::collections::HashSet::new();
            for row in 0..count {
                assert!(seen.insert(hash(&draw(&menu, WIDTH, HEIGHT))), "{count}: {row}");
                menu.press(Press::Down);
            }
            assert_eq!(menu.selected, 0, "around to the first");
            // The last one is seen, and changed, from the end
            menu.press(Press::Up);
            if count > 1 {
                assert_eq!(menu.press(Press::Right), Outcome::Changed(count - 1, 1));
            }
        }
    }

    #[test]
    fn a_canvas_of_any_size_is_drawn_on_without_a_panic() {
        for (width, height) in [(0, 0), (1, 1), (100, 900), (319, 239)] {
            assert_eq!(draw(&xbemu(), width, height).len(), (width * height * 4) as usize);
        }
    }
}
