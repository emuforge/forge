//! Yamaha YMF271-F (OPX): 48 slots in 12 groups, each slot an FM operator or a voice that plays
//! external memory.
//!
//! The registers, waveforms, algorithms, levels, envelope times and LFO are those of Yamaha's
//! *YMF271-F (OPX)* data sheet. `README.md` says what was measured and how.
//!
//! The chip makes a sample every 384 master clocks, 44,100 a second at 16.9344 MHz. A board
//! counts samples with [`Ymf271::tick`], which moves the timers, and has them made in runs: before
//! a register access ([`Ymf271::sync`]) and when it wants them ([`Ymf271::drain`]).

#![forbid(unsafe_code)]

mod render;
mod slot;
mod state;
mod tables;

#[cfg(test)]
mod tests;

pub use slot::{Phase, Registers, Slot};
use tables::Tables;

/// The master clock that the data sheet gives.
pub const YMF271_CLOCK_HZ: u32 = 16_934_400;
/// Master clocks for a sample.
pub const CLOCKS_PER_SAMPLE: u32 = 384;
/// Groups of four slots.
pub const NUM_GROUPS: usize = 12;
/// Slots: slot `n` of group `g` is `g + 12 * n`.
pub const NUM_SLOTS: usize = 48;

/// Status bits of port 0.
pub mod status {
    /// Timer A has run out.
    pub const TIMER_A: u8 = 1;
    /// Timer B has run out.
    pub const TIMER_B: u8 = 2;
}

/// How a group's four slots work together (`SYNC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Sync {
    /// One voice of four operators.
    #[default]
    Four = 0,
    /// Two voices of two operators: slots 1 and 3, and 2 and 4.
    TwoTwo = 1,
    /// One voice of three operators, and slot 4 playing external memory.
    ThreePcm = 2,
    /// Four slots playing external memory.
    Pcm = 3,
}

impl Sync {
    const fn new(bits: u8) -> Self {
        match bits & 3 {
            0 => Self::Four,
            1 => Self::TwoTwo,
            2 => Self::ThreePcm,
            _ => Self::Pcm,
        }
    }

    /// The slots that take slot `n`'s key, pitch and output levels when it gets them.
    const fn followers(self, n: usize) -> &'static [usize] {
        match (self, n) {
            (Self::Four, 0) => &[1, 2, 3],
            (Self::TwoTwo, 0) => &[2],
            (Self::TwoTwo, 1) => &[3],
            (Self::ThreePcm, 0) => &[1, 2],
            _ => &[],
        }
    }

    /// Whether slot `n` has a key of its own.
    const fn leads(self, n: usize) -> bool {
        match self {
            Self::Four => n == 0,
            Self::TwoTwo => n < 2,
            Self::ThreePcm => n == 0 || n == 3,
            Self::Pcm => true,
        }
    }
}

/// One of the twelve sets of external memory registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PcmVoice {
    /// Byte address of the first sample.
    pub start: u32,
    /// The last sample, counted from the first.
    pub end: u32,
    /// Where to go on after it, counted from the first.
    pub repeat: u32,
    /// The loop runs back and forth (kept, not played so).
    pub alternate: bool,
    /// Sampling rate, width and key note, as written.
    pub control: u8,
}

impl PcmVoice {
    /// The sample at `n`, as 16 bits: 8-bit samples, or pairs of 12-bit ones in three bytes.
    #[inline(always)]
    fn sample(&self, memory: &[u8], n: u32) -> i32 {
        let byte = |at: u32| {
            let at = (at & 0x7f_ffff) as usize;
            memory.get(at).copied().unwrap_or(0)
        };
        let word = if self.control & 4 == 0 {
            i16::from_be_bytes([byte(self.start.wrapping_add(n)), 0])
        } else {
            let pair = self.start.wrapping_add(n / 2 * 3);
            if n & 1 == 0 {
                i16::from_be_bytes([byte(pair), byte(pair + 1) & 0xf0])
            } else {
                i16::from_be_bytes([byte(pair + 2), byte(pair + 1) << 4])
            }
        };
        i32::from(word)
    }
}

/// The chip.
#[derive(Debug, Clone, PartialEq)]
pub struct Ymf271 {
    /// The register each port pair has selected.
    selected: [u8; 8],
    slots: [Slot; NUM_SLOTS],
    sync: [Sync; NUM_GROUPS],
    voices: [PcmVoice; NUM_GROUPS],
    /// Timer flags.
    flags: u8,
    /// Voices that have passed their end, a bit for each slot of groups 0, 4 and 8.
    ended: u16,
    timer_a: u16,
    timer_b: u8,
    timer_control: u8,
    /// Samples left until each timer runs out.
    left_a: u32,
    left_b: u32,
    /// Whether the next timer started counts the sample it starts in. A start falls somewhere in a
    /// sample, so counting every other one keeps the periods right on average, which the tempo
    /// of music that starts its timer again for each beat depends on.
    whole: bool,
    /// External memory access: the address, whether it reads, and the byte read ahead.
    address: u32,
    reading: bool,
    latch: u8,
    /// Samples counted but not made yet, and samples made.
    pending: u32,
    made: Vec<[i32; 4]>,
}

impl Default for Ymf271 {
    fn default() -> Self {
        Self::new()
    }
}

/// The group that a register's low four bits name: three of every four numbers.
const fn group_of(reg: u8) -> Option<usize> {
    let n = (reg & 15) as usize;
    if n & 3 == 3 { None } else { Some(n / 4 * 3 + n % 4) }
}

/// The external memory registers for slot `n` of group `g`: groups 0, 4 and 8 have them.
const fn voice_of(g: usize, n: usize) -> usize {
    n * 3 + g / 4
}

impl Ymf271 {
    /// A chip after reset.
    #[must_use]
    pub fn new() -> Self {
        Self {
            selected: [0; 8],
            slots: [Slot::new(); NUM_SLOTS],
            sync: [Sync::Four; NUM_GROUPS],
            voices: [PcmVoice::default(); NUM_GROUPS],
            flags: 0,
            ended: 0,
            timer_a: 0,
            timer_b: 0,
            timer_control: 0,
            left_a: 1024,
            left_b: 4096,
            whole: true,
            address: 0,
            reading: false,
            latch: 0,
            pending: 0,
            made: Vec::with_capacity(1024),
        }
    }

    /// Resets the chip.
    pub fn reset(&mut self) {
        let made = std::mem::take(&mut self.made);
        *self = Self { made, ..Self::new() };
        self.made.clear();
    }

    /// The slots, for looking at: slot `n` of group `g` is `g + 12 * n`.
    #[must_use]
    pub fn slots(&self) -> &[Slot; NUM_SLOTS] {
        &self.slots
    }

    /// Whether the chip asserts its interrupt line.
    #[inline(always)]
    #[must_use]
    pub fn irq_pending(&self) -> bool {
        self.flags & (self.timer_control >> 2) & 3 != 0
    }

    /// Counts one sample: the timers move, and the sample is made later.
    #[inline(always)]
    pub fn tick(&mut self) {
        self.pending += 1;
        if self.timer_control & 1 != 0 {
            self.left_a -= 1;
            if self.left_a == 0 {
                self.left_a = 1024 - u32::from(self.timer_a);
                self.flags |= status::TIMER_A;
            }
        }
        if self.timer_control & 2 != 0 {
            self.left_b -= 1;
            if self.left_b == 0 {
                self.left_b = (256 - u32::from(self.timer_b)) * 16;
                self.flags |= status::TIMER_B;
            }
        }
    }

    /// Makes the samples counted so far. A board calls it before [`Self::write`] and
    /// [`Self::read`].
    #[inline(always)]
    pub fn sync(&mut self, memory: &[u8]) {
        if self.pending != 0 {
            self.make(memory);
        }
    }

    #[inline(never)]
    fn make(&mut self, memory: &[u8]) {
        let tables = Tables::get();
        let from = self.made.len();
        self.made.resize(from + self.pending as usize, [0; 4]);
        self.pending = 0;
        let out = &mut self.made[from..];
        for g in 0..NUM_GROUPS {
            let at = [g, g + 12, g + 24, g + 36];
            let slots = self.slots.get_disjoint_mut(at).expect("four different slots");
            let voices = (g % 4 == 0).then(|| [0, 1, 2, 3].map(|n| &self.voices[voice_of(g, n)]));
            let ended = render::group(slots, self.sync[g], voices, memory, tables, out);
            self.ended |= u16::from(ended) << g;
        }
    }

    /// Hands over the samples made since the last time, each with its four output channels, at
    /// most 16 bits.
    pub fn drain(&mut self, memory: &[u8], mut each: impl FnMut([i16; 4])) {
        self.sync(memory);
        for frame in self.made.drain(..) {
            each(frame.map(|v| (v / 4).clamp(-32768, 32767) as i16));
        }
    }

    /// Counts, makes and hands over one sample.
    pub fn step_channels(&mut self, memory: &[u8]) -> [i16; 4] {
        self.tick();
        let mut out = [0; 4];
        self.drain(memory, |frame| out = frame);
        out
    }

    /// Reads a port, with ROM as the external memory.
    pub fn read(&mut self, port: u8, memory: &[u8]) -> u8 {
        self.read_with(port, |at| memory.get(at as usize).copied().unwrap_or(0))
    }

    /// Reads a port; `memory` is asked when the external memory is read.
    pub fn read_with(&mut self, port: u8, memory: impl FnOnce(u32) -> u8) -> u8 {
        match port & 15 {
            0 => self.flags | (self.ended as u8 & 15) << 3,
            1 => (self.ended >> 4) as u8,
            2 if self.reading => {
                // The byte read ahead, and then the next one.
                let out = self.latch;
                self.address = (self.address + 1) & 0x7f_ffff;
                self.latch = memory(self.address);
                out
            }
            _ => 0xff,
        }
    }

    /// Writes a port; a byte for the external memory is lost, as with ROM there.
    pub fn write(&mut self, port: u8, val: u8) {
        self.write_memory(port, val);
    }

    /// Writes a port of a chip whose external memory can be written: returns the byte that goes
    /// there, and where.
    pub fn write_memory(&mut self, port: u8, val: u8) -> Option<(u32, u8)> {
        debug_assert_eq!(self.pending, 0, "sync() comes before a write");
        let bank = usize::from(port >> 1 & 7);
        if port & 1 == 0 {
            self.selected[bank] = val;
            return None;
        }
        let reg = self.selected[bank];
        match bank {
            0..=3 => self.write_slot(bank, reg, val),
            4 => self.write_voice(reg, val),
            6 => return self.write_common(reg, val),
            _ => {}
        }
        None
    }

    /// The shift for the sampling rate of the voice that slot `at` plays.
    fn rate_of(&self, at: usize) -> u8 {
        let (g, n) = (at % 12, at / 12);
        if g % 4 == 0 { self.voices[voice_of(g, n)].control & 3 } else { 0 }
    }

    fn set_step(&mut self, at: usize) {
        let rate = self.rate_of(at);
        self.slots[at].set_step(rate);
    }

    /// A register of slot `n` of a group.
    fn write_slot(&mut self, n: usize, reg: u8, val: u8) {
        let Some(g) = group_of(reg) else { return };
        let at = g + 12 * n;
        let sync = self.sync[g];
        let followers = sync.followers(n);
        let r = &mut self.slots[at].regs;
        match reg >> 4 {
            0 => {
                r.ext_out = val >> 1;
                if sync.leads(n) {
                    self.set_key(at, val & 1 != 0);
                    for &k in followers {
                        self.set_key(g + 12 * k, val & 1 != 0);
                    }
                }
            }
            1 => {
                r.lfo_freq = val;
                self.slots[at].set_lfo();
            }
            2 => {
                r.lfo_wave = val & 3;
                r.pms = val >> 3 & 7;
                r.ams = val >> 6;
            }
            3 => {
                r.multiple = val & 15;
                r.detune = val >> 4 & 7;
                self.set_step(at);
            }
            4 => r.total_level = val & 0x7f,
            5 => {
                r.attack = val & 31;
                r.key_scale = val >> 5;
            }
            6 => r.decay1 = val & 31,
            7 => r.decay2 = val & 31,
            8 => {
                r.release = val & 15;
                r.decay1_level = val >> 4;
            }
            9 => {
                for k in std::iter::once(&n).chain(followers) {
                    let at = g + 12 * k;
                    let r = &mut self.slots[at].regs;
                    r.fns = u16::from(r.fns_latch) << 8 | u16::from(val);
                    r.block = r.block_latch;
                    self.set_step(at);
                }
            }
            10 => {
                for k in std::iter::once(&n).chain(followers) {
                    let r = &mut self.slots[g + 12 * k].regs;
                    r.fns_latch = val & 15;
                    r.block_latch = val >> 4;
                }
            }
            11 => {
                r.waveform = val & 7;
                r.feedback = val >> 4 & 7;
                r.accumulate = val & 0x80 != 0;
                self.set_step(at);
            }
            12 => r.algorithm = val & 15,
            13 | 14 => {
                let first = if reg >> 4 == 13 { 0 } else { 2 };
                for k in std::iter::once(&n).chain(followers) {
                    let r = &mut self.slots[g + 12 * k].regs;
                    r.levels[first] = val >> 4;
                    r.levels[first + 1] = val & 15;
                }
            }
            _ => {}
        }
    }

    fn set_key(&mut self, at: usize, on: bool) {
        let slot = &mut self.slots[at];
        slot.regs.key = on;
        if on {
            slot.key_on(Tables::get());
            if (at % 12).is_multiple_of(4) {
                self.ended &= !(1 << (at % 12 + at / 12));
            }
        } else {
            slot.key_off();
        }
    }

    /// A register of an external memory voice.
    fn write_voice(&mut self, reg: u8, val: u8) {
        let Some(n) = group_of(reg) else { return };
        let v = &mut self.voices[n];
        let put = |word: &mut u32, byte: u8, val: u8| {
            *word = *word & !(0xff << (8 * byte)) | u32::from(val) << (8 * byte);
        };
        match reg >> 4 {
            part @ 0..=2 => put(&mut v.start, part, if part == 2 { val & 0x7f } else { val }),
            part @ 3..=5 => put(&mut v.end, part - 3, if part == 5 { val & 0x7f } else { val }),
            part @ 6..=8 => {
                if part == 8 {
                    v.alternate = val & 0x80 != 0;
                }
                put(&mut v.repeat, part - 6, if part == 8 { val & 0x7f } else { val });
            }
            9 => {
                v.control = val;
                // The slot that plays this voice.
                self.set_step(n % 3 * 4 + 12 * (n / 3));
            }
            _ => {}
        }
    }

    /// The group, timer and external memory registers.
    fn write_common(&mut self, reg: u8, val: u8) -> Option<(u32, u8)> {
        match reg {
            0..=0x0f => {
                if let Some(g) = group_of(reg) {
                    self.sync[g] = Sync::new(val);
                }
            }
            0x10 => self.timer_a = self.timer_a & 3 | u16::from(val) << 2,
            0x11 => self.timer_a = self.timer_a & !3 | u16::from(val & 3),
            0x12 => self.timer_b = val,
            0x13 => {
                // A timer starts from its value when its start bit goes up.
                let started = val & !self.timer_control;
                let part = u32::from(!self.whole);
                if started & 1 != 0 {
                    self.left_a = 1024 - u32::from(self.timer_a) + part;
                }
                if started & 2 != 0 {
                    self.left_b = (256 - u32::from(self.timer_b)) * 16 + part;
                }
                self.whole ^= started & 3 != 0;
                self.flags &= !(val >> 4);
                self.timer_control = val;
            }
            0x14 => self.address = self.address & !0xff | u32::from(val),
            0x15 => self.address = self.address & !0xff00 | u32::from(val) << 8,
            0x16 => {
                self.address = self.address & 0xffff | u32::from(val & 0x7f) << 16;
                self.reading = val & 0x80 != 0;
            }
            0x17 => {
                self.address = (self.address + 1) & 0x7f_ffff;
                if !self.reading {
                    return Some((self.address, val));
                }
            }
            _ => {}
        }
        None
    }
}
