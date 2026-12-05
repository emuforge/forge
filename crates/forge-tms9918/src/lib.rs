//! The TI TMS9918A video display processor (and the PAL TMS9929A), our own implementation from
//! public documentation and tests.
//!
//! **What it rests on** is listed in the crate's `README.md`, and `docs/hw/vdp.md` describes the
//! chip; each rule's comment names its source, and says "guess" where none settles it.
//!
//! # The contract with a machine
//!
//! - **Time** is counted in the VDP's input clock (10.738635 MHz: two per dot, 684 per line of 342
//!   dots) since power on, which is the first dot of the first line of the picture. A Z80 at the
//!   CPUCLK output runs one cycle per three of them.
//! - **It runs late:** nothing is drawn until a register write, a status read or [`Vdp::run_to`]
//!   names a time. Then it catches up to that exact dot first, drawing whole lines in one go where
//!   nothing comes between, the rest of a line as one span, and a column's 8 dots at once. The
//!   CPU's other accesses draw nothing: a write to memory waits in a queue and goes in when the
//!   drawing reaches its time, and a read takes the byte that memory holds after the writes before
//!   it. The result is the same as running it dot by dot (tests compare both).
//!   [`Vdp::int`] and [`Vdp::next_int`] answer without drawing.
//! - The picture is the 256 x 192 active area, as colour numbers 0 to 15 ([`palette`] makes them
//!   RGB from TI's published voltages). Colour 0 is where every plane is transparent: black.
//! - It allocates nothing after [`Vdp::new`], has no threads and no `unsafe`, and its state is plain
//!   data ([`forge_state::Stateful`]).
#![forbid(unsafe_code)]

mod draw;
mod palette;
mod state;
mod timing;

pub use palette::palette;
use timing::{CpuSlots, DOTS};

/// Which chip: the NTSC one (262 lines) or the PAL one (313 lines).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Video {
    /// TMS9918A: 10,738,635 / (684 x 262), 59.92 frames a second.
    #[default]
    Ntsc,
    /// TMS9929A: 313 lines (TI data manual, section 3.6.2) from the same 10.738635 MHz crystal
    /// (section 3.6; Charles MacDonald's SC-3000H notes, section 2, say the PAL SC-3000H's crystal
    /// drives its TMS9929A directly), so 10,738,635 / (684 x 313), 50.16 frames a second.
    Pal,
}

/// Input clocks in a line.
pub const LINE: u64 = 684;

/// Bytes of video memory.
pub const VRAM_SIZE: usize = 0x4000;

/// Dots in a row of the picture.
pub const WIDTH: usize = 256;

/// Rows of the picture.
pub const HEIGHT: usize = 192;

/// Lines of the picture, from which the frame flag is set (TI data manual, section 2.3.1: "at the
/// end of the raster scan of the last line of the active display").
const ACTIVE_LINES: u16 = 192;

/// Input clocks from a port access until the VDP can make the memory access: "approximately 2
/// microseconds" (TI data manual, section 2.1.5). 22 clocks is 2.05 microseconds (guess: the
/// manual gives no exact count).
const ACCESS_DELAY: u64 = 22;

/// The bits that each register keeps.
pub(crate) const KEPT: [u8; 8] = [0x03, 0xFB, 0x0F, 0xFF, 0x07, 0x7F, 0x07, 0xFF];

/// A frame's finished picture.
#[derive(Clone, Copy, Debug)]
pub struct Picture<'a> {
    /// Colour numbers, a row after another.
    pub pixels: &'a [u8],
    /// Dots in a row.
    pub width: usize,
    /// Rows.
    pub height: usize,
}

/// What the VDP fetched for the next column, before it moves into the shift register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fetched {
    /// The name read last.
    pub name: u8,
    /// The colour byte read last.
    pub colour: u8,
    /// The colour byte that goes with the pattern byte.
    pub latched: u8,
    /// The pattern byte read last.
    pub pattern: u8,
}

/// The shift register that the pixels come out of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shift {
    /// The pattern bits, the first pixel in bit 7.
    pub pattern: u8,
    /// Colour 1 in the high four bits and colour 0 in the low four.
    pub colours: u8,
    /// The colours are register 7's, read as each pixel is drawn (text mode).
    pub text: bool,
}

/// The search for the sprites of the next line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Search {
    /// Sprites found.
    pub count: u8,
    /// Their numbers, in the order found.
    pub list: [u8; 4],
    /// It stopped: a fifth sprite, a vertical position of 208, or the last sprite.
    pub done: bool,
}

/// A sprite of a line, as its six reads left it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sprite {
    /// The row of its pattern on this line, before a magnified sprite halves it.
    pub row: u8,
    /// Horizontal position.
    pub x: u8,
    /// Pattern name.
    pub name: u8,
    /// Early clock (bit 7) and colour (bits 3 to 0).
    pub tag: u8,
    /// Left and right pattern bytes.
    pub pattern: [u8; 2],
    /// 16 x 16 (register 1's SIZE when its vertical position was read again).
    pub size: bool,
    /// Magnified (register 1's MAG then).
    pub mag: bool,
}

/// A CPU write that is done, and the time from which the picture sees it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Write {
    pub time: u64,
    pub address: u16,
    pub value: u8,
}

/// The writes that the drawing has not reached, oldest first. A full queue makes the VDP catch up.
#[derive(Clone, Debug)]
pub(crate) struct Writes {
    items: [Write; 64],
    head: usize,
    len: usize,
}

impl Default for Writes {
    fn default() -> Self {
        Self { items: [Write::default(); 64], head: 0, len: 0 }
    }
}

impl Writes {
    fn is_full(&self) -> bool {
        self.len == self.items.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.head == self.len
    }

    fn push(&mut self, write: Write) {
        self.items[self.len] = write;
        self.len += 1;
    }

    fn first(&self) -> Option<Write> {
        (!self.is_empty()).then(|| self.items[self.head])
    }

    fn pop(&mut self) {
        self.head += 1;
        if self.head == self.len {
            self.head = 0;
            self.len = 0;
        }
    }

    /// The time of the last write, if there is one.
    pub(crate) fn last_time(&self) -> Option<u64> {
        (!self.is_empty()).then(|| self.items[self.len - 1].time)
    }

    /// The value of the last write to `cell`, where `cell_of` gives a write's cell.
    fn last_to(&self, cell: usize, cell_of: impl Fn(u16) -> usize) -> Option<u8> {
        self.items[self.head..self.len]
            .iter()
            .rev()
            .find(|w| cell_of(w.address) == cell)
            .map(|w| w.value)
    }
}

/// A CPU access that waits for its slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pending {
    /// 0: none, 1: a read into the read-ahead buffer, 2: a write.
    pub kind: u8,
    /// The address.
    pub address: u16,
    /// The byte to write.
    pub value: u8,
    /// The time of the slot.
    pub time: u64,
}

pub(crate) const NO_ACCESS: u8 = 0;
pub(crate) const READ: u8 = 1;
pub(crate) const WRITE: u8 = 2;

/// The display mode that the three mode bits select.
///
/// TI documents four (data manual, section 2.2.2). The other four are Sean Young's "TMS9918A,
/// almost complete description", sections 3.5 to 3.7, and Charles MacDonald's "Sega Master
/// System VDP documentation", section 6, which agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Graphics I: M1 = M2 = M3 = 0.
    Graphics1,
    /// Graphics II: M3.
    Graphics2,
    /// Multicolour: M2.
    Multicolour,
    /// Multicolour with Graphics II's three pattern tables: M2 and M3 (Young's "mode 2+3").
    Multicolour3,
    /// Text: M1.
    Text,
    /// Text with Graphics II's three pattern tables: M1 and M3 (Young's "mode 1+2").
    Text3,
    /// M1 and M2, with or without M3: in each character 4 dots of the text colour and 2 of the
    /// backdrop, and the tables are not used (Young, section 3.7).
    Bars,
}

impl Mode {
    /// The text modes: 40 characters of 6 dots, and no sprites (TI data manual, section 2.4.4).
    pub fn is_text(self) -> bool {
        matches!(self, Mode::Text | Mode::Text3 | Mode::Bars)
    }
}

/// A VDP with its 16 KB of video memory.
#[derive(Clone, Debug)]
pub struct Vdp {
    video: Video,
    /// Video memory, at the addresses that the 16K setting of register 1 gives.
    pub(crate) vram: Box<[u8; VRAM_SIZE]>,
    pub(crate) regs: [u8; 8],
    pub(crate) frame_flag: bool,
    pub(crate) fifth_flag: bool,
    pub(crate) collision: bool,
    pub(crate) fifth_number: u8,
    /// The first byte of a control pair has come.
    pub(crate) second: bool,
    pub(crate) first: u8,
    pub(crate) address: u16,
    pub(crate) buffer: u8,
    pub(crate) pending: Pending,
    /// The CPU's writes that are done but that the drawing has not reached: they go into video
    /// memory when it does. Empty after [`Vdp::run_to`] to the CPU's time, so not saved.
    pub(crate) queue: Writes,
    /// The start of the next dot to draw.
    pub(crate) time: u64,
    /// That dot's line in the frame, 0 the first of the picture (from `time`).
    pub(crate) line: u16,
    /// That dot in its line (from `time`).
    pub(crate) dot: u16,
    pub(crate) fetched: Fetched,
    pub(crate) shift: Shift,
    pub(crate) search: Search,
    /// The sprites read for the next line.
    pub(crate) next: [Sprite; 4],
    pub(crate) next_count: u8,
    /// The sprites of this line.
    pub(crate) shown: [Sprite; 4],
    pub(crate) shown_count: u8,
    /// This line's sprite pixels, from `shown`: a colour in bits 3 to 0, [`draw::SPRITE`] where a
    /// sprite has a pixel and [`draw::BOTH`] where two have.
    pub(crate) sprite_line: [u8; WIDTH],
    /// The picture being drawn.
    pub(crate) drawing: Box<[u8; WIDTH * HEIGHT]>,
    /// The last finished one.
    pub(crate) finished: Box<[u8; WIDTH * HEIGHT]>,
}

impl Vdp {
    /// A VDP at power on, at the first dot of the first line of the picture.
    ///
    /// Reset clears registers 0 and 1 (TI data manual, section 2.1.7), so the screen is blanked.
    /// The other registers, the status, the memory and where in the frame it starts are not
    /// documented: zeros, and the start of the picture (guess).
    #[must_use]
    pub fn new(video: Video) -> Self {
        let vram = vec![0; VRAM_SIZE].into_boxed_slice().try_into().expect("the length is right");
        let picture = || vec![0; WIDTH * HEIGHT].into_boxed_slice().try_into().expect("same");
        Self {
            video,
            vram,
            regs: [0; 8],
            frame_flag: false,
            fifth_flag: false,
            collision: false,
            fifth_number: 0,
            second: false,
            first: 0,
            address: 0,
            buffer: 0,
            pending: Pending::default(),
            queue: Writes::default(),
            time: 0,
            line: 0,
            dot: 0,
            fetched: Fetched::default(),
            shift: Shift::default(),
            search: Search::default(),
            next: [Sprite::default(); 4],
            next_count: 0,
            shown: [Sprite::default(); 4],
            shown_count: 0,
            sprite_line: [0; WIDTH],
            drawing: picture(),
            finished: picture(),
        }
    }

    /// Which chip it is.
    #[must_use]
    pub fn video(&self) -> Video {
        self.video
    }

    /// Lines in a frame: 262 for the TMS9918A and 313 for the TMS9929A (TI data manual, section
    /// 3.6.2).
    #[must_use]
    pub fn lines(&self) -> u64 {
        match self.video {
            Video::Ntsc => 262,
            Video::Pal => 313,
        }
    }

    /// Input clocks in a frame.
    #[must_use]
    pub fn frame_length(&self) -> u64 {
        self.lines() * LINE
    }

    /// A write to the data port (MODE = 0).
    ///
    /// The byte goes to the address, which then counts up (TI data manual, section 2.1.3), and
    /// wraps from $3FFF to 0 (Young, section 2.1). It is also kept as the read-ahead byte
    /// (MacDonald, SC-3000H notes, section 6). A data port access ends a half-written control pair
    /// (Young, section 2.3).
    pub fn write_data(&mut self, value: u8, at: u64) {
        self.second = false;
        self.settle(at);
        self.buffer = value;
        self.access(WRITE, value, at);
    }

    /// A write to the control port (MODE = 1).
    ///
    /// Bytes come in pairs (TI data manual, table 2-1). With bit 7 of the second set, the first is
    /// written to register `second & 7`, whose bits 6 to 3 are ignored (MacDonald, SC-3000H notes,
    /// section 6; Young, section 2.2). Otherwise the pair is an address, and with bit 6 clear the
    /// VDP reads ahead from it (section 2.1.5). Both pairs leave the address at their 14 bits: TI
    /// says that a register write "destroys" the address (section 2.1.2), and what it holds then
    /// is not documented (guess: the pair, as for an address).
    pub fn write_control(&mut self, value: u8, at: u64) {
        if !self.second {
            self.first = value;
            self.second = true;
            return;
        }
        self.second = false;
        self.address = (u16::from(value & 0x3F) << 8) | u16::from(self.first);
        if value & 0x80 != 0 {
            // A register changes what is drawn from here on.
            self.catch_up(at);
            self.write_register(value & 7, self.first);
        } else if value & 0x40 == 0 {
            self.access(READ, 0, at);
        }
    }

    /// A read of the data port: the read-ahead byte, after which the VDP reads the next one
    /// (TI data manual, section 2.1.5; Young, section 2.1).
    pub fn read_data(&mut self, at: u64) -> u8 {
        self.second = false;
        self.settle(at);
        let value = self.buffer;
        self.access(READ, 0, at);
        value
    }

    /// A read of the status register, which clears its flags and the interrupt.
    ///
    /// Bit 7 is the frame flag, 6 the fifth sprite flag, 5 the coincidence flag and 4 to 0 a
    /// sprite's number (TI data manual, figure 2-3). The read clears the three flags (sections
    /// 2.3.1 to 2.3.3) and a half-written control pair (section 2.1.2).
    pub fn read_status(&mut self, at: u64) -> u8 {
        self.catch_up(at);
        let value = self.status();
        self.frame_flag = false;
        self.fifth_flag = false;
        self.collision = false;
        self.second = false;
        value
    }

    /// The status register as a read would see it now, without clearing anything (for debuggers;
    /// [`Vdp::run_to`] first).
    #[must_use]
    pub fn status(&self) -> u8 {
        (u8::from(self.frame_flag) << 7)
            | (u8::from(self.fifth_flag) << 6)
            | (u8::from(self.collision) << 5)
            | self.fifth_number
    }

    /// The `/INT` output at `at`: true while it is low.
    ///
    /// It is low while the frame flag and register 1's IE bit are both set (TI data manual,
    /// section 2.1.6), so setting IE while the flag is set takes it low at once (Young, section
    /// 2.4). This draws nothing.
    pub fn int(&mut self, at: u64) -> bool {
        if self.regs[1] & 0x20 == 0 {
            return false;
        }
        self.frame_flag || self.next_flag() < at
    }

    /// The first time at or after `at` where `/INT` could go low, if nothing is written before.
    /// `u64::MAX` while IE is clear.
    #[must_use]
    pub fn next_int(&self, at: u64) -> u64 {
        if self.regs[1] & 0x20 == 0 {
            u64::MAX
        } else if self.frame_flag {
            at
        } else {
            at.max(self.next_flag() + 1)
        }
    }

    /// The start of the next first dot of line 192 that has not been drawn: the frame flag is set
    /// as it is drawn, and seen by an access after its start (the documents do not place it in
    /// the line: guess).
    fn next_flag(&self) -> u64 {
        let frame = self.frame_length();
        let start = self.time - self.time % frame + u64::from(ACTIVE_LINES) * LINE;
        if self.time <= start { start } else { start + frame }
    }

    /// When the frame now being drawn is finished: the first dot after its last active line.
    #[must_use]
    pub fn frame_end(&self) -> u64 {
        let frame = self.frame_length();
        let end = self.time - self.time % frame + u64::from(ACTIVE_LINES) * LINE;
        if self.time < end { end } else { end + frame }
    }

    /// Catches up to `at`: every dot that starts before it is drawn.
    pub fn run_to(&mut self, at: u64) {
        self.catch_up(at);
    }

    /// The last finished picture.
    #[must_use]
    pub fn picture(&self) -> Picture<'_> {
        Picture { pixels: &self.finished[..], width: WIDTH, height: HEIGHT }
    }

    /// The video memory, at the addresses that the 16K setting of register 1 forms (for
    /// debuggers and tests). The CPU's latest writes are in it after [`Vdp::run_to`] to its time.
    #[must_use]
    pub fn vram(&self) -> &[u8; VRAM_SIZE] {
        &self.vram
    }

    /// Registers 0 to 7, with the bits that they keep.
    #[must_use]
    pub fn registers(&self) -> [u8; 8] {
        self.regs
    }

    /// The CPU's address register.
    #[must_use]
    pub fn address(&self) -> u16 {
        self.address
    }

    /// The time that it has caught up to: the start of the next dot to draw.
    #[must_use]
    pub fn time(&self) -> u64 {
        self.time
    }

    /// Writes a register. The bits that TI's figure 2-3 shows as 0 have no use (Young, section
    /// 1.2: "doesn't make any difference"; MacDonald, SC-3000H notes, section 6, for registers 0
    /// and 1), and are not kept.
    fn write_register(&mut self, number: u8, value: u8) {
        let n = usize::from(number);
        self.regs[n] = value & KEPT[n];
    }

    /// The mode that registers 0 and 1 select now.
    pub(crate) fn mode(&self) -> Mode {
        let m1 = self.regs[1] & 0x10 != 0;
        let m2 = self.regs[1] & 0x08 != 0;
        let m3 = self.regs[0] & 0x02 != 0;
        match (m1, m2, m3) {
            (false, false, false) => Mode::Graphics1,
            (false, false, true) => Mode::Graphics2,
            (false, true, false) => Mode::Multicolour,
            (false, true, true) => Mode::Multicolour3,
            (true, false, false) => Mode::Text,
            (true, false, true) => Mode::Text3,
            (true, true, _) => Mode::Bars,
        }
    }

    /// Register 1's BLANK bit: the picture is shown (TI data manual, section 2.2.2).
    pub(crate) fn shown(&self) -> bool {
        self.regs[1] & 0x40 != 0
    }

    /// Reads video memory at the address that the VDP forms.
    #[inline(always)]
    pub(crate) fn peek(&self, address: u16) -> u8 {
        self.vram[self.cell(address)]
    }

    /// Where an address of the VDP's is in memory. With register 1's 4/16K bit clear, the VDP
    /// sends address bits 12 and 13 in the place of bits 6 and 13 of a 16K address, so that all of
    /// memory is still reached, in another order (MacDonald, SC-3000H notes, section 6, measured
    /// on a TMS9929A; also quoted in Young, section 2.1).
    fn cell(&self, address: u16) -> usize {
        let a = usize::from(address & 0x3FFF);
        if self.regs[1] & 0x80 != 0 {
            a
        } else {
            (a & 0x3F) | (((a >> 12) & 1) << 6) | (((a >> 6) & 0x3F) << 7) | (a & 0x2000)
        }
    }

    /// Starts a memory access for the CPU at the address, which then counts up. A previous one
    /// that has not reached its slot is done first, now (the CPU was faster than TI allows,
    /// section 5.4's 8 microseconds, and what the chip does then is not documented: guess).
    fn access(&mut self, kind: u8, value: u8, at: u64) {
        self.settle(at);
        let time = self.cpu_slot(at + ACCESS_DELAY);
        self.pending = Pending { kind, address: self.address, value, time };
        self.address = (self.address + 1) & 0x3FFF;
    }

    /// Ends the waiting access, if there is one, for a CPU access at `at`: done at its slot, or at
    /// `at` if that comes first, as [`Vdp::finish_access`] would after catching up to `at`. That
    /// needs no drawing: a write waits in `queue` with that time, and a read takes the byte that
    /// memory holds after the writes before it.
    fn settle(&mut self, at: u64) {
        let Pending { kind, address, value, time } = self.pending;
        match kind {
            READ => {
                let cell = self.cell(address);
                self.buffer = self.queue.last_to(cell, |a| self.cell(a)).unwrap_or(self.vram[cell]);
            }
            WRITE => {
                if self.queue.is_full() {
                    self.catch_up(at);
                    if self.pending.kind == NO_ACCESS {
                        return;
                    }
                }
                self.queue.push(Write { time: time.min(at), address, value });
            }
            _ => {}
        }
        self.pending.kind = NO_ACCESS;
    }

    /// Does the waiting access now, if there is one; the read-ahead byte after it.
    fn finish_access(&mut self) -> u8 {
        let Pending { kind, address, value, .. } = self.pending;
        match kind {
            READ => self.buffer = self.peek(address),
            WRITE => {
                let cell = self.cell(address);
                self.vram[cell] = value;
            }
            _ => {}
        }
        self.pending.kind = NO_ACCESS;
        self.buffer
    }

    /// The start of the first CPU slot at or after `earliest`, as the registers are now.
    fn cpu_slot(&self, earliest: u64) -> u64 {
        let frame = self.frame_length();
        let mut time = earliest.next_multiple_of(2);
        loop {
            let place = time % frame;
            let line = (place / LINE) as u16;
            let dot = (place % LINE / 2) as u16;
            if timing::is_cpu_slot(self.cpu_slots(line), dot) {
                return time;
            }
            time += 2;
        }
    }

    /// Which slots of a line are the CPU's, as the registers are now.
    fn cpu_slots(&self, line: u16) -> CpuSlots {
        let lines = self.lines() as u16;
        let mode = self.mode();
        if !self.shown() {
            CpuSlots::Refresh
        } else if mode.is_text() {
            if line < ACTIVE_LINES { CpuSlots::Text } else { CpuSlots::Refresh }
        } else if line < ACTIVE_LINES || line == lines - 1 {
            if matches!(mode, Mode::Multicolour | Mode::Multicolour3) {
                CpuSlots::Multicolour
            } else {
                CpuSlots::Tiles
            }
        } else if line == lines - 2 {
            CpuSlots::RefreshThenSprites
        } else {
            CpuSlots::Refresh
        }
    }

    /// Draws every dot that starts before `at`, doing the CPU's waiting access at its slot.
    ///
    /// The queued writes go into memory at their times, before the waiting access: they came
    /// before it.
    pub(crate) fn catch_up(&mut self, at: u64) {
        while self.time < at {
            if let Some(write) = self.queue.first()
                && write.time <= self.time
            {
                self.queue.pop();
                let cell = self.cell(write.address);
                self.vram[cell] = write.value;
                continue;
            }
            let pending = self.pending.kind != NO_ACCESS;
            if pending && self.pending.time <= self.time {
                self.finish_access();
                continue;
            }
            let mut limit = at;
            if let Some(write) = self.queue.first() {
                limit = limit.min(write.time);
            }
            if pending {
                limit = limit.min(self.pending.time);
            }
            self.advance(limit);
        }
        // Writes done at the time that it reached: they were in memory before its next dot.
        while let Some(write) = self.queue.first()
            && write.time <= self.time
        {
            self.queue.pop();
            let cell = self.cell(write.address);
            self.vram[cell] = write.value;
        }
    }

    /// Draws some of the dots that start before `limit`: a whole line where it can, the quiet part
    /// of a line in one step, or else the rest of the line up to `limit` as a span.
    fn advance(&mut self, limit: u64) {
        let dots = (limit - self.time).div_ceil(2);
        if self.dot == 0 && dots >= u64::from(DOTS) {
            self.whole_line();
        } else if let Some(end) = self.quiet_until() {
            let n = (u64::from(end - self.dot)).min(dots) as u16;
            self.dot += n;
            self.time += 2 * u64::from(n);
            if self.dot == DOTS {
                self.next_line();
            }
        } else {
            let end = (u64::from(self.dot) + dots).min(u64::from(DOTS)) as u16;
            self.run_span(end);
        }
    }

    /// Where the dots from this one on do nothing that can be seen, the dot where that ends: the
    /// border lines after the picture, but for their first dot, and the line two before the
    /// picture until sprites are read at its end.
    fn quiet_until(&self) -> Option<u16> {
        let lines = self.lines() as u16;
        if self.dot == 0 {
            None
        } else if self.line >= ACTIVE_LINES && self.line < lines - 2 {
            Some(DOTS)
        } else if self.line == lines - 2 && self.dot < timing::EVAL_START {
            Some(timing::EVAL_START)
        } else {
            None
        }
    }

    /// Moves to the first dot of the next line.
    pub(crate) fn next_line(&mut self) {
        self.dot = 0;
        self.line += 1;
        if u64::from(self.line) == self.lines() {
            self.line = 0;
        }
    }

    /// Sets `line` and `dot` from `time`.
    pub(crate) fn place(&mut self) {
        let place = self.time % self.frame_length();
        self.line = (place / LINE) as u16;
        self.dot = (place % LINE / 2) as u16;
    }
}
