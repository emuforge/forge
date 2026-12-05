//! Drawing: what each dot does, and the same for a whole line in one go.
//!
//! [`Vdp::step_dot`] is the rule. [`Vdp::whole_line`] does a line's dots in another order, which
//! gives the same result because nothing else can change the memory or the registers in the
//! middle of it (a test runs both and compares).

use crate::timing::{self, Act, DOTS, EVAL_START, PICTURE_START, TEXT_START};
use crate::{ACTIVE_LINES, Mode, Search, Shift, Vdp, WIDTH};

/// In `sprite_line`: a sprite has a pixel here.
pub const SPRITE: u8 = 0x10;
/// In `sprite_line`: two or more sprites have a pixel here.
pub const BOTH: u8 = 0x20;

/// The vertical position that ends the sprite list (TI data manual, section 2.4.5: "208 (D0
/// hex)").
const END_OF_SPRITES: u8 = 208;

/// Each bit of a byte in a byte of its own, bit 7 (the first dot) in the lowest.
const SPREAD: [u64; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut dot = 0;
        while dot < 8 {
            table[byte] |= ((byte as u64 >> (7 - dot)) & 1) << (8 * dot);
            dot += 1;
        }
        byte += 1;
    }
    table
};

impl Vdp {
    /// Draws one dot: the rule that [`Vdp::run_span`] and [`Vdp::whole_line`] follow, kept for the
    /// tests that compare them with it.
    #[cfg(test)]
    pub(crate) fn step_dot(&mut self) {
        let dot = self.dot;
        let line = self.line;
        if dot == 0 {
            self.line_start();
        }
        if dot == EVAL_START {
            self.search = Search::default();
        }
        let mode = self.mode();
        let shown = self.shown();
        let act = if mode.is_text() {
            timing::TEXT[usize::from(dot)]
        } else {
            timing::TILES[usize::from(dot)]
        };
        self.act(act, dot, line, mode, shown);
        if line < ACTIVE_LINES && (PICTURE_START..PICTURE_START + WIDTH as u16).contains(&dot) {
            self.draw_pixel(dot, mode, shown);
        }
        self.dot += 1;
        self.time += 2;
        if self.dot == DOTS {
            self.line_end();
        }
    }

    /// Draws the dots of this line from the current one up to `end` (at most [`DOTS`]), as
    /// [`Vdp::step_dot`] does one at a time: the act of each dot that has one, in turn, and the
    /// dots between two acts in one loop. Nothing else can change the memory or the registers
    /// within it, so the mode and the blanking are the same for all of it.
    pub(crate) fn run_span(&mut self, end: u16) {
        let line = self.line;
        if self.dot == 0 {
            self.line_start();
        }
        let mode = self.mode();
        let shown = self.shown();
        let (acts, next) = if mode.is_text() {
            (&timing::TEXT, &timing::TEXT_NEXT)
        } else {
            (&timing::TILES, &timing::TILES_NEXT)
        };
        let picture = PICTURE_START..PICTURE_START + WIDTH as u16;
        let drawn = line < ACTIVE_LINES;
        // The dots from here on are drawn when the shift register is about to change, or at the
        // end: only a load changes what they show (fetches, searches and sprite reads do not).
        let mut undrawn = self.dot;
        while self.dot < end {
            let dot = self.dot;
            if dot == EVAL_START {
                self.search = Search::default();
            }
            let act = acts[usize::from(dot)];
            if act == Act::Load && drawn {
                self.draw_pixels(undrawn.max(picture.start), dot.min(picture.end), mode, shown);
                undrawn = dot;
            }
            self.act(act, dot, line, mode, shown);
            let to = next[usize::from(dot)].min(end);
            self.time += 2 * u64::from(to - dot);
            self.dot = to;
        }
        if drawn {
            self.draw_pixels(undrawn.max(picture.start), self.dot.min(picture.end), mode, shown);
        }
        if self.dot == DOTS {
            self.line_end();
        }
    }

    /// What the VDP does at `dot` of `line` besides drawing it.
    #[inline(always)]
    fn act(&mut self, act: Act, dot: u16, line: u16, mode: Mode, shown: bool) {
        match act {
            Act::Idle => {}
            Act::Name | Act::Colour | Act::Pattern => {
                if line < ACTIVE_LINES && shown {
                    let column = if mode.is_text() {
                        (dot - if act == Act::Name { 12 } else { 16 }) / 6
                    } else {
                        dot / 8
                    };
                    self.fetch(act, mode, column);
                }
            }
            Act::Load => {
                if line < ACTIVE_LINES && shown {
                    self.load(mode);
                }
            }
            Act::Eval(sprite) => {
                if shown
                    && !mode.is_text()
                    && let Some(count) = self.search_count(dot >= EVAL_START)
                {
                    self.search(sprite, count);
                }
            }
            Act::Attr(k, part) => {
                if shown && !mode.is_text() && self.reads_sprites() {
                    self.sprite_read(k, part);
                }
            }
        }
    }

    /// Draws a whole line from its first dot.
    pub(crate) fn whole_line(&mut self) {
        let line = self.line;
        self.line_start();
        let mode = self.mode();
        let shown = self.shown();
        if line < ACTIVE_LINES {
            if shown && mode.is_text() {
                for d in PICTURE_START..TEXT_START {
                    self.draw_pixel(d, mode, shown);
                }
                for c in 0..40 {
                    self.fetch(Act::Name, mode, c);
                    self.fetch(Act::Pattern, mode, c);
                    self.load(mode);
                    for d in TEXT_START + 6 * c..TEXT_START + 6 * c + 6 {
                        self.draw_pixel(d, mode, shown);
                    }
                }
                for d in TEXT_START + 240..PICTURE_START + WIDTH as u16 {
                    self.draw_pixel(d, mode, shown);
                }
            } else if shown {
                for c in 0..32 {
                    self.fetch(Act::Name, mode, c);
                    self.fetch(Act::Colour, mode, c);
                    self.fetch(Act::Pattern, mode, c);
                    self.load(mode);
                    let d = PICTURE_START + 8 * c;
                    self.draw_pixels(d, d + 8, mode, shown);
                }
            } else {
                self.draw_pixels(PICTURE_START, PICTURE_START + WIDTH as u16, mode, shown);
            }
        }
        let sprites = shown && !mode.is_text();
        if sprites {
            if let Some(count) = self.search_count(false) {
                for sprite in 8..32 {
                    self.search(sprite, count);
                }
            }
            if self.reads_sprites() {
                for k in 0..4 {
                    for part in [
                        timing::Part::Y,
                        timing::Part::X,
                        timing::Part::Name,
                        timing::Part::Tag,
                        timing::Part::Left,
                        timing::Part::Right,
                    ] {
                        self.sprite_read(k, part);
                    }
                }
            }
        }
        self.search = Search::default();
        if sprites && let Some(count) = self.search_count(true) {
            for sprite in 0..8 {
                self.search(sprite, count);
            }
        }
        self.time += crate::LINE;
        self.dot = DOTS;
        self.line_end();
    }

    /// The first dot of a line: the sprites read in the line before are this line's, and line
    /// 192 sets the frame flag.
    fn line_start(&mut self) {
        self.shown = self.next;
        self.shown_count = self.next_count;
        self.next_count = 0;
        self.make_sprite_line();
        if self.line == ACTIVE_LINES {
            self.frame_flag = true;
        }
    }

    /// After the last dot of a line: the picture is finished after line 191.
    fn line_end(&mut self) {
        if self.line == ACTIVE_LINES - 1 {
            std::mem::swap(&mut self.drawing, &mut self.finished);
        }
        self.next_line();
    }

    /// A read of the name, colour or pattern of column (or character) `c` of this line.
    ///
    /// The addresses are the TI data manual's table 3-2 and sections 2.4.1 to 2.4.4. In Graphics
    /// II, register 4's bit 2 places the pattern table and register 3's bit 7 the colour table;
    /// TI says that their other bits "must be set to all 1s". Each of those bits is ANDed with
    /// the address bit that it stands over, so that clear bits fold the screen's thirds (and
    /// colour rows) onto fewer tables (Young, section 3.3; Guttag, "Super Pattern Graphics Mode":
    /// the tables are shortened "by values loaded into the table base register", which "happens
    /// unless hardware is added to stop it"). The undocumented Text3 and Multicolour3 form pattern
    /// addresses as Graphics II does (Young, sections 3.5 and 3.6).
    pub(crate) fn fetch(&mut self, act: Act, mode: Mode, c: u16) {
        let y = self.line;
        let name_table = u16::from(self.regs[2]) << 10;
        let name = u16::from(self.fetched.name);
        let third = ((y >> 6) << 8) | name;
        match (act, mode) {
            (_, Mode::Bars) => {}
            (Act::Name, Mode::Text | Mode::Text3) => {
                self.fetched.name = self.peek(name_table | ((y >> 3) * 40 + c));
            }
            (Act::Name, _) => self.fetched.name = self.peek(name_table | ((y >> 3) << 5) | c),
            (Act::Colour, Mode::Graphics1) => {
                self.fetched.colour = self.peek((u16::from(self.regs[3]) << 6) | (name >> 3));
            }
            (Act::Colour, Mode::Graphics2) => {
                let base = u16::from(self.regs[3] & 0x80) << 6;
                let mask = (u16::from(self.regs[3] & 0x7F) << 6) | 0x3F;
                self.fetched.colour = self.peek(base | (((third << 3) | (y & 7)) & mask));
            }
            (Act::Colour, _) => {}
            (Act::Pattern, _) => {
                let row = if matches!(mode, Mode::Multicolour | Mode::Multicolour3) {
                    (y >> 2) & 7
                } else {
                    y & 7
                };
                let address = match mode {
                    Mode::Graphics2 | Mode::Text3 | Mode::Multicolour3 => {
                        let base = u16::from(self.regs[4] & 4) << 11;
                        let mask = (u16::from(self.regs[4] & 3) << 8) | 0xFF;
                        base | ((third & mask) << 3) | row
                    }
                    _ => (u16::from(self.regs[4]) << 11) | (name << 3) | row,
                };
                self.fetched.pattern = self.peek(address);
                // The colour byte waits in its buffer until the pattern comes, and moves on with
                // it (Guttag, "Pattern and sprite processing": "Color buffer is load into color
                // latch").
                self.fetched.latched = self.fetched.colour;
            }
            (Act::Load | Act::Idle | Act::Eval(_) | Act::Attr(..), _) => {}
        }
    }

    /// Moves the fetched bytes into the shift register, as the mode wants them.
    ///
    /// Graphics I and II: a 1 bit takes the colour byte's high four bits and a 0 its low four
    /// (TI data manual, section 2.4.1). Multicolour: the byte's high four bits colour the left
    /// four dots and its low four the right four (section 2.4.3; Young's section 3.4 has them the
    /// other way round, and TI's figure 2-14 agrees with TI's text). Text: register 7's two
    /// colours (section 2.4.4), and only the high six bits show. Bars: four dots of the text colour
    /// and two of the backdrop (Young, section 3.7).
    fn load(&mut self, mode: Mode) {
        let f = self.fetched;
        self.shift = match mode {
            Mode::Graphics1 | Mode::Graphics2 => {
                Shift { pattern: f.pattern, colours: f.latched, text: false }
            }
            Mode::Multicolour | Mode::Multicolour3 => {
                Shift { pattern: 0xF0, colours: f.pattern, text: false }
            }
            Mode::Text | Mode::Text3 => Shift { pattern: f.pattern, colours: 0, text: true },
            Mode::Bars => Shift { pattern: 0xF0, colours: 0, text: true },
        };
    }

    /// Draws the dots from `from` up to `to` of the picture's line, as [`Vdp::draw_pixel`] does each:
    /// all with the same shift register, as no load falls between them. In the graphics modes the
    /// pattern's two colours and the backdrop are worked out once, and the sprites are looked at
    /// only where the line has any dots of theirs.
    fn draw_pixels(&mut self, from: u16, to: u16, mode: Mode, shown: bool) {
        if from >= to {
            return;
        }
        let row = usize::from(self.line) * WIDTH;
        let (x0, x1) = (usize::from(from - PICTURE_START), usize::from(to - PICTURE_START));
        let backdrop = self.regs[7] & 0x0F;
        if !shown {
            self.drawing[row + x0..row + x1].fill(backdrop);
            return;
        }
        if mode.is_text() {
            for d in from..to {
                self.draw_pixel(d, mode, shown);
            }
            return;
        }
        let or_backdrop = |c: u8| if c == 0 { backdrop } else { c };
        // A shift register loaded in a text mode keeps register 7's colours (`shift_colour`).
        let both = if self.shift.text { self.regs[7] } else { self.shift.colours };
        let colours = [or_backdrop(both & 0x0F), or_backdrop(both >> 4)];
        let pattern = self.shift.pattern;
        let out = &mut self.drawing[row + x0..row + x1];
        let sprites = &self.sprite_line[x0..x1];
        if sprites.iter().all(|&s| s == 0) {
            // The 8 dots of the column at once: colour 0's in every byte, and colour 1's where the
            // pattern has a 1 (`c0 ^ (c0 ^ c1)`), the first dot in the lowest byte.
            let [c0, c1] = colours.map(u64::from);
            let eight = (c0 * 0x0101_0101_0101_0101) ^ (SPREAD[usize::from(pattern)] * (c0 ^ c1));
            let first = x0 & 7;
            out.copy_from_slice(&eight.to_le_bytes()[first..first + out.len()]);
        } else {
            let mut collision = false;
            for ((x, dot), &sprite) in (x0..x1).zip(out).zip(sprites) {
                collision |= sprite & BOTH != 0;
                *dot = if sprite & 0x0F != 0 {
                    sprite & 0x0F
                } else {
                    colours[usize::from(pattern >> (7 - (x & 7)) & 1)]
                };
            }
            self.collision |= collision;
        }
    }

    /// Draws the dot `dot` (13 to 268) of the picture's line.
    ///
    /// Planes from the front: the 32 sprites, the pattern, the backdrop (TI data manual, section
    /// 2.4). Colour 0 is transparent, and the backdrop's colour 0 is black (section 2.4, without
    /// external video, which the SG-1000 has not). Blanked, only the backdrop shows (section
    /// 2.2.2), and sprites are off in text mode (section 2.4.5) and while blanked (Young, section
    /// 4). Text mode's 240 dots start 6 dots into the picture (table 3-3).
    fn draw_pixel(&mut self, dot: u16, mode: Mode, shown: bool) {
        let x = usize::from(dot - PICTURE_START);
        let mut colour = 0;
        if shown {
            if mode.is_text() {
                if (TEXT_START..TEXT_START + 240).contains(&dot) {
                    colour = self.shift_colour((dot - TEXT_START) % 6);
                }
            } else {
                colour = self.shift_colour((dot - PICTURE_START) % 8);
                let sprite = self.sprite_line[x];
                if sprite & BOTH != 0 {
                    self.collision = true;
                }
                if sprite & 0x0F != 0 {
                    colour = sprite & 0x0F;
                }
            }
        }
        if colour == 0 {
            colour = self.regs[7] & 0x0F;
        }
        self.drawing[usize::from(self.line) * WIDTH + x] = colour;
    }

    /// The pattern plane's colour for pixel `k` of the shift register.
    fn shift_colour(&self, k: u16) -> u8 {
        let one = self.shift.pattern & (0x80 >> k) != 0;
        let colours = if self.shift.text { self.regs[7] } else { self.shift.colours };
        if one { colours >> 4 } else { colours & 0x0F }
    }

    /// The vertical count that the search compares with, if this line searches: the line before
    /// the one whose sprites are found. Sprites are searched during the line before the one they
    /// show on, using its own count, so that they show one line below their vertical position
    /// (Guttag, "Pattern and sprite processing"), and a position of 255 (-1) shows from line 0
    /// (TI data manual, section 2.4.5). The searches for lines 0 to 192 are made: TI's section
    /// 2.3.3 sets the fifth sprite flag on "lines 0 to 192"; that line 192's search is made but
    /// its sprites are not drawn is our reading of it (guess). `tail` is the eight reads at the
    /// end of a line, which belong to the line after next.
    fn search_count(&self, tail: bool) -> Option<u8> {
        let lines = self.lines() as u16;
        let shown_line = (self.line + if tail { 2 } else { 1 }) % lines;
        (shown_line <= ACTIVE_LINES).then(|| (shown_line + 255) as u8)
    }

    /// Whether this line reads the found sprites for the next: the lines before 0 to 191.
    fn reads_sprites(&self) -> bool {
        (self.line + 1) % (self.lines() as u16) < ACTIVE_LINES
    }

    /// The address of byte `byte` of sprite `sprite`'s entry in the attribute table (TI data
    /// manual, table 3-2).
    fn attribute(&self, sprite: u8, byte: u16) -> u16 {
        (u16::from(self.regs[5]) << 7) | (u16::from(sprite) << 2) | byte
    }

    /// The search's look at sprite `sprite`.
    ///
    /// A sprite is on the line when the count minus its vertical position, in 8 bits, is less than
    /// its height: 8 or 16, doubled when magnified (Guttag, "Pattern and sprite processing"). The
    /// first four found are shown (TI data manual, section 2.4.5). The search stops at a fifth, at
    /// a vertical position of 208 (section 2.4.5), or after sprite 31. A fifth sets the fifth
    /// sprite flag, unless the frame flag is set (section 2.3.3), and its number goes into the
    /// status register. While the fifth sprite flag is clear, the number is that of the sprite where
    /// the search stopped: the fifth, the one at 208, or 31 (Young, section 4.3, who says it was
    /// not fully checked). Sprites of colour 0, and those off the screen's sides, count too
    /// (section 2.3.2; Young, section 4.3).
    fn search(&mut self, sprite: u8, count: u8) {
        if self.search.done {
            return;
        }
        let y = self.peek(self.attribute(sprite, 0));
        if y == END_OF_SPRITES {
            self.stop_search(sprite);
            return;
        }
        let height = 8 << ((self.regs[1] >> 1) & 1) << (self.regs[1] & 1);
        if count.wrapping_sub(y) < height {
            if self.search.count < 4 {
                self.search.list[usize::from(self.search.count)] = sprite;
                self.search.count += 1;
            } else {
                if !self.fifth_flag && !self.frame_flag {
                    self.fifth_number = sprite;
                    self.fifth_flag = true;
                }
                self.stop_search(sprite);
                return;
            }
        }
        if sprite == 31 {
            self.stop_search(sprite);
        }
    }

    fn stop_search(&mut self, sprite: u8) {
        self.search.done = true;
        if !self.fifth_flag {
            self.fifth_number = sprite;
        }
    }

    /// One of the six reads for found sprite `k` (Guttag, "Pattern and sprite processing"). The
    /// vertical position is read again, and the count minus it is the row of the pattern; halved
    /// when magnified. A 16 x 16 pattern is four 8-byte blocks from its name with the low two bits
    /// clear: the left column's 16 rows, then the right's (TI data manual, figure 2-21 and table
    /// 3-2), and an 8 x 8 one has no right byte. SIZE and MAG are taken when the position is read
    /// again, and kept for the line (guess: the documents do not say when they are sampled).
    fn sprite_read(&mut self, k: u8, part: timing::Part) {
        use timing::Part;
        let k = usize::from(k);
        if part == Part::Y {
            if k >= usize::from(self.search.count) {
                return;
            }
            let count = self.search_count(false).unwrap_or(0);
            let y = self.peek(self.attribute(self.search.list[k], 0));
            let s = &mut self.next[k];
            s.row = count.wrapping_sub(y);
            s.size = self.regs[1] & 2 != 0;
            s.mag = self.regs[1] & 1 != 0;
            self.next_count = k as u8 + 1;
            return;
        }
        if k >= usize::from(self.next_count) {
            return;
        }
        let sprite = self.search.list[k];
        let s = self.next[k];
        let value = match part {
            Part::Y => unreachable!("read above"),
            Part::X => self.peek(self.attribute(sprite, 1)),
            Part::Name => self.peek(self.attribute(sprite, 2)),
            Part::Tag => self.peek(self.attribute(sprite, 3)),
            Part::Left | Part::Right => {
                let right = part == Part::Right;
                if right && !s.size {
                    0
                } else {
                    let row = u16::from(if s.mag { s.row >> 1 } else { s.row });
                    let base = u16::from(self.regs[6]) << 11;
                    let name = u16::from(s.name);
                    let address = if s.size {
                        base | ((name & 0xFC) << 3) | (u16::from(right) << 4) | (row & 15)
                    } else {
                        base | (name << 3) | (row & 7)
                    };
                    self.peek(address)
                }
            }
        };
        let s = &mut self.next[k];
        match part {
            Part::Y => {}
            Part::X => s.x = value,
            Part::Name => s.name = value,
            Part::Tag => s.tag = value,
            Part::Left => s.pattern[0] = value,
            Part::Right => s.pattern[1] = value,
        }
    }

    /// Makes this line's sprite pixels from its sprites.
    ///
    /// A sprite starts at its horizontal position, 32 dots to the left when its early clock bit is
    /// set (TI data manual, section 2.4.5), and a magnified one draws each bit as two dots. The
    /// lowest-numbered sprite with a pixel and a colour other than 0 shows (section 2.4). Two
    /// sprites with a pixel on the same dot set the coincidence flag, whatever their colours
    /// (section 2.3.2), when that dot is drawn. Only the 256 dots of the picture are checked
    /// (guess: TI says that sprites "partially or completely off the screen are also considered",
    /// and does not say whether their dots off the screen are compared).
    pub(crate) fn make_sprite_line(&mut self) {
        self.sprite_line = [0; WIDTH];
        for s in &self.shown[..usize::from(self.shown_count)] {
            let bits =
                if s.size { u16::from_be_bytes(s.pattern) } else { u16::from(s.pattern[0]) << 8 };
            if bits == 0 {
                continue;
            }
            let mag = u8::from(s.mag);
            let width = (if s.size { 16 } else { 8 }) << mag;
            let start = i16::from(s.x) - if s.tag & 0x80 != 0 { 32 } else { 0 };
            let colour = s.tag & 0x0F;
            for i in 0..width {
                let x = start + i;
                if !(0..WIDTH as i16).contains(&x) || bits & (0x8000 >> (i >> mag)) == 0 {
                    continue;
                }
                let dot = &mut self.sprite_line[x as usize];
                if *dot & SPRITE != 0 {
                    *dot |= BOTH;
                } else {
                    *dot |= SPRITE;
                }
                if *dot & 0x0F == 0 {
                    *dot |= colour;
                }
            }
        }
    }
}

#[cfg(test)]
mod span_tests {
    use crate::timing::DOTS;
    use crate::{Vdp, Video};
    use forge_state::{StateIo, Stateful};

    fn state(vdp: &mut Vdp) -> Vec<u8> {
        let mut io = StateIo::save();
        vdp.state(&mut io);
        io.into_bytes()
    }

    /// A VDP with random memory and the registers of a mode, sprites included.
    fn random_vdp(seed: u64, regs: [u8; 8]) -> Vdp {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut vdp = Vdp::new(Video::Ntsc);
        for byte in vdp.vram.iter_mut() {
            *byte = next() as u8;
        }
        // Sprite positions spread over the picture, and an end mark now and then.
        for k in 0..32 {
            vdp.vram[0x1B00 + 4 * k] = (next() % 200) as u8;
        }
        if seed.is_multiple_of(3) {
            vdp.vram[0x1B00 + 4 * (seed as usize % 32)] = 208;
        }
        vdp.regs = regs;
        vdp
    }

    #[test]
    fn spans_of_any_length_draw_as_one_dot_at_a_time() {
        let modes = [
            [0x00, 0xE0, 0x06, 0x80, 0x00, 0x36, 0x07, 0xF4], // Graphics I
            [0x02, 0xE2, 0x06, 0xFF, 0x03, 0x36, 0x07, 0x14], // Graphics II, 16 x 16 sprites
            [0x02, 0xE3, 0x0E, 0x9F, 0x00, 0x36, 0x07, 0x14], // Graphics II, magnified, masks
            [0x00, 0xE8, 0x06, 0x80, 0x00, 0x36, 0x07, 0x14], // Multicolour
            [0x00, 0xF0, 0x02, 0x80, 0x00, 0x36, 0x07, 0xF4], // Text
            [0x02, 0xF0, 0x02, 0x80, 0x03, 0x36, 0x07, 0xF4], // Text with three tables
            [0x00, 0xF8, 0x02, 0x80, 0x00, 0x36, 0x07, 0xF4], // Bars
            [0x00, 0xA0, 0x06, 0x80, 0x00, 0x36, 0x07, 0xF4], // blanked
        ];
        for (m, regs) in modes.into_iter().enumerate() {
            for seed in 1..4u64 {
                let mut dots = random_vdp(seed + 10 * m as u64, regs);
                let mut spans = dots.clone();
                let mut cut = seed;
                // Two frames and a bit, the spans cut at places that move about.
                for _ in 0..(2 * 262 + 30) {
                    for _ in 0..DOTS {
                        dots.step_dot();
                    }
                    while spans.dot != 0 || spans.time < dots.time {
                        cut = cut.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                        let room = DOTS - spans.dot;
                        let end = spans.dot + 1 + (cut >> 33) as u16 % room;
                        spans.run_span(end);
                        if spans.time >= dots.time {
                            break;
                        }
                    }
                    assert_eq!(spans.time, dots.time);
                }
                let case = format!("mode {m}, seed {seed}");
                assert!(spans.drawing == dots.drawing, "{case}: the picture differs");
                assert!(spans.finished == dots.finished, "{case}: the last picture differs");
                assert_eq!(state(&mut spans), state(&mut dots), "{case}");
            }
        }
    }
}
