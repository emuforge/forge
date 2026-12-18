//! Drawing the menu into a [`Canvas`], and the one line that is shown while it is closed.
//!
//! **The layout and colours are xbemu's, dot for dot**, and a test keeps them so. They are on a
//! grid of [`WIDTH`] by [`HEIGHT`], drawn at the largest whole number of times its size that
//! fits the canvas, in its middle. The canvas has straight alpha: the game is seen through it.

use crate::canvas::{Canvas, Color, TRANSPARENT, text_width};
use crate::font::{GLYPH_H, GLYPH_W};
use crate::list::List;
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
/// How many letters a control's name has, and what it is.
const NAME_ROOM: usize = 8;
const CELL_ROOM: usize = 12;
/// How many letters a row has from its left to where values end, and to its right.
const ROW_ROOM: usize = ((VALUE_RIGHT - LEFT) / GLYPH_W) as usize;
const WHOLE_ROOM: usize = ((RIGHT - LEFT) / GLYPH_W) as usize;
/// Between a label and its value: room for `<` and two more.
const GAP: usize = 4;
/// What the `*` after a label takes.
const STAR: usize = 2;
/// The fewest letters that a label keeps beside a value that is too long.
const LABEL_LEAST: usize = 12;
/// The most letters of a control on the page of how the game is played.
const HINT_ROOM: usize = 18;
/// The most letters of information.
const INFO_ROOM: usize = 16;
/// The most letters of what a status line is.
const STATUS_LABEL: usize = 6;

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
            Page::Hints => self.render_hints(&mut p),
        }
    }

    /// A row's label and value (if it has one), and the letters that each of them has.
    fn row_text(&self, i: usize) -> (&'static str, Option<(usize, usize)>, bool) {
        let (label, row) = self.items[i];
        match row {
            Row::Setting(setting, values) => {
                let star = self.restarts.contains(&setting);
                (label, Some((values.shown_len(self.values[setting]), WHOLE_ROOM)), star)
            }
            Row::Info(info) => {
                let value = self.info.get(info).map_or(0, |value| value.chars().count()).max(1);
                (label, Some((value, INFO_ROOM)), false)
            }
            _ => (label, None, false),
        }
    }

    /// How far the chosen row's text can scroll: 0 when all of it fits.
    pub(crate) fn scroll_end(&self) -> usize {
        match self.page {
            Some(Page::Main) => {
                let (label, value, star) = self.row_text(self.selected);
                let label = label.chars().count();
                let (label_room, value_room) = rooms(label, value, star);
                let value = value.map_or(0, |(value, _)| last_at(value, value_room));
                last_at(label, label_room).max(value)
            }
            Some(Page::Controls(row, column, waits)) => {
                let Some(row) = row.checked_sub(self.pads.len()) else { return 0 };
                self.controls.get(row).map_or(0, |control| {
                    let cell = if waits { 0 } else { control.is[column].chars().count() };
                    last_at(control.name.chars().count(), NAME_ROOM).max(last_at(cell, CELL_ROOM))
                })
            }
            _ => 0,
        }
    }

    fn render_main(&self, p: &mut Painter<'_, '_>, hints: &str) {
        let fps = format!("{} fps", self.fps);
        let title_room = WHOLE_ROOM.saturating_sub(fps.chars().count() + 2);
        p.page(&fit(&self.title, title_room), hints, FAINT);
        p.text_right(RIGHT, TITLE_Y, &fps, FAINT);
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
            let at = if chosen { self.scroll.at } else { 0 };
            let (_, value, star) = self.row_text(i);
            let (label_room, value_room) = rooms(label.chars().count(), value, star);
            let label = seen(label, label_room, at);
            p.text(LEFT, y, &label, ink);
            match row {
                Row::Setting(setting, values) => {
                    if star {
                        restarts = true;
                        p.text(LEFT + text_width(&label, 1) + GLYPH_W / 2, y, "*", NOTE);
                    }
                    let value = self.values[setting];
                    let shown = seen(&values.show(value), value_room, at);
                    let left = p.text_right(VALUE_RIGHT, y, &shown, ink);
                    if chosen && values.step(value, false, false) != value {
                        p.text(left - 2 * GLYPH_W, y, "<", ink);
                    }
                    if chosen && values.step(value, true, false) != value {
                        p.text(RIGHT - GLYPH_W, y, ">", ink);
                    }
                }
                Row::Info(info) => {
                    let value = self.info.get(info).map_or("", String::as_str);
                    let value = if value.is_empty() { "-" } else { value };
                    p.text_right(VALUE_RIGHT, y, &seen(value, value_room, at), ink);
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
            p.text(LEFT, y, &fit(label, STATUS_LABEL), FAINT);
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
                // In the display shape (or its own dot shape when none is set), in the middle of the box.
                let (pw, ph, rgba) = &slot.picture;
                let (bw, bh) = (i64::from(PIC_W * p.scale), i64::from(PIC_H * p.scale));
                let (w, h) = match self.slots_shape {
                    Some(shape) => {
                        let (bw_f, bh_f) = (bw as f64, bh as f64);
                        if shape * bh_f >= bw_f {
                            (bw, ((bw_f / shape).round() as i64).clamp(1, bh))
                        } else {
                            (((bh_f * shape).round() as i64).clamp(1, bw), bh)
                        }
                    }
                    None => {
                        let (sw, sh) = (i64::from(*pw), i64::from(*ph));
                        if sw * bh >= sh * bw {
                            (bw, (sh * bw / sw).max(1))
                        } else {
                            ((sw * bh / sh).max(1), bh)
                        }
                    }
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
        // As many as there is room for, around the one that is chosen: the settings, the controls and the defaults.
        let pads = self.pads.len();
        let count = pads + self.controls.len() + 1;
        // It has no legend or status, so its rows go down to the line above the footer
        let shown = ((FOOTER_Y - 4 - ROWS_Y) / TALL_ROW_H - 1) as usize;
        let first = (row + 1).saturating_sub(shown);
        for (y, i) in (ROWS_Y + TALL_ROW_H..).step_by(TALL_ROW_H as usize).zip(first..count) {
            if i >= first + shown {
                break;
            }
            if let Some(&(label, Row::Setting(setting, values))) = self.pads.get(i) {
                p.text(LEFT, y + 2, &fit(label, NAME_ROOM), TEXT);
                let ink = choose(p, COLUMNS[0], y, 2 * COLUMN_W, i == row);
                p.text(
                    COLUMNS[0] + 4,
                    y + 2,
                    &fit(&values.show(self.values[setting]), 2 * CELL_ROOM),
                    ink,
                );
                continue;
            }
            let Some(control) = self.controls.get(i - pads) else {
                let ink = choose(p, PANEL_X + 4, y, PANEL_W - 8, i == row);
                p.text(LEFT, y + 2, "Back to the defaults", ink);
                continue;
            };
            let at = if i == row { self.scroll.at } else { 0 };
            p.text(LEFT, y + 2, &seen(&control.name, NAME_ROOM, at), TEXT);
            for (c, x) in COLUMNS.into_iter().enumerate() {
                let chosen = (i, c) == (row, column);
                let ink = choose(p, x, y, COLUMN_W, chosen);
                let is = if chosen && waits { "..." } else { &control.is[c] };
                p.text(x + 4, y + 2, &seen(is, CELL_ROOM, if chosen { at } else { 0 }), ink);
            }
        }
    }
}

impl Menu {
    /// How the game is played: each control at the left, and what it does after the longest.
    fn render_hints(&self, p: &mut Painter<'_, '_>) {
        p.page("How to play", "B/Backspace back", FAINT);
        let longest = self.hints.iter().map(|(is, _)| is.chars().count()).max().unwrap_or(0);
        let left_room = longest.min(HINT_ROOM);
        let right = LEFT + (left_room + 2) as i32 * GLYPH_W;
        let right_room = WHOLE_ROOM.saturating_sub(left_room + 2);
        for (y, (is, does)) in
            (ROWS_Y + 1..).step_by(ROW_H as usize).zip(&self.hints).take(MOST_ROWS)
        {
            p.text(LEFT, y, &fit(is, left_room), TEXT);
            p.text(right, y, &fit(does, right_room), FAINT);
        }
    }
}

/// Behind a list: it is a page of its own, with nothing under it.
const LIST_BACK: Color = [0x08, 0x0a, 0x0c, 0xff];

impl List {
    /// Draws the list over the whole canvas.
    pub fn render(&self, canvas: &mut Canvas<'_>) {
        canvas.clear(LIST_BACK);
        let mut p = Painter::new(canvas);
        p.page(&fit(&self.title, WHOLE_ROOM), self.hints, FAINT);
        let first = self.first();
        let shown = self.rows.iter().enumerate().skip(first).take(MOST_ROWS);
        for (at, (i, (text, tag))) in shown.enumerate() {
            let y = self.row_y(at);
            let chosen = i == self.selected;
            if chosen {
                p.rect(PANEL_X + 4, y, PANEL_W - 8, ROW_H, CHOSEN);
            }
            let tag = fit(tag, WHOLE_ROOM / 3);
            let room = WHOLE_ROOM.saturating_sub(tag.chars().count() + 1);
            p.text(LEFT, y + 1, &fit(text, room), if chosen { CHOSEN_TEXT } else { TEXT });
            p.text_right(RIGHT, y + 1, &tag, if chosen { CHOSEN_TEXT } else { FAINT });
        }
        let count = self.rows.len();
        if count > MOST_ROWS {
            let last = first + MOST_ROWS;
            p.text_right(RIGHT, LEGEND_Y, &format!("{}-{last} of {count}", first + 1), FAINT);
        }
        if count == 0 {
            for (y, line) in (ROWS_Y + 1..).step_by(ROW_H as usize).zip(&self.note) {
                p.text(LEFT, y, &fit(line, WHOLE_ROOM), FAINT);
            }
        } else {
            p.rect(LEFT, STATUS_Y - 4, RIGHT - LEFT, 1, RULE);
            for (y, line) in [STATUS_Y, STATUS_Y + 10].into_iter().zip(&self.note) {
                p.text(LEFT, y, &fit(line, WHOLE_ROOM), FAINT);
            }
        }
    }

    /// Where the row that is shown in this place is, on the grid.
    pub(crate) fn row_y(&self, at: usize) -> i32 {
        ROWS_Y + at as i32 * ROW_H
    }

    /// The row at this point of a canvas of this size that it was drawn on, if there is one.
    pub fn row_at(&self, width: u32, height: u32, (x, y): (f64, f64)) -> Option<usize> {
        let (scale, x0, y0) = placement(width, height);
        let scale = f64::from(scale);
        let gx = ((x - f64::from(x0)) / scale).floor();
        let gy = ((y - f64::from(y0)) / scale).floor();
        if gx < f64::from(PANEL_X) || gx >= f64::from(PANEL_X + PANEL_W) {
            return None;
        }
        let below = gy - f64::from(ROWS_Y);
        if below < 0.0 || below >= f64::from(MOST_ROWS as i32 * ROW_H) {
            return None;
        }
        let row = self.first() + (below / f64::from(ROW_H)) as usize;
        (row < self.rows.len()).then_some(row)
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
    seen(text, room, 0)
}

/// How many letters a row's label and value have, when the label has this many, the value
/// (if there is one) that many and at most so many, and whether a `*` comes after the label.
/// When both fit, they are as long as they are. When not, the label keeps at least
/// [`LABEL_LEAST`] and the value has the rest. Nothing is ever drawn over the other.
fn rooms(label: usize, value: Option<(usize, usize)>, star: bool) -> (usize, usize) {
    let Some((value, most)) = value else { return (label.min(WHOLE_ROOM), 0) };
    let free = ROW_ROOM - GAP - if star { STAR } else { 0 };
    if label + value.min(most) <= free {
        return (label, most);
    }
    let label = label.min(LABEL_LEAST.max(free.saturating_sub(value.min(most))));
    (label, (free - label).min(most))
}

/// The last letter that a text of `count` letters can scroll to in `room`: 0 when it fits.
fn last_at(count: usize, room: usize) -> usize {
    if count <= room || room < 5 { 0 } else { count - (room - 2) }
}

/// What is seen of a text in `room` letters when it has scrolled by `at`: all of it, when it
/// fits, or else a part, with `..` before it and after it where more is.
fn seen(text: &str, room: usize, at: usize) -> String {
    let count = text.chars().count();
    if count <= room {
        return text.to_owned();
    }
    let at = at.min(last_at(count, room));
    if at == 0 {
        let cut = text.chars().take(room.saturating_sub(2)).chain("..".chars());
        return cut.take(room).collect();
    }
    let rest = text.chars().skip(at);
    if count - at <= room - 2 {
        return "..".chars().chain(rest).collect();
    }
    "..".chars().chain(rest.take(room - 4)).chain("..".chars()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Control, Item, Outcome, PAUSE, Press, STEP, Slot, Values};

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
    fn a_non_square_slot_picture_fills_the_box_in_the_display_shape() {
        let mut shaped = xbemu();
        let mut square = xbemu();
        let rgba = vec![0xAA; 640 * 240 * 4];
        for menu in [&mut shaped, &mut square] {
            menu.set_slots(
                std::array::from_fn(|i| {
                    (i == 0).then(|| Slot {
                        when: "just now".into(),
                        picture: (640, 240, rgba.clone()),
                    })
                }),
                "",
            );
            menu.page = Some(Page::Slots(0));
        }
        shaped.set_slots_shape(Some(4.0 / 3.0));
        let count_lit =
            |pixels: &[u8]| pixels.as_chunks::<4>().0.iter().filter(|p| p[0] == 0xAA).count();
        let lit_shaped = count_lit(&draw(&shaped, 640, 480));
        let lit_raw = count_lit(&draw(&square, 640, 480));
        // At 4:3 instead of 640:240 (8:3), the preview is roughly twice as tall.
        assert!(lit_shaped > lit_raw * 18 / 10, "shaped={lit_shaped} raw={lit_raw}");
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

    /// Which of the grid's columns have dots of these colours, in these of its lines.
    fn inked(
        pixels: &[u8],
        size: (u32, u32),
        lines: std::ops::Range<i32>,
        inks: &[Color],
    ) -> Vec<bool> {
        let (scale, x0, y0) = placement(size.0, size.1);
        let at = |x: i32, y: i32| {
            let (x, y) = (x0 + x * scale, y0 + y * scale);
            let i = (y as usize * size.0 as usize + x as usize) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
        };
        (0..W).map(|x| lines.clone().any(|y| inks.contains(&at(x, y)))).collect()
    }

    /// Where text is in columns of the grid: from the first to after the last column of each
    /// part, with parts that are less than two letters apart taken as one.
    fn parts(inked: &[bool]) -> Vec<(i32, i32)> {
        let mut parts: Vec<(i32, i32)> = Vec::new();
        for x in (0..W).filter(|&x| inked[x as usize]) {
            match parts.last_mut() {
                Some((_, end)) if x - *end < 2 * GLYPH_W => *end = x + 1,
                _ => parts.push((x, x + 1)),
            }
        }
        parts
    }

    const LONG: &str = "Sixty letters of a label that never fits beside what it is.";
    const WORD: &str = "Abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWX";
    const UNICODE: &str = "Région™ with letters that the font does not have: ™ é ü ß ✓";
    const GPUS: [&str; 3] = [WORD, "Intel(R) Arc(tm) A750 Graphics (DG2)", UNICODE];

    fn long_menu() -> Menu {
        let items: [Item; 8] = [
            ("Resume", Row::Resume),
            (LONG, Row::Setting(0, Values::Choice(&GPUS))),
            ("GPU", Row::Setting(1, Values::Choice(&GPUS))),
            (UNICODE, Row::Setting(2, Values::Choice(&GPUS))),
            ("Volume", Row::Setting(3, Values::Range(0, 100, 5, "%"))),
            (LONG, Row::Info(0)),
            ("Controls", Row::Controls),
            (WORD, Row::Ask(0, "Quit?")),
        ];
        let mut menu = Menu::new(LONG, &items, &[0, 1, 2, 100]);
        menu.set_restarts(&[0, 1]);
        menu.set_info(vec![UNICODE.into()]);
        menu.set_status([("Status", WORD.into()), ("Longer label", LONG.into())]);
        menu.set_fps(60);
        let control =
            |name: &str, is: [&str; 2]| Control { name: name.into(), is: is.map(Into::into) };
        menu.set_controls(vec![
            control(LONG, [WORD, UNICODE]),
            control("Stick right", ["left_right right_right", "KeyD ArrowRight"]),
            control("A", ["south", "KeyZ"]),
        ]);
        menu.open();
        menu
    }

    /// Checks by the picture that each text is in its own place, at each step of scrolling, or
    /// with `every` false at the first, the second and the last.
    fn check_places(menu: &mut Menu, size: (u32, u32), every: bool, what: &str) {
        let inks = [TEXT, CHOSEN_TEXT, FAINT, NOTE, TITLE];
        let mut steps = 0;
        loop {
            let pixels = draw(menu, size.0, size.1);
            let at = menu.scroll.at;
            let inked = |top: i32, inks: &[Color]| inked(&pixels, size, top..top + GLYPH_H, inks);
            match menu.page {
                Some(Page::Main) => {
                    let title = parts(&inked(TITLE_Y, &inks));
                    assert_eq!(title.len(), 2, "{what} at {at}: the title and the frame rate");
                    for (row, (_, kind)) in menu.items.iter().enumerate() {
                        let row_parts = parts(&inked(ROWS_Y + row as i32 * ROW_H + 1, &inks));
                        let has_value = matches!(kind, Row::Setting(..) | Row::Info(_));
                        let expected = if has_value { 2 } else { 1 };
                        assert_eq!(row_parts.len(), expected, "{what} at {at}: row {row}");
                        assert!(row_parts[0].0 >= LEFT && row_parts[expected - 1].1 <= RIGHT);
                    }
                    for line in [STATUS_Y, STATUS_Y + 10] {
                        let status = inked(line, &inks);
                        let label = (LEFT..STATUS_X - GLYPH_W / 2).any(|x| status[x as usize]);
                        let between =
                            (STATUS_X - GLYPH_W / 2..STATUS_X).any(|x| status[x as usize]);
                        assert!(label && !between, "{what}: status {line}");
                        assert!((RIGHT..W).all(|x| !status[x as usize]), "{what}: status {line}");
                    }
                }
                Some(Page::Controls(..)) => {
                    let places = [
                        LEFT..LEFT + NAME_ROOM as i32 * GLYPH_W,
                        COLUMNS[0] + 4..COLUMNS[0] + 4 + CELL_ROOM as i32 * GLYPH_W,
                        COLUMNS[1] + 4..COLUMNS[1] + 4 + CELL_ROOM as i32 * GLYPH_W,
                    ];
                    for row in 0..menu.controls.len() {
                        let line =
                            inked(ROWS_Y + (row as i32 + 1) * TALL_ROW_H + 2, &[TEXT, CHOSEN_TEXT]);
                        for x in (0..W).filter(|&x| line[x as usize]) {
                            assert!(
                                places.iter().any(|place| place.contains(&x)),
                                "{what}: {row} {x}"
                            );
                        }
                        assert!(places.iter().all(|place| place.clone().any(|x| line[x as usize])));
                    }
                }
                _ => unreachable!(),
            }
            // From the first letter to the last, and back to the first
            steps += 1;
            if menu.scroll_end() == 0 || steps > 1 && menu.scroll.at == 0 {
                break;
            }
            if every || steps != 2 {
                while !menu.tick(STEP) {}
            } else {
                // To the end
                while menu.scroll.at < menu.scroll_end() {
                    while !menu.tick(STEP) {}
                }
            }
            assert!(steps < 100, "{what}: it comes back to the start");
        }
    }

    #[test]
    fn long_text_is_cut_and_scrolls_and_is_never_drawn_over_another() {
        // The largest is only drawn a few times, as it is large.
        for (size, every) in [((WIDTH, HEIGHT), true), ((WIDTH * 8, HEIGHT * 8), false)] {
            let mut menu = long_menu();
            for row in 0..menu.items.len() {
                check_places(&mut menu, size, every, &format!("{size:?} row {row}"));
                menu.press(Press::Down);
            }
            menu.selected = 6;
            menu.press(Press::Select);
            for column in [0, 1, 0] {
                for row in 0..3 {
                    let what = format!("{size:?} control {row} {column}");
                    check_places(&mut menu, size, every, &what);
                    menu.press(Press::Down);
                }
                menu.press(Press::Down);
                menu.press(if column == 0 { Press::Right } else { Press::Left });
            }
        }
    }

    #[test]
    fn a_text_that_is_cut_shows_where_more_is_and_scrolls_to_its_end() {
        assert_eq!(seen("Intel", 5, 3), "Intel");
        assert_eq!(seen("abcdefghij", 6, 0), "abcd..");
        assert_eq!(seen("abcdefghij", 6, 2), "..cd..");
        assert_eq!(last_at(10, 6), 6);
        assert_eq!(seen("abcdefghij", 6, 6), "..ghij");
        assert_eq!(seen("abcdefghij", 6, 60), "..ghij", "never past the end");
        assert_eq!(seen("™™™™™™™", 6, 0), "™™™™..", "a letter is a letter");
        assert!((0..60).all(|at| seen(WORD, 13, at).chars().count() == 13));
        assert_eq!(fit("ab", 1), ".", "never longer than its room");
    }

    #[test]
    fn a_label_and_its_value_share_the_row_and_what_fits_keeps_its_place() {
        let free = ROW_ROOM - GAP;
        assert_eq!(rooms(6, Some((3, WHOLE_ROOM)), false), (6, WHOLE_ROOM));
        assert_eq!(rooms(6, Some((36, WHOLE_ROOM)), false), (6, free - 6));
        assert_eq!(
            rooms(60, Some((60, WHOLE_ROOM)), true),
            (LABEL_LEAST, free - STAR - LABEL_LEAST)
        );
        assert_eq!(rooms(60, Some((2, WHOLE_ROOM)), false), (free - 2, 2));
        assert_eq!(rooms(60, Some((60, INFO_ROOM)), false), (free - INFO_ROOM, INFO_ROOM));
        assert_eq!(rooms(60, None, false), (WHOLE_ROOM, 0));
    }

    #[test]
    fn only_what_does_not_fit_scrolls_after_a_pause_and_another_row_starts_again() {
        let mut menu = xbemu();
        assert!(!menu.tick(PAUSE * 10), "all of xbemu's rows fit");
        let mut menu = long_menu();
        menu.press(Press::Down);
        assert!(!menu.tick(PAUSE - STEP) && menu.tick(STEP), "it waits first");
        assert!(menu.take_dirty());
        assert!(!menu.tick(STEP / 2) && menu.tick(STEP / 2));
        assert_eq!(menu.scroll.at, 2);
        menu.press(Press::Down);
        assert!(!menu.tick(STEP) && menu.scroll.at == 0, "another row");
        menu.press(Press::Right);
        assert!(!menu.tick(STEP) && menu.scroll.at == 0, "another value");
    }

    #[test]
    fn a_canvas_of_any_size_is_drawn_on_without_a_panic() {
        for (width, height) in [(0, 0), (1, 1), (100, 900), (319, 239)] {
            assert_eq!(draw(&xbemu(), width, height).len(), (width * height * 4) as usize);
        }
    }
}
