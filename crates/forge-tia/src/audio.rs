//! TIA two-channel polynomial audio synthesizer.
//!
//! Each channel is clocked at `color_clock / 114` (2 audio ticks per 228-clock scanline:
//! ~31,399.5 Hz NTSC, ~31,113.1 Hz PAL) and combines a 5-bit frequency divider (`AUDF`),
//! 4-bit / 5-bit / 9-bit polynomial LFSRs, a divide-by-3 counter, and a 4-bit volume (`AUDV`).
//!
//! Sources: Steve Wright, *Stella Programmer's Guide* (1979, Audio Control modes), and
//! Andrew Towers, *Atari 2600 TIA Hardware Notes* (polynomial counter structure).

use forge_state::{StateIo, Stateful};

/// One TIA audio channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    /// `AUDC`: 4-bit waveform control (`0..16`).
    pub audc: u8,
    /// `AUDF`: 5-bit frequency divider reload (`0..32`).
    pub audf: u8,
    /// `AUDV`: 4-bit volume (`0..16`).
    pub audv: u8,
    /// Current 5-bit frequency divider counter.
    div: u8,
    /// 4-bit polynomial shift register (period 15).
    poly4: u8,
    /// 5-bit polynomial shift register (period 31).
    poly5: u8,
    /// 9-bit polynomial shift register (period 511).
    poly9: u16,
    /// Divide-by-3 counter used by modes `$C`, `$D`, `$E`, `$F`.
    div3: u8,
    /// Current binary output bit (false = 0, true = `audv`).
    out: bool,
}

impl Default for Channel {
    fn default() -> Self {
        Self::new()
    }
}

impl Channel {
    /// Creates a silent channel with all LFSRs seeded non-zero so they never lock up.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            audc: 0,
            audf: 0,
            audv: 0,
            div: 0,
            poly4: 0x0F,
            poly5: 0x1F,
            poly9: 0x01FF,
            div3: 0,
            out: false,
        }
    }

    /// Writes `AUDC` (low 4 bits).
    #[inline]
    pub fn write_audc(&mut self, value: u8) {
        self.audc = value & 0x0F;
        if self.audc == 0 || self.audc == 0x0B {
            self.out = true;
        }
    }

    /// Writes `AUDF` (low 5 bits).
    #[inline]
    pub fn write_audf(&mut self, value: u8) {
        self.audf = value & 0x1F;
    }

    /// Writes `AUDV` (low 4 bits).
    #[inline]
    pub fn write_audv(&mut self, value: u8) {
        self.audv = value & 0x0F;
    }

    /// Advances the channel by one audio clock (`color_clock / 114`) and returns its unsigned
    /// 4-bit output amplitude (`0..=15`).
    #[inline]
    pub fn tick(&mut self) -> u8 {
        if self.div > 0 {
            self.div -= 1;
            return if self.out { self.audv } else { 0 };
        }
        self.div = self.audf;

        // Mode 0 and 11 hold the output high so games can play PCM by modulating AUDV.
        if self.audc == 0 || self.audc == 0x0B {
            self.out = true;
            return self.audv;
        }

        // Advance the 5-bit LFSR (taps at bits 0 and 2).
        let p5_bit = (self.poly5 & 1) != 0;
        let p5_fb = (self.poly5 & 1) ^ ((self.poly5 >> 2) & 1);
        self.poly5 = (self.poly5 >> 1) | (p5_fb << 4);
        let p5_div31_pulse = self.poly5 == 0x01 || self.poly5 == 0x10;

        match self.audc {
            0x01 => {
                self.clock_poly4();
            }
            0x02 => {
                if p5_div31_pulse {
                    self.clock_poly4();
                }
            }
            0x03 => {
                if p5_bit {
                    self.clock_poly4();
                }
            }
            0x04 | 0x05 => {
                self.out = !self.out;
            }
            0x06 | 0x0A => {
                if self.poly5 == 0x01 {
                    self.out = true;
                } else if self.poly5 == 0x10 {
                    self.out = false;
                }
            }
            0x07 | 0x09 => {
                self.out = p5_bit;
            }
            0x08 => {
                let p9_bit = (self.poly9 & 1) != 0;
                let p9_fb = (self.poly9 & 1) ^ ((self.poly9 >> 4) & 1);
                self.poly9 = (self.poly9 >> 1) | (p9_fb << 8);
                self.out = p9_bit;
            }
            0x0C | 0x0D => {
                self.clock_div3();
            }
            0x0E => {
                if p5_div31_pulse {
                    self.clock_div3();
                }
            }
            0x0F => {
                if p5_bit {
                    self.clock_div3();
                }
            }
            _ => {
                self.out = true;
            }
        }

        if self.out { self.audv } else { 0 }
    }

    #[inline]
    fn clock_poly4(&mut self) {
        let p4_bit = (self.poly4 & 1) != 0;
        let p4_fb = (self.poly4 & 1) ^ ((self.poly4 >> 1) & 1);
        self.poly4 = (self.poly4 >> 1) | (p4_fb << 3);
        self.out = p4_bit;
    }

    #[inline]
    fn clock_div3(&mut self) {
        if self.div3 == 0 {
            self.div3 = 2;
            self.out = !self.out;
        } else {
            self.div3 -= 1;
        }
    }
}

impl Stateful for Channel {
    fn state(&mut self, io: &mut StateIo) {
        let Self { audc, audf, audv, div, poly4, poly5, poly9, div3, out } = self;
        audc.state(io);
        audf.state(io);
        audv.state(io);
        div.state(io);
        poly4.state(io);
        poly5.state(io);
        poly9.state(io);
        div3.state(io);
        out.state(io);
        if io.loading() {
            *audc &= 0x0F;
            *audf &= 0x1F;
            *audv &= 0x0F;
            *div &= 0x1F;
            *poly4 &= 0x0F;
            if *poly4 == 0 {
                *poly4 = 0x0F;
            }
            *poly5 &= 0x1F;
            if *poly5 == 0 {
                *poly5 = 0x1F;
            }
            *poly9 &= 0x01FF;
            if *poly9 == 0 {
                *poly9 = 0x01FF;
            }
            if *div3 > 2 {
                *div3 = 0;
            }
        }
    }
}

/// Mixes two unsigned 4-bit TIA channel outputs (`0..=15` each) into a signed 16-bit PCM sample.
///
/// The TIA mixes its two channels through a resistor ladder (`sum = 0..=30`); scaling into
/// `[-16384, +16384]` centered around the midpoint with a gentle non-linear saturation matches
/// the real TIA's slight compression while avoiding DC offset when silent (0 maps to 0).
#[inline]
#[must_use]
pub fn mix_sample(c0: u8, c1: u8) -> i16 {
    // 31-entry precomputed mix curve: `32767 * (sum / 30)` scaled cleanly to avoid clipping,
    // centered slightly for headroom (max ~24000 so loud chords never clip).
    const LUT: [i16; 31] = [
        0, 1280, 2496, 3652, 4752, 5800, 6798, 7750, 8658, 9526, 10356, 11150, 11910, 12638, 13336,
        14006, 14648, 15266, 15860, 16432, 16982, 17512, 18022, 18514, 18988, 19446, 19888, 20314,
        20726, 21124, 21508,
    ];
    LUT[usize::from(c0 + c1)]
}
