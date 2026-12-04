//! The SN76489 sound chip: TI's own and the one built into Sega's VDPs. Our own implementation
//! from public documentation and tests.
//!
//! **What it rests on** is listed in the crate's `README.md`; each rule's comment names its source.
//! `docs/hw/psg.md` explains the chip.
//!
//! # The contract with a machine
//!
//! - **Time** is counted in its input clock (3.579545 MHz on NTSC machines) since power on: the
//!   same as a Z80 on the same clock.
//! - **It runs late:** a write or [`Psg::run_to`] first makes the sound up to that time, in one
//!   batch. The chip steps once every 16 input clocks, at the times 0, 16, 32 and so on; a write at
//!   time `t` is seen by every step that starts at `t` or later.
//! - **Sound** is 16-bit stereo, left and right in turn, at one sample per [`DIVIDER`] input clocks
//!   (44,744 a second on NTSC), each the mean of the chip's own steps in it. Mono machines get the
//!   same on both sides. The levels are in [`SWING`].
//! - **Writes** return how long TI's chip holds its READY line low ([`Psg::write`]).
//! - It allocates nothing after [`Psg::new`] (its buffer has room for [`ROOM`] samples), has no
//!   threads and no `unsafe`, and its state is plain data ([`forge_state::Stateful`]).
#![forbid(unsafe_code)]

mod run;
mod state;
#[cfg(test)]
mod tests;

/// Input clocks for each sample it gives: 16 for each step of the chip, five steps a sample.
pub const DIVIDER: u64 = 80;

/// Input clocks for each step of the chip. TI data sheet, section 1 ("decremented at a N/16 rate
/// where N is the input clock frequency") and the block diagram (the "÷16" at the clock input).
const STEP: u64 = 16;

/// Chip steps in each sample. The mean of them is our design, not the hardware's: the chip's
/// output is a voltage that changes at each step (up to 223,722 times a second), and the mean is
/// the simplest filter that keeps every step's share.
const STEPS_PER_SAMPLE: u8 = (DIVIDER / STEP) as u8;

/// Stereo samples the buffer holds: 4,096, which is 327,680 input clocks, more than four frames of
/// 50 Hz machines (71,364 input clocks each). What comes after a full buffer is dropped until
/// [`Psg::clear`]; the chip itself runs on.
pub const ROOM: usize = 4096;

/// How far one channel's output moves at volume 0, from its low to its high level, in sample
/// units.
///
/// **Level and centre are our design.** A tone channel is `-SWING / 2` or `+SWING / 2` (centred on
/// zero), the noise channel `0` or `+SWING`, each scaled by its volume. The chip itself gives a
/// unipolar output (TI data sheet, figure 2: the generators sink current into the summing
/// amplifier) that the machine couples through a capacitor, which takes its mean away; SMS Power!'s
/// SN76489 page ("Emulating imperfection") recommends tones centred on zero for that reason and
/// noise left at 0 and +1, as its mean is small in "periodic" mode. Silence is 0.
///
/// So four channels at volume 0 reach at most `3 × SWING / 2 + SWING` = 20,480 and at least
/// `-3 × SWING / 2` = -12,288: 62% of the 16-bit range at the top, which leaves room for an FM chip
/// to be mixed in. How loud the analogue side makes the chip against FM was not measured (a gap in
/// `docs/hw/psg.md`).
pub const SWING: i32 = 8192;

/// Which chip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// TI's SN76489AN (SG-1000, SC-3000): a 15-bit noise register, and a READY line that holds the
    /// CPU on each write.
    #[default]
    Ti,
    /// Sega's, in the Master System's and Game Gear's VDPs: a 16-bit noise register, no READY.
    Sega,
}

impl Kind {
    /// The noise register's width in bits. SMS Power!'s SN76489 page, "The Linear Feedback Shift
    /// Register": 16 bits for the SMS (1 and 2), Genesis and Game Gear; 15 bits for the SG-1000,
    /// OMV, SC-3000H, ColecoVision and BBC Micro.
    const fn noise_width(self) -> u32 {
        match self {
            Self::Ti => 15,
            Self::Sega => 16,
        }
    }

    /// The bits of the noise register that white noise feeds back. The same page: bits 0 and 3
    /// ($0009) on Sega's, bits 0 and 1 ($0003) on the SG-1000, SC-3000H and ColecoVision.
    const fn white_taps(self) -> u16 {
        match self {
            Self::Ti => 0x0003,
            Self::Sega => 0x0009,
        }
    }

    /// What the noise register holds after a write to the noise control register: only its
    /// highest bit set. The same page ("all bits zero except for the highest bit"), measured on an
    /// SMS2 and a BBC Micro (Maxim's SN76489 notes, 2003). TI's data sheet, section 2, says
    /// "cleared", with a network that keeps it from being stuck at zero.
    const fn noise_reset(self) -> u16 {
        1 << (self.noise_width() - 1)
    }

    /// Input clocks that READY is held low for each write.
    ///
    /// TI: "approximately 32 clock cycles to load the data into the control register", with READY
    /// low from the leading edge of /CE until the transfer is done (TI data sheet, section 7, and
    /// the footnote on its first page: 32 clock pulses on the SN76489A, 4 on the SN76494N without
    /// its divide-by-eight stage). Charles MacDonald confirmed on an SC-3000 that the Z80 is held
    /// through /WAIT on each write (SMS Power! forums, "SN76489/Sega PSG and CPU waits",
    /// 2018-11-11). The data sheet says "approximately"; MacDonald guesses that the chip samples
    /// its bus once in 32 cycles, which would make the real hold depend on the phase. 32 every time
    /// is a guess within that.
    ///
    /// Sega: 0. In the same thread, Tom Harte found /WAIT on the Master System's schematic only at
    /// the cartridge port, and MacDonald says that the pause tells a discrete chip from the
    /// integrated chipsets (Mark III, SMS), which holds nothing. Not measured by a test of ours.
    const fn ready_low(self) -> u32 {
        match self {
            Self::Ti => 32,
            Self::Sega => 0,
        }
    }
}

/// The registers as a program wrote them, and the noise register: for a debugger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registers {
    /// The three 10-bit tone periods, in steps of the chip for each half of a wave.
    pub tone: [u16; 3],
    /// The four 4-bit attenuations (2 dB each; 15 is silence): tones 0 to 2, then noise.
    pub volume: [u8; 4],
    /// Noise control: bit 2 white (1) or "periodic" (0), bits 1 and 0 the rate.
    pub noise: u8,
    /// The register that a data byte goes to: channel times two, plus one for a volume.
    pub latched: u8,
    /// The Game Gear's stereo register: bits 0 to 3 put channels 0 to 3 on the right, bits 4 to 7
    /// on the left.
    pub stereo: u8,
    /// The noise shift register; bit 0 is what the noise channel plays.
    pub shift: u16,
}

/// The samples made since [`Psg::clear`], in memory made once.
#[derive(Clone, Debug)]
struct Output {
    buf: Box<[i16]>,
    len: usize,
}

impl Output {
    fn new() -> Self {
        Self { buf: vec![0; ROOM * 2].into_boxed_slice(), len: 0 }
    }

    fn get(&self) -> &[i16] {
        &self.buf[..self.len]
    }

    /// Adds a stereo sample when there is room.
    fn push(&mut self, left: i16, right: i16) {
        if let Some(pair) = self.buf.get_mut(self.len..self.len + 2) {
            pair.copy_from_slice(&[left, right]);
            self.len += 2;
        }
    }
}

impl PartialEq for Output {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Eq for Output {}

/// A sound chip and the sound made since [`Psg::clear`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Psg {
    kind: Kind,
    /// Tone periods (10 bits).
    tone: [u16; 3],
    /// Attenuations (4 bits).
    volume: [u8; 4],
    /// Noise control (3 bits).
    noise: u8,
    /// The latched register (3 bits: channel, then volume or not).
    latch: u8,
    /// The Game Gear's stereo register.
    stereo: u8,
    /// Each tone channel's counter: steps until it next reloads, where 0 and 1 both mean the next.
    count: [u16; 3],
    /// Each tone channel's flip-flop, in bits 0 to 2.
    flip: u8,
    /// The noise shift register.
    shift: u16,
    /// Chip steps made since power on; the next one starts at `step × 16`.
    step: u64,
    /// Steps of the sample being made that are done (0 to 4).
    part: u8,
    /// Their sums, left and right.
    sum: [i32; 2],
    out: Output,
}

impl Psg {
    /// The chip at power on: every volume off, tone and noise registers 0, tone 0 latched, both
    /// sides on.
    ///
    /// Sega's integrated chips start like this (SMS Power!'s SN76489 page, "SN76489 registers").
    /// TI's chip starts with whatever its registers hold (the same page; Charles MacDonald's
    /// SC-3000H notes, section 7: "from a cold boot the PSG emits a medium volume tone"). That is
    /// not repeatable, so it starts silent like Sega's: a guess that a machine can change by
    /// writing. The stereo register at 0xFF is a guess too (no source gives it at power on); with
    /// it, mono machines get the same on both sides. The noise register starts as after a write to
    /// its control register (a guess), and the counters and flip-flops at 0 (a guess).
    #[must_use]
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            tone: [0; 3],
            volume: [15; 4],
            noise: 0,
            latch: 0,
            stereo: 0xFF,
            count: [0; 3],
            flip: 0,
            shift: kind.noise_reset(),
            step: 0,
            part: 0,
            sum: [0; 2],
            out: Output::new(),
        }
    }

    /// Which chip it is.
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// A byte written to it at `at`. Returns the input clocks that the chip holds READY low for
    /// it: 32 on TI's chip, 0 on Sega's ([`Kind`]'s rules). A machine that wires READY to the
    /// CPU's /WAIT (the SG-1000 and SC-3000, MacDonald's SC-3000H notes, section 7) holds its CPU
    /// that long from the start of the write.
    ///
    /// The byte's effect starts at `at`. TI's data sheet (section 7) says that loading the data
    /// takes about 32 clocks; whether a register changes at the start or at the end of them is not
    /// known, and here it changes at the start (a guess, two chip steps at most).
    pub fn write(&mut self, value: u8, at: u64) -> u32 {
        self.catch_up(at);
        self.apply(value);
        self.kind.ready_low()
    }

    /// The Game Gear's stereo register (port $06): which channel is on which side. Bits 0 to 3
    /// put channels 0 to 3 on the right, bits 4 to 7 on the left (Maxim's SN76489 notes and SMS
    /// Power!'s SN76489 page, "Game Gear stereo extension"). On a Game Gear it acts on the
    /// headphones only (the same page); the speaker is the machine's.
    pub fn stereo(&mut self, value: u8, at: u64) {
        self.catch_up(at);
        self.stereo = value;
    }

    /// Makes the sound up to `at`.
    pub fn run_to(&mut self, at: u64) {
        self.catch_up(at);
    }

    /// The sound made since the last [`Psg::clear`]: left, right, left and so on.
    #[must_use]
    pub fn samples(&self) -> &[i16] {
        self.out.get()
    }

    /// Starts the next batch of sound.
    pub fn clear(&mut self) {
        self.out.len = 0;
    }

    /// The registers, for a debugger.
    #[must_use]
    pub fn registers(&self) -> Registers {
        Registers {
            tone: self.tone,
            volume: self.volume,
            noise: self.noise,
            latched: self.latch,
            stereo: self.stereo,
            shift: self.shift,
        }
    }

    /// What a byte does to the registers. TI data sheet, sections 4 to 6, and SMS Power!'s SN76489
    /// page, "SN76489 register writes" (Maxim's tests).
    fn apply(&mut self, value: u8) {
        if value & 0x80 != 0 {
            // A latch byte `1cctdddd`: bits 6 and 5 the channel, bit 4 volume (1) or tone/noise
            // (0), always latched; the low 4 bits go into the low 4 of that register.
            self.latch = (value >> 4) & 7;
            let data = value & 0x0F;
            match self.latch {
                1 | 3 | 5 | 7 => self.volume[usize::from(self.latch >> 1)] = data,
                6 => self.set_noise(data),
                _ => {
                    let tone = &mut self.tone[usize::from(self.latch >> 1)];
                    // The register changes at once, before its second byte (the same page).
                    *tone = (*tone & 0x3F0) | u16::from(data);
                }
            }
        } else {
            // A data byte `0-DDDDDD` goes to the latched register, which it never unlatches: its
            // 6 bits are the high 6 of a tone period, or the low bits of a narrower register (the
            // same page; a volume or noise data byte is not ignored, which Alex Kidd in Miracle
            // World and Micro Machines rely on, it says).
            match self.latch {
                1 | 3 | 5 | 7 => self.volume[usize::from(self.latch >> 1)] = value & 0x0F,
                6 => self.set_noise(value),
                _ => {
                    let tone = &mut self.tone[usize::from(self.latch >> 1)];
                    *tone = (*tone & 0x00F) | (u16::from(value & 0x3F) << 4);
                }
            }
        }
    }

    /// A write to the noise control register: its 3 bits, and the noise register reset. A write
    /// of the same value resets it too: SMS Power!'s page says "when the noise register is written
    /// to"; TI's data sheet, section 2, says "whenever the noise control register is changed". We
    /// follow the page, whose author tested it.
    fn set_noise(&mut self, value: u8) {
        self.noise = value & 7;
        self.shift = self.kind.noise_reset();
    }
}
