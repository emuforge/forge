//! Konami K053260 (KDSC) 4-channel PCM / 4-bit KADPCM sound synthesizer with dual-CPU
//! communication ports and sample ROM readback.
//!
//! Used in TMNT: Turtles in Time, The Simpsons, Sunset Riders, X-Men, Vendetta, Parodius Da!,
//! Asterix, and other early-1990s Konami arcade boards.
//!
//! Hardware summary:
//! - 4 channels addressing a 21-bit sample ROM space (`2 MiB`) via [`SampleMemory`];
//! - Signed 8-bit linear PCM or Konami 4-bit power-of-2 DPCM (KADPCM, low nibble first);
//! - 12-bit reloadable frequency up-counter clocked at `clock_hz`, giving sample playback
//!   rate `clock_hz / (4096 - pitch)` (as MAME's `k053260.cpp`, BSD-3-Clause, Ernesto Corvi &
//!   Alex W. Jackson, documents it);
//! - Per-channel 16-bit byte length, forward/reverse playback (`0x28` bits 7..4), loop (`0x2A`
//!   bits 3..0), 7-bit linear volume (`0..=127`), and 3-bit stereo panning (`0x2C`/`0x2D`);
//! - Dual-CPU 2-byte communication latches (`main_read`/`main_write` <-> sound regs `0x00..=0x03`);
//! - Sample ROM readback via register `0x2E` when enabled by `0x2F` bit 0;
//! - `forge-state` serialization (`K532` v1).

use forge_state::{StateIo, Stateful};

use crate::SampleMemory;

/// Standard K053260 master clock in Hz (`3.579545 MHz`).
pub const K053260_CLOCK_HZ: u32 = 3_579_545;

/// Master clocks per native stereo output sample (`128` -> `~27,965.2 Hz` at `3.579545 MHz`).
pub const CLOCKS_PER_SAMPLE: u32 = 128;

/// Frequency-counter ticks (one a master clock) per native output sample.
const TICKS_PER_SAMPLE: u32 = CLOCKS_PER_SAMPLE;

/// 21-bit sample ROM address mask (`2 MiB`).
pub const ROM_ADDR_MASK: u32 = 0x001F_FFFF;

/// Konami 4-bit KADPCM (DPCM) signed delta table (powers of two).
pub const KADPCM_DELTA: [i8; 16] = [0, 1, 2, 4, 8, 16, 32, 64, -128, -64, -32, -16, -8, -4, -2, -1];

/// 3-bit stereo pan gains `(left, right)` in `0..=256` (`0` = muted, `1` = full left,
/// `4` = center, `7` = full right).
const PAN_TABLE: [(i32, i32); 8] = [
    (0, 0),     // 0: no sound
    (256, 0),   // 1: full left
    (247, 66),  // 2
    (222, 128), // 3
    (181, 181), // 4: center (-3 dB equal power)
    (128, 222), // 5
    (66, 247),  // 6
    (0, 256),   // 7: full right
];

/// Decodes one 4-bit Konami KADPCM nibble, updating the 8-bit signed accumulator in place.
#[inline(always)]
pub fn decode_kadpcm_nibble(nibble: u8, acc: &mut i8) -> i16 {
    let delta = KADPCM_DELTA[usize::from(nibble & 0x0F)];
    *acc = acc.wrapping_add(delta);
    i16::from(*acc) << 8
}

/// Internal state of one K053260 voice channel.
#[derive(Debug, Clone, Default)]
struct Channel {
    pitch: u16,
    counter: u16,
    length: u16,
    start_addr: u32,
    volume: u8,
    pan: u8,
    playing: bool,
    loop_enable: bool,
    kadpcm: bool,
    reverse: bool,
    pos: u32,
    rem_bytes: u32,
    high_nibble: bool,
    dpcm_acc: i8,
    cur_sample: i16,
}

impl Channel {
    fn key_on<M: SampleMemory + ?Sized>(&mut self, mem: Option<&M>) {
        self.playing = true;
        // Hardware pre-increments byte position before the first sample read (`start +/- 1`).
        self.pos = if self.reverse {
            self.start_addr.wrapping_sub(1) & ROM_ADDR_MASK
        } else {
            (self.start_addr + 1) & ROM_ADDR_MASK
        };
        self.rem_bytes = u32::from(self.length);
        self.counter = self.pitch & 0x0FFF;
        self.high_nibble = false;
        self.dpcm_acc = 0;
        self.cur_sample = 0;
        if let Some(m) = mem {
            self.advance_sample(m);
        }
    }

    fn advance_sample<M: SampleMemory + ?Sized>(&mut self, mem: &M) {
        if self.rem_bytes == 0 {
            if self.loop_enable && self.length > 0 {
                // Loop resets the byte counter to 0, reading `start..=start+length`.
                self.pos = self.start_addr & ROM_ADDR_MASK;
                self.rem_bytes = u32::from(self.length) + 1;
                self.high_nibble = false;
                self.dpcm_acc = 0;
            } else {
                self.playing = false;
                self.cur_sample = 0;
                return;
            }
        }

        let byte = mem.read_byte(self.pos & ROM_ADDR_MASK);
        if self.kadpcm {
            let nibble = if self.high_nibble { (byte >> 4) & 0x0F } else { byte & 0x0F };
            self.cur_sample = decode_kadpcm_nibble(nibble, &mut self.dpcm_acc);
            if self.high_nibble {
                self.high_nibble = false;
                self.step_addr();
            } else {
                self.high_nibble = true;
            }
        } else {
            self.cur_sample = i16::from(byte as i8) << 8;
            self.step_addr();
        }
    }

    fn step_addr(&mut self) {
        if self.reverse {
            self.pos = self.pos.wrapping_sub(1) & ROM_ADDR_MASK;
        } else {
            self.pos = (self.pos + 1) & ROM_ADDR_MASK;
        }
        self.rem_bytes = self.rem_bytes.saturating_sub(1);
    }

    fn step_sample<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> (i32, i32) {
        if !self.playing {
            return (0, 0);
        }

        let mut acc = 0i64;
        let mut remaining = TICKS_PER_SAMPLE;
        let reload = u32::from(self.pitch & 0x0FFF);

        while remaining > 0 {
            if !self.playing {
                break;
            }
            let cur_cnt = u32::from(self.counter & 0x0FFF);
            let to_overflow = 4096 - cur_cnt;
            if remaining < to_overflow {
                acc += i64::from(self.cur_sample) * i64::from(remaining);
                self.counter = (cur_cnt + remaining) as u16;
                remaining = 0;
            } else {
                acc += i64::from(self.cur_sample) * i64::from(to_overflow);
                remaining -= to_overflow;
                self.counter = reload as u16;
                self.advance_sample(mem);
            }
        }

        let avg = (acc / i64::from(TICKS_PER_SAMPLE)) as i32;
        let vol_scaled = (avg * i32::from(self.volume & 0x7F)) >> 7;
        let (pan_l, pan_r) = PAN_TABLE[usize::from(self.pan & 0x07)];
        ((vol_scaled * pan_l) >> 8, (vol_scaled * pan_r) >> 8)
    }
}

/// Konami K053260 (KDSC) 4-channel PCM/KADPCM synthesizer and dual-CPU comm controller.
#[derive(Debug, Clone)]
pub struct K053260 {
    clock_hz: u32,
    regs: [u8; 0x30],
    comm_main_to_sub: [u8; 2],
    comm_sub_to_main: [u8; 2],
    mode: u8,
    key_reg: u8,
    rom_read_offset: u32,
    channels: [Channel; 4],
}

impl Default for K053260 {
    fn default() -> Self {
        Self::new()
    }
}

impl K053260 {
    /// Creates a new K053260 clocked at `3.579545 MHz`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(K053260_CLOCK_HZ)
    }

    /// Creates a new K053260 with a custom master clock in Hz.
    ///
    /// # Panics
    /// Panics if `clock_hz == 0`.
    #[must_use]
    pub fn with_clock(clock_hz: u32) -> Self {
        assert!(clock_hz > 0, "K053260 master clock must be non-zero");
        let mut channels: [Channel; 4] = core::array::from_fn(|_| Channel::default());
        for ch in &mut channels {
            ch.pan = 4; // Center default
        }
        Self {
            clock_hz,
            regs: [0; 0x30],
            comm_main_to_sub: [0; 2],
            comm_sub_to_main: [0; 2],
            mode: 0x02, // Sound output enabled by default
            key_reg: 0,
            rom_read_offset: 0,
            channels,
        }
    }

    /// Resets the chip while preserving master clock.
    pub fn reset(&mut self) {
        let clk = self.clock_hz;
        *self = Self::with_clock(clk);
    }

    /// Returns the master clock frequency in Hz.
    #[must_use]
    pub const fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Returns the native stereo output sample rate in Hz (`clock_hz / 128`).
    #[must_use]
    pub fn sample_rate(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCKS_PER_SAMPLE)
    }

    /// Main CPU write to the 2-byte communication port (`offset & 1`).
    pub fn main_write(&mut self, offset: u8, data: u8) {
        self.comm_main_to_sub[usize::from(offset & 1)] = data;
    }

    /// Main CPU read from the 2-byte communication port (`offset & 1`).
    #[must_use]
    pub fn main_read(&self, offset: u8) -> u8 {
        self.comm_sub_to_main[usize::from(offset & 1)]
    }

    /// Sound CPU read from K053260 register `offset` (`0x00..=0x2F`).
    ///
    /// - `0x00..=0x01`: Main-to-sub communication latches
    /// - `0x29`: Active channel playing flags (`bits 3..0`)
    /// - `0x2E`: Sample ROM readback (when `mode & 0x01 != 0`, reads sequentially from Ch 0 start)
    pub fn read<M: SampleMemory + ?Sized>(&mut self, offset: u8, mem: Option<&M>) -> u8 {
        let reg = (offset & 0x3F) as usize;
        match reg {
            0x00 => self.comm_main_to_sub[0],
            0x01 => self.comm_main_to_sub[1],
            0x02 => self.comm_sub_to_main[0],
            0x03 => self.comm_sub_to_main[1],
            0x29 => {
                let mut status = 0u8;
                for (i, ch) in self.channels.iter().enumerate() {
                    if ch.playing {
                        status |= 1 << i;
                    }
                }
                status
            }
            0x2E => {
                if (self.mode & 0x01) != 0 {
                    let addr = (self.channels[0].start_addr + self.rom_read_offset) & ROM_ADDR_MASK;
                    self.rom_read_offset = (self.rom_read_offset + 1) & ROM_ADDR_MASK;
                    mem.map_or(0, |m| m.read_byte(addr))
                } else {
                    0
                }
            }
            0x2F => self.mode,
            _ => 0,
        }
    }

    /// Sound CPU write to K053260 register `offset` (`0x00..=0x2F`).
    pub fn write<M: SampleMemory + ?Sized>(&mut self, offset: u8, data: u8, mem: Option<&M>) {
        let reg = (offset & 0x3F) as usize;
        if reg < self.regs.len() {
            self.regs[reg] = data;
        }
        match reg {
            0x02 => self.comm_sub_to_main[0] = data,
            0x03 => self.comm_sub_to_main[1] = data,
            0x08..=0x27 => {
                let ch_idx = (reg - 0x08) >> 3;
                let field = (reg - 0x08) & 7;
                let ch = &mut self.channels[ch_idx];
                match field {
                    0 => ch.pitch = (ch.pitch & 0x0F00) | u16::from(data),
                    1 => ch.pitch = (ch.pitch & 0x00FF) | (u16::from(data & 0x0F) << 8),
                    2 => ch.length = (ch.length & 0xFF00) | u16::from(data),
                    3 => ch.length = (ch.length & 0x00FF) | (u16::from(data) << 8),
                    4 => {
                        ch.start_addr = (ch.start_addr & 0x001F_FF00) | u32::from(data);
                        if ch_idx == 0 {
                            self.rom_read_offset = 0;
                        }
                    }
                    5 => {
                        ch.start_addr = (ch.start_addr & 0x001F_00FF) | (u32::from(data) << 8);
                        if ch_idx == 0 {
                            self.rom_read_offset = 0;
                        }
                    }
                    6 => {
                        ch.start_addr =
                            (ch.start_addr & 0x0000_FFFF) | (u32::from(data & 0x1F) << 16);
                        if ch_idx == 0 {
                            self.rom_read_offset = 0;
                        }
                    }
                    7 => ch.volume = data & 0x7F,
                    _ => unreachable!(),
                }
            }
            0x28 => {
                let prev = self.key_reg;
                self.key_reg = data;
                for (i, ch) in self.channels.iter_mut().enumerate() {
                    let bit = 1u8 << i;
                    ch.reverse = (data & (1u8 << (i + 4))) != 0;
                    let on_now = (data & bit) != 0;
                    let was_on = (prev & bit) != 0;
                    if on_now && !was_on {
                        ch.key_on(mem);
                    } else if !on_now {
                        ch.playing = false;
                        ch.cur_sample = 0;
                        ch.dpcm_acc = 0;
                        ch.high_nibble = false;
                        ch.rem_bytes = 0;
                    }
                }
            }
            0x2A => {
                for (i, ch) in self.channels.iter_mut().enumerate() {
                    ch.loop_enable = (data & (1u8 << i)) != 0;
                    ch.kadpcm = (data & (1u8 << (i + 4))) != 0;
                }
            }
            0x2C => {
                self.channels[0].pan = data & 0x07;
                self.channels[1].pan = (data >> 3) & 0x07;
            }
            0x2D => {
                self.channels[2].pan = data & 0x07;
                self.channels[3].pan = (data >> 3) & 0x07;
            }
            0x2F => {
                let prev_rom_en = (self.mode & 0x01) != 0;
                self.mode = data;
                if (data & 0x01) != 0 && !prev_rom_en {
                    self.rom_read_offset = 0;
                }
            }
            _ => {}
        }
    }

    /// Advances all 4 channels by one native sample (`128` master clocks) and returns stereo `(L, R)`.
    pub fn step_sample_stereo<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> (i16, i16) {
        let mut mix_l = 0i32;
        let mut mix_r = 0i32;
        for ch in &mut self.channels {
            let (l, r) = ch.step_sample(mem);
            mix_l += l;
            mix_r += r;
        }
        if (self.mode & 0x02) == 0 {
            return (0, 0);
        }
        let out_l = (mix_l >> 1).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let out_r = (mix_r >> 1).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        (out_l, out_r)
    }

    /// Advances all 4 channels by one native sample and returns a mono downmix.
    pub fn step_sample<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> i16 {
        let (l, r) = self.step_sample_stereo(mem);
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }
}

impl Stateful for K053260 {
    /// Section `K532`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"K532", 1, |io, _| {
            self.clock_hz.state(io);
            self.regs.state(io);
            self.comm_main_to_sub.state(io);
            self.comm_sub_to_main.state(io);
            self.mode.state(io);
            self.key_reg.state(io);
            self.rom_read_offset.state(io);
            for ch in &mut self.channels {
                ch.pitch.state(io);
                ch.counter.state(io);
                ch.length.state(io);
                ch.start_addr.state(io);
                ch.volume.state(io);
                ch.pan.state(io);
                ch.playing.state(io);
                ch.loop_enable.state(io);
                ch.kadpcm.state(io);
                ch.reverse.state(io);
                ch.pos.state(io);
                ch.rem_bytes.state(io);
                ch.high_nibble.state(io);
                ch.dpcm_acc.state(io);
                ch.cur_sample.state(io);
            }
            if io.loading() && self.clock_hz == 0 {
                io.fail("K053260 clock_hz must be non-zero");
            }
        });
    }
}
