//! Yamaha's YM2413 (OPLL): nine FM channels, or six and five rhythm sounds. Our own implementation
//! from public documentation and measurements.
//!
//! **What it rests on** is listed in the crate's `README.md`; each rule's comment names its source.
//! msemu's `docs/hw/fm.md` explains the chip.
//!
//! **Its 15 built-in instruments and 3 rhythm instruments** are in the chip's ROM, and no public
//! measurement of them was found. They come in from outside as [`Patches`], so that the crate that
//! has them can be another's (a part that is ported, as the owner decided). Without them, all are
//! zero.
//!
//! # The contract with a machine
//!
//! - **Time** is counted in its input clock (3.579545 MHz on an NTSC Master System) since power on:
//!   the same as a Z80 on the same clock.
//! - **It runs late:** a write or [`Opll::run_to`] first makes the sound up to that time, in one
//!   batch, with the same result as running step by step (a test compares both). The chip makes
//!   one sample every [`DIVIDER`] input clocks, at the times 0, 72, 144 and so on; a write at time
//!   `t` is seen by every sample that starts at `t` or later. What the registers give each
//!   operator (its instrument's settings, key scales and phase step) is worked out once at the
//!   start of a batch, as registers change only between batches.
//! - **Sound** is 16-bit mono at one sample per [`DIVIDER`] input clocks (49,716 a second on NTSC),
//!   as the chip makes it: the sum of everything its DAC puts out in those 72 clocks, times
//!   [`LEVEL`]. The machine mixes it with the other sound.
//! - **Writes** need waits that the chip does not enforce: [`ADDRESS_WAIT`] and [`DATA_WAIT`].
//! - It allocates nothing after [`Opll::new`] (its buffer has room for [`ROOM`] samples), has no
//!   threads and no `unsafe`, and its state is plain data ([`forge_state::Stateful`]).
#![forbid(unsafe_code)]

mod run;
mod state;
mod tables;
#[cfg(test)]
mod tests;

use tables::Tables;

/// Input clocks for each sample: the chip works out its 18 operators one after another, 4 clocks
/// each (YM2413 Application Manual, II-5 "Channels and slots" and III-4 "Operator (OP) and DAC";
/// andete's notes, `rhythm/rhythm.md`, "Introduction": "Each slot lasts for 4 clock cycles").
pub const DIVIDER: u64 = 72;

/// Input clocks that a program has to wait after writing an address before it writes the data.
/// YM2413 Application Manual, II-4 "Bus control", table II-2: 12 cycles of the master clock. The
/// chip itself holds nothing: a machine with a faster CPU has to wait in its program. Here a write
/// that comes sooner still works (what the chip does then is not documented: "data will be
/// uncertain").
pub const ADDRESS_WAIT: u64 = 12;

/// Input clocks that a program has to wait after writing data before it writes again: 84 (the
/// same table). andete's notes (`20151216/ksl.txt`) explain it by the registers being shift
/// registers that turn once in 72 clocks.
pub const DATA_WAIT: u64 = 84;

/// Sample units for each step of the chip's DAC (our design). The DAC has 511 levels a slot,
/// from -255 to +255 (see msemu's `docs/hw/fm.md`), and a sample is the sum of a period's slots: nine
/// channels give at most ±2,295, six channels and the five rhythm sounds, each heard twice, at most
/// ±4,080. Times 3, that is ±12,240 at the very most, so that the SN76489 (from -12,288 to +20,480
/// in sgemu's `forge-sn76489`) can be added without leaving 16 bits. How loud the two chips are
/// against each other on a real machine was not measured (a gap).
pub const LEVEL: i32 = 3;

/// Samples the buffer holds: 4,096, which is 294,912 input clocks, more than four frames of 50 Hz
/// machines (71,364 input clocks each). What comes after a full buffer is dropped until
/// [`Opll::clear`]; the chip itself runs on.
pub const ROOM: usize = 4096;

/// The built-in instruments, each as the 8 bytes of registers $00 to $07 that describe the user's
/// instrument: 15 melodic ones (1 to 15), then the rhythm's three (bass drum; high hat and snare
/// drum; tom-tom and top cymbal).
///
/// In a rhythm instrument of two sounds, the first sound (high hat, tom-tom) is played by the
/// channel's first operator and takes the bytes of a modulator (0, 2, 4, 6 and the modulator's
/// bits of byte 3); the second (snare drum, top cymbal) takes the carrier's (andete's notes,
/// `rhythm/rhythm.md`, table of operators, and the sections "Tom tom" and "Snare drum").
pub type Patches = [[u8; 8]; 18];

/// Bits of [`Opll::set_muted`]: channels 0 to 8 are bits 0 to 8; in rhythm mode, channels 6 to 8
/// are silent and the five rhythm sounds are these.
pub mod mute {
    /// The bass drum.
    pub const BASS_DRUM: u16 = 1 << 9;
    /// The high hat.
    pub const HIGH_HAT: u16 = 1 << 10;
    /// The snare drum.
    pub const SNARE_DRUM: u16 = 1 << 11;
    /// The tom-tom.
    pub const TOM_TOM: u16 = 1 << 12;
    /// The top cymbal.
    pub const TOP_CYMBAL: u16 = 1 << 13;
}

/// The registers as a program wrote them: for a debugger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registers {
    /// The address that data goes to.
    pub address: u8,
    /// The user's instrument, registers $00 to $07.
    pub user: [u8; 8],
    /// Rhythm mode (bit 5) and the rhythm keys (bits 4 to 0: bass drum, snare drum, tom-tom, top
    /// cymbal, high hat), register $0E.
    pub rhythm: u8,
    /// The test register, $0F. Kept, but it does nothing here (a gap).
    pub test: u8,
    /// The low 8 bits of each channel's F-number, registers $10 to $18.
    pub fnum: [u8; 9],
    /// Each channel's sustain (bit 5), key (bit 4), block (bits 3 to 1) and F-number's top bit
    /// (bit 0), registers $20 to $28.
    pub key: [u8; 9],
    /// Each channel's instrument (bits 7 to 4) and volume (bits 3 to 0), registers $30 to $38.
    pub instrument: [u8; 9],
}

/// Where an operator's envelope is. A carrier is releasing whenever its key is off, whatever this
/// says (andete's notes, `20151231/envelope.txt`, "The underlying model": four states and the key
/// bit).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Eg {
    /// Falling fast before an attack, after a key on.
    Damp,
    /// Rising.
    Attack,
    /// Falling to the sustain level.
    Decay,
    /// Held, or falling at the release rate in a percussive tone.
    #[default]
    Sustain,
}

/// One of the 18 operators: what it keeps from one sample to the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Op {
    /// The phase counter: 10 bits of the sine's place and 9 of fraction (andete's notes,
    /// `20150316.txt`, "phase-counter").
    pub(crate) phase: u32,
    /// The envelope's attenuation, 0 (loudest) to 127, in steps of 0.375 dB (andete's notes,
    /// `20150320.txt`, 128 levels over 48 dB).
    pub(crate) env: u8,
    /// Where the envelope is.
    pub(crate) eg: Eg,
    /// Whether its key was on in the last sample, to see a key go on.
    pub(crate) key: bool,
}

impl Op {
    /// At power on: silent, at the lowest level, not keyed. Not documented (the manual says only
    /// that the registers are cleared, III-1); a guess that keeps it silent.
    const OFF: Self = Self { phase: 0, env: 127, eg: Eg::Sustain, key: false };
}

/// The samples made since [`Opll::clear`], in memory made once.
#[derive(Clone, Debug)]
struct Output {
    buf: Box<[i16]>,
    len: usize,
}

impl Output {
    fn new() -> Self {
        Self { buf: vec![0; ROOM].into_boxed_slice(), len: 0 }
    }

    fn get(&self) -> &[i16] {
        &self.buf[..self.len]
    }

    /// Adds a sample when there is room.
    fn push(&mut self, sample: i16) {
        if let Some(slot) = self.buf.get_mut(self.len) {
            *slot = sample;
            self.len += 1;
        }
    }
}

impl PartialEq for Output {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Eq for Output {}

/// A YM2413 and the sound made since [`Opll::clear`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opll {
    /// The built-in instruments (not state: they come from [`Opll::new`]).
    patches: Patches,
    /// The ROM tables, made from their formulas (not state).
    tables: Tables,
    /// The address latch.
    address: u8,
    /// Registers $00 to $07.
    user: [u8; 8],
    /// Register $0E (6 bits).
    rhythm: u8,
    /// Register $0F.
    test: u8,
    /// Registers $10 to $18.
    fnum: [u8; 9],
    /// Registers $20 to $28 (6 bits).
    key: [u8; 9],
    /// Registers $30 to $38.
    instrument: [u8; 9],
    /// The operators, two for each channel: modulator, then carrier.
    ops: [Op; 18],
    /// Each channel's last two modulator outputs, for feedback (andete's notes,
    /// `20151212/fb.txt`).
    feedback: [[i16; 2]; 9],
    /// The global counter that times the envelopes and vibrato: one more each sample (andete's
    /// notes, `20150320.txt`, "Envelope-Generator Decay-Rate timing").
    counter: u32,
    /// Where the tremolo is, 0 to 209 (andete's notes, `20151128/am.txt`).
    am: u8,
    /// The 23-bit noise register of the rhythm sounds (andete's notes, `lfsr/lfsr.txt`).
    noise: u32,
    /// Samples made since power on; the next one starts at `sample × 72`.
    sample: u64,
    /// Channels and sounds left out of the output ([`mute`]); not state.
    muted: u16,
    out: Output,
    /// What the registers give each operator, worked out at the start of each batch of samples
    /// (not state).
    pub(crate) derived: run::Derived,
}

impl Opll {
    /// The chip at power on, with its built-in instruments.
    ///
    /// The manual says that the IC pin clears all registers (III-1, "All registers are cleared to 0
    /// by initialization"). What the operators, the counters and the noise register hold then is
    /// not documented: here every envelope is at its lowest level, every phase and counter at 0,
    /// and the noise register at 1 (it must not be 0, andete's notes, `lfsr/lfsr.txt`, section 3).
    /// All of that is a guess.
    #[must_use]
    pub fn new(patches: &Patches) -> Self {
        Self {
            patches: *patches,
            tables: Tables::new(),
            address: 0,
            user: [0; 8],
            rhythm: 0,
            test: 0,
            fnum: [0; 9],
            key: [0; 9],
            instrument: [0; 9],
            ops: [Op::OFF; 18],
            feedback: [[0; 2]; 9],
            counter: 0,
            am: 0,
            noise: 1,
            sample: 0,
            muted: 0,
            out: Output::new(),
            derived: run::Derived::default(),
        }
    }

    /// A write to its address port (A0 low): the register that data goes to, until the next one.
    /// The manual, III-1: "If we access a location having the same sub-address many times, we only
    /// have to send the sub-address the first time."
    pub fn write_address(&mut self, value: u8, at: u64) {
        self.catch_up(at);
        self.address = value;
    }

    /// A write to its data port (A0 high), into the register that the address names.
    pub fn write_data(&mut self, value: u8, at: u64) {
        self.catch_up(at);
        self.apply(value);
    }

    /// Makes the sound up to `at`.
    pub fn run_to(&mut self, at: u64) {
        self.catch_up(at);
    }

    /// Clears every register at `at`, silences every operator and puts the tremolo back to its
    /// start, while the global counter (the vibrato's and the envelopes' timing), the noise and
    /// the time run on.
    ///
    /// This is the reset of the VRC7's sound as the NESdev Wiki describes it ("VRC7 audio",
    /// "Audio Reset ($E000)": it clears "its registers (including tremolo LFO state, but not
    /// including vibrato LFO state)"). That the operators fall silent at once is a guess from
    /// "Setting this bit will silence the expansion audio": they take the state of
    /// [`Opll::new`]. On the YM2413, the IC pin clears the registers too (the manual, III-1);
    /// what else it resets there is not documented.
    pub fn clear_registers(&mut self, at: u64) {
        self.catch_up(at);
        self.address = 0;
        self.user = [0; 8];
        self.rhythm = 0;
        self.test = 0;
        self.fnum = [0; 9];
        self.key = [0; 9];
        self.instrument = [0; 9];
        self.ops = [Op::OFF; 18];
        self.feedback = [[0; 2]; 9];
        self.am = 0;
    }

    /// The sound made since the last [`Opll::clear`].
    #[must_use]
    pub fn samples(&self) -> &[i16] {
        self.out.get()
    }

    /// Starts the next batch of sound.
    pub fn clear(&mut self) {
        self.out.len = 0;
    }

    /// Its built-in instruments.
    #[must_use]
    pub fn patches(&self) -> &Patches {
        &self.patches
    }

    /// The registers, for a debugger.
    #[must_use]
    pub fn registers(&self) -> Registers {
        Registers {
            address: self.address,
            user: self.user,
            rhythm: self.rhythm,
            test: self.test,
            fnum: self.fnum,
            key: self.key,
            instrument: self.instrument,
        }
    }

    /// Leaves channels and rhythm sounds out of the sound, one bit each ([`mute`]): for tests and
    /// for listening to one part. It changes nothing in the chip and is not saved in a state.
    pub fn set_muted(&mut self, mask: u16) {
        self.muted = mask;
    }

    /// What [`Opll::set_muted`] set.
    #[must_use]
    pub fn muted(&self) -> u16 {
        self.muted
    }

    /// What a data byte does to the register at the address. The register map is the manual's
    /// (II-7, III-1). Registers $19 to $1F, $29 to $2F and $39 to $3F are the same as the ones 9
    /// below them (andete's notes, `20151216/ksl.txt`, "Channel register settings": "Tests have
    /// shown that e.g. a write to register R#19 has the same effect as a write to R#10"). The other
    /// addresses ($08 to $0D, $40 and up) change nothing here: what they do on the chip is not
    /// documented (a guess).
    fn apply(&mut self, value: u8) {
        let address = usize::from(self.address);
        match address {
            0x00..=0x07 => self.user[address] = value,
            0x0E => self.rhythm = value & 0x3F,
            0x0F => self.test = value,
            0x10..=0x3F => {
                let (group, channel) = (address >> 4, address & 0x0F);
                let channel = if channel >= 9 { channel - 9 } else { channel };
                match group {
                    1 => self.fnum[channel] = value,
                    // Bits 7 and 6 are not there (the manual's map; andete counts 6 bits).
                    2 => self.key[channel] = value & 0x3F,
                    _ => self.instrument[channel] = value,
                }
            }
            _ => {}
        }
    }
}
