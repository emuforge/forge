//! A CPU that writes to the VDP with its own clock, for the tests.
#![allow(dead_code)]

use forge_tms9918::{LINE, Vdp, Video};

/// Input clocks between two accesses: more than an OUT instruction's 11 Z80 cycles.
pub const STEP: u64 = 40;

/// The tables that most tests use (Graphics I): names at $1800, colours at $2000, patterns at 0,
/// sprite attributes at $1B00 and sprite patterns at $3800.
pub const NAMES: u16 = 0x1800;
pub const COLOURS: u16 = 0x2000;
pub const PATTERNS: u16 = 0x0000;
pub const SPRITES: u16 = 0x1B00;
pub const SPRITE_PATTERNS: u16 = 0x3800;

pub struct Rig {
    pub vdp: Vdp,
    pub t: u64,
}

impl Rig {
    /// A VDP with 16K addressing and the display blanked.
    pub fn new(video: Video) -> Self {
        let mut rig = Rig { vdp: Vdp::new(video), t: 0 };
        rig.reg(1, 0x80);
        rig
    }

    /// Graphics I with the tables above, the display on, sprites ended at sprite 0, backdrop
    /// `backdrop`, and all of memory 0.
    pub fn graphics1(backdrop: u8) -> Self {
        let mut rig = Rig::new(Video::Ntsc);
        rig.reg(0, 0x00);
        rig.reg(2, (NAMES >> 10) as u8);
        rig.reg(3, (COLOURS >> 6) as u8);
        rig.reg(4, (PATTERNS >> 11) as u8);
        rig.reg(5, (SPRITES >> 7) as u8);
        rig.reg(6, (SPRITE_PATTERNS >> 11) as u8);
        rig.reg(7, backdrop);
        rig.write(SPRITES, &[208]);
        rig.reg(1, 0xC0);
        rig
    }

    pub fn control(&mut self, value: u8) {
        self.vdp.write_control(value, self.t);
        self.t += STEP;
    }

    pub fn reg(&mut self, number: u8, value: u8) {
        self.control(value);
        self.control(0x80 | number);
    }

    pub fn write(&mut self, address: u16, bytes: &[u8]) {
        self.control(address as u8);
        self.control(0x40 | (address >> 8) as u8);
        for &b in bytes {
            self.vdp.write_data(b, self.t);
            self.t += STEP;
        }
    }

    pub fn read(&mut self, address: u16, n: usize) -> Vec<u8> {
        self.control(address as u8);
        self.control((address >> 8) as u8 & 0x3F);
        (0..n)
            .map(|_| {
                let b = self.vdp.read_data(self.t);
                self.t += STEP;
                b
            })
            .collect()
    }

    pub fn status(&mut self) -> u8 {
        let s = self.vdp.read_status(self.t);
        self.t += STEP;
        s
    }

    /// Runs to the end of the first frame whose picture starts after now, and gives the picture.
    /// The clock is then one dot later, where the frame flag can be seen.
    pub fn frame(&mut self) -> Vec<u8> {
        self.vdp.run_to(self.t);
        let mut end = self.vdp.frame_end();
        if end - 192 * LINE < self.t {
            end += self.vdp.frame_length();
        }
        self.vdp.run_to(end);
        self.t = end + 2;
        self.vdp.picture().pixels.to_vec()
    }

    /// The start of line `line` of the frame that is being drawn now (or the next, once the
    /// picture's lines are past).
    pub fn line_start(&mut self, line: u64) -> u64 {
        self.vdp.run_to(self.t);
        let frame = self.vdp.frame_length();
        let start = self.t - self.t % frame;
        let at = start + line * LINE;
        if at < self.t { at + frame } else { at }
    }
}

pub fn px(picture: &[u8], x: usize, y: usize) -> u8 {
    picture[y * 256 + x]
}

pub fn row(picture: &[u8], y: usize) -> &[u8] {
    &picture[y * 256..(y + 1) * 256]
}
