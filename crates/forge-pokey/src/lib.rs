//! The Atari POKEY (C012294): 4-channel polynomial audio, timer IRQs, hardware RNG, 8 analog
//! pot counters, and keyboard/keypad scanning.
//!
//! # What it rests on
//!
//! Atari's *400/800 Hardware Manual* (1982) for the registers, the distortions (`AUDC`), the
//! clocks and the dividers' periods (`AUDF + 1` at 64 and 15 kHz, `AUDF + 4` at 1.79 MHz and
//! `AUDF + 7` for a joined pair there), and the POKEY chapter of Avery Lee's *Altirra Hardware
//! Reference Manual* for the polynomial counters, their bits that `RANDOM` shows, what init mode
//! holds and the one-cycle steps between the channels' noise.
//!
//! # How it runs
//!
//! [`Pokey::tick`] only counts cycles until something in the chip changes: a divider that is
//! heard, filters or interrupts runs out, a pot counter moves or an audio sample ends. The
//! polynomial counters are places in their sequences. So a board may tick it cycle by cycle or a
//! frame at a time, with the same result.
//!
//! # Sample rate
//!
//! Produces mono 16-bit samples, each the mean level of [`AUDIO_DIVIDER`] (`57`) CPU cycles
//! (`1.7897725 MHz / 57 = 31,399.5 Hz` NTSC, `1.773447 MHz / 57 = 31,113.1 Hz` PAL), which
//! matches `forge-tia`'s exact `114` color-clock sample rate 1-to-1 for zero-resample mixing on
//! the Atari 7800. [`Pokey::set_output`] gives a board another rate, and the levels that its
//! output circuit makes of the volumes ([`Load`]).
#![forbid(unsafe_code)]

use std::sync::LazyLock;

mod state;
#[cfg(test)]
mod tests;

/// CPU cycles per output audio sample (57 CPU cycles = 114 TIA color clocks ≈ 31.4 kHz NTSC).
pub const AUDIO_DIVIDER: u32 = 57;
/// Maximum mono audio samples buffered per frame.
pub const MAX_AUDIO_SAMPLES: usize = 4096;

/// What a board hangs on the audio output, which makes levels of the channels' volumes.
///
/// Each channel's volume bits switch transistors that pull the output to ground. They are far
/// from 1:2:4:8 in strength, and their resistance is large enough next to a board's that the
/// sum of several channels is compressed ([`VOLUME_OHMS`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Load {
    /// This level for each step of each channel's volume.
    Linear(i32),
    /// A resistor of `ohms` to the supply: the output falls from it as volumes rise. `full` is
    /// the level for the whole of the supply's voltage. A capacitor to ground charges through the
    /// resistor alone and discharges through the channels too, which is faster.
    PullUp {
        /// The resistor.
        ohms: u32,
        /// The capacitor, in picofarads.
        picofarads: u32,
        /// The level for the supply's voltage.
        full: i32,
    },
    /// An op-amp's virtual ground, with `ohms` from its output back to its input: the channels'
    /// currents add up. `full` is the level for the supply's voltage. A capacitor beside the
    /// resistor makes it a low pass.
    OpAmp {
        /// The feedback resistor.
        ohms: u32,
        /// The capacitor, in picofarads.
        picofarads: u32,
        /// The level for the supply's voltage.
        full: i32,
    },
}

/// The resistance to ground that each volume bit switches in, from bit 0 up, and last what leaks with
/// all off. Measured: the output levels of MAME 0.289's POKEY for every volume, with a 10 kOhm
/// pull-up (Tempest) and a 1 kOhm feedback resistor (Major Havoc), fit these and no others.
pub const VOLUME_OHMS: [u32; 5] = [91_030, 26_590, 8_059, 3_402, 500_000];

/// The conductance of a volume's transistors, in nanosiemens.
const fn pull(volume: u8) -> i64 {
    let mut sum = 0;
    let mut bit = 0;
    while bit < 4 {
        if volume >> bit & 1 != 0 {
            sum += 1_000_000_000 / VOLUME_OHMS[bit] as i64;
        }
        bit += 1;
    }
    sum
}

/// [`pull`] of each volume.
static PULL: [i64; 16] = {
    let mut t = [0; 16];
    let mut v = 0;
    while v < 16 {
        t[v] = pull(v as u8);
        v += 1;
    }
    t
};

/// The conductance that leaks with every volume at 0.
const LEAK: i64 = 1_000_000_000 / VOLUME_OHMS[4] as i64;

/// Cycles to an event when there is none.
const NO_EVENT: u32 = u32::MAX / 2;
/// Cycles after which the state is brought up to date when nothing has changed.
const LONG: u32 = 1 << 16;

/// 64 kHz base clock divider (`1.7897725 MHz / 28 = 63,920 Hz`).
const DIV_64K: u32 = 28;
/// 15 kHz base clock divider (`1.7897725 MHz / 114 = 15,699 Hz`).
const DIV_15K: u32 = 114;
/// Periods of the polynomial counters.
const POLY4: u32 = 15;
const POLY5: u32 = 31;
const POLY9: u32 = 511;
const POLY17: u32 = 131_071;

/// The sequence of a shift register of `N` bits that starts as all ones, shifts towards bit 0
/// and takes in bit 0 xor bit `tap`: at each place, the bits it holds.
const fn sequence<const LEN: usize>(bits: u32, tap: u32) -> [u8; LEN] {
    let mut out = [0; LEN];
    let mut s = (1u32 << bits) - 1;
    let mut i = 0;
    while i < LEN {
        out[i] = s as u8;
        s = (s >> 1) | (((s ^ (s >> tap)) & 1) << (bits - 1));
        i += 1;
    }
    out
}

static SEQ4: [u8; POLY4 as usize] = sequence(4, 1);
static SEQ5: [u8; POLY5 as usize] = sequence(5, 2);
static SEQ9: [u8; POLY9 as usize] = sequence(9, 5);
/// The 17-bit counter's sequence: its low 8 bits at each place.
static SEQ17: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut s = 0x1FFFFu32;
    (0..POLY17)
        .map(|_| {
            let low = s as u8;
            s = (s >> 1) | (((s ^ (s >> 5)) & 1) << 16);
            low
        })
        .collect()
});

/// One of POKEY's four audio/timer channels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Channel {
    /// `AUDF`: 8-bit frequency divider reload.
    audf: u8,
    /// `AUDC`: bits 7..5 distortion, bit 4 volume-only, bits 3..0 volume (`0..15`).
    audc: u8,
    /// Ticks of its clock until its divider runs out, at least 1. The second channel of a joined pair
    /// holds the pair's.
    left: u32,
    /// Current binary output state (high/low).
    out: bool,
    /// High-pass filter latch (for channels 0 and 1).
    hp_latch: bool,
}

/// Atari POKEY chip state.
#[derive(Clone, Debug)]
pub struct Pokey {
    /// Four audio/timer channels (`0..4`).
    ch: [Channel; 4],
    /// `AUDCTL` (`$08` write).
    audctl: u8,
    /// `IRQEN` (`$0E` write): 1 = IRQ enabled.
    irqen: u8,
    /// `IRQST` (`$0E` read): active-low (0 = IRQ pending, 1 = clear).
    irqst: u8,
    /// `SKCTL` (`$0F` write): bits 1..0 != 0 exits init mode; bit 1 enables key scan; bit 2 fast pot.
    skctl: u8,
    /// `SKSTAT` (`$0F` read): active-low status bits (bit 2 = key held, bit 3 = shift).
    skstat: u8,
    /// `KBCODE` (`$09` read): last latched keypad/keyboard code.
    kbcode: u8,

    // --- Clock dividers & polynomial generators ---
    /// Cycles until the 64 kHz clock ticks (`1..=28`).
    div64: u32,
    /// Cycles until the 15 kHz clock ticks (`1..=114`).
    div15: u32,
    /// Places in the 4-, 5-, 9- and 17-bit counters' sequences.
    poly4: u32,
    poly5: u32,
    poly9: u32,
    poly17: u32,

    // --- Analog pot ADC (`POT0..POT7`) ---
    /// External pot target values (`0..=228`) set by the console.
    pot_target: [u8; 8],
    /// Latched pot counter values (`POT0..POT7`).
    pot_latch: [u8; 8],
    /// Current pot scan counter (`0..=228`).
    pot_counter: u8,
    /// Active bitmask of pots still charging (`ALLPOT`, 1 = still charging, 0 = latched).
    allpot: u8,
    /// Whether a pot scan is currently running (started by `POTGO`).
    pot_scanning: bool,

    // --- Time ---
    /// Cycles counted since the state above was brought up to date.
    pending: u32,
    /// How many of them are in the sound already.
    heard: u32,
    /// Cycles after which something changes. Derived.
    event: u32,
    /// Cycles after which something changes or a sample ends: `pending` stays below it. Derived.
    until: u32,

    // --- Audio downsampling ---
    /// Cycles of the current sample so far.
    sample_accum: u32,
    /// Sum of the levels over them.
    sample_sum: f64,
    /// The level now.
    level: f64,
    /// The level it goes to, and the share of the way it has left after a cycle, as a power of e
    /// (infinite without a capacitor). Derived.
    target: f64,
    speed: f64,
    /// The chip's clock in Hz, which only the capacitor of a [`Load`] needs.
    clock: u32,
    /// Cycles in a sample.
    divider: u32,
    /// What makes levels of the volumes.
    load: Load,
    /// Output mono PCM buffer for the current frame.
    audio_buf: Vec<i16>,
}

impl Default for Pokey {
    fn default() -> Self {
        Self::new()
    }
}

/// `e` to the power `-x`, from sums and products alone so that every host gives the same bits.
fn decay(x: f64) -> f64 {
    if x > 32.0 {
        return 0.0;
    }
    let y = x / 64.0;
    let mut v = 1.0 - y * (1.0 - y / 2.0 * (1.0 - y / 3.0 * (1.0 - y / 4.0)));
    for _ in 0..6 {
        v *= v;
    }
    v
}

/// The clocks of the four channels.
struct Clocks {
    fast: [bool; 4],
    /// Whether the pair that a channel belongs to is joined.
    joined: [bool; 4],
    base: u32,
}

impl Pokey {
    /// Creates a POKEY at power on.
    #[must_use]
    pub fn new() -> Self {
        let mut p = Self {
            ch: std::array::from_fn(|_| Channel { left: 1, ..Channel::default() }),
            audctl: 0,
            irqen: 0,
            irqst: 0xFF,
            skctl: 0x03,
            skstat: 0xFF,
            kbcode: 0,
            div64: DIV_64K,
            div15: DIV_15K,
            poly4: 0,
            poly5: 0,
            poly9: 0,
            poly17: 0,
            pot_target: [114; 8],
            pot_latch: [228; 8],
            pot_counter: 0,
            allpot: 0,
            pot_scanning: false,
            pending: 0,
            heard: 0,
            event: 1,
            until: 1,
            sample_accum: 0,
            sample_sum: 0.0,
            level: 0.0,
            target: 0.0,
            speed: f64::INFINITY,
            clock: 1_789_773,
            divider: AUDIO_DIVIDER,
            load: Load::Linear(360),
            audio_buf: Vec::with_capacity(1024),
        };
        p.plan();
        p
    }

    /// Gives a sample every `divider` cycles of its `clock` (in Hz), with the levels that `load` makes of the volumes: 0
    /// with every volume at 0, and above it otherwise.
    pub fn set_output(&mut self, clock: u32, divider: u32, load: Load) {
        self.sync();
        self.clock = clock.max(1);
        self.divider = divider.max(1);
        self.load = load;
        (self.sample_accum, self.sample_sum, self.level) = (0, 0.0, 0.0);
        self.plan();
    }

    /// Resets POKEY registers and clears audio.
    pub fn reset(&mut self) {
        let fresh = Self::new();
        *self = Self { clock: self.clock, divider: self.divider, load: self.load, ..fresh };
        self.plan();
    }

    /// Whether POKEY is currently asserting `/IRQ` (active low on hardware -> `true` here).
    #[inline(always)]
    #[must_use]
    pub fn irq(&self) -> bool {
        (!self.irqst & self.irqen) != 0
    }

    /// Sets the target value (`0..=228`) for analog pot `index` (`0..8`).
    #[inline]
    pub fn set_pot(&mut self, index: usize, value: u8) {
        if index < 8 {
            self.pot_target[index] = value.min(228);
        }
    }

    /// Reports a keypad/keyboard key state to POKEY's scanner (Atari 5200 / 8-bit).
    ///
    /// When `pressed` is `Some(code)` and keyboard scanning is enabled (`SKCTL.1`), updates
    /// `KBCODE`, clears `SKSTAT.2`, and triggers the keyboard IRQ (`IRQST.6 = 0`) on a new press.
    pub fn set_key(&mut self, pressed: Option<u8>, trigger_irq: bool) {
        match pressed {
            Some(code) => {
                self.skstat &= !0x04;
                if (self.skctl & 0x02) != 0 {
                    self.kbcode = code;
                    if trigger_irq && (self.irqen & 0x40) != 0 {
                        self.irqst &= !0x40;
                    }
                }
            }
            None => {
                self.skstat |= 0x04;
            }
        }
    }

    /// Triggers a BREAK key IRQ (`IRQST.7 = 0`, used by Atari 5200 Start/Pause/Reset buttons).
    #[inline]
    pub fn trigger_break_irq(&mut self) {
        if (self.irqen & 0x80) != 0 {
            self.irqst &= !0x80;
        }
    }

    /// Clears the per-frame audio buffer.
    #[inline]
    pub fn clear_audio(&mut self) {
        self.audio_buf.clear();
    }

    /// Mono 16-bit audio samples generated since the last [`Pokey::clear_audio`].
    #[inline]
    #[must_use]
    pub fn audio(&self) -> &[i16] {
        &self.audio_buf
    }

    /// What `ALLPOT` gives a board that wires switches, not potentiometers, to the eight pot pins:
    /// the pins as they are (bit 0 for `POT0`), but 0 in init mode until `POTGO` is written. Asteroids
    /// Deluxe's self test expects that 0, and Major Havoc reads its switches after a `POTGO` in init
    /// mode.
    #[must_use]
    pub fn read_pins(&self, pins: u8) -> u8 {
        if self.init_mode() && !self.pot_scanning { 0 } else { pins }
    }

    /// Whether `SKCTL` holds the chip in init mode.
    #[must_use]
    pub fn init_mode(&self) -> bool {
        self.skctl & 0x03 == 0
    }

    /// Reads a POKEY register (`address & 0x0F`).
    #[must_use]
    pub fn read(&self, address: u16) -> u8 {
        match address & 0x0F {
            0x00..=0x07 => {
                let i = address & 0x07;
                // A pot that still charges shows the scan's count.
                if self.pot_scanning && self.allpot >> i & 1 != 0 {
                    self.pot_counter
                } else {
                    self.pot_latch[usize::from(i)]
                }
            }
            0x08 => self.allpot,
            0x09 => self.kbcode,
            0x0A => {
                // RANDOM: the upper 8 bits of the 17- or 9-bit counter; $FF in init mode.
                if self.init_mode() {
                    0xFF
                } else if self.audctl & 0x80 != 0 {
                    SEQ9[((self.poly9 + self.pending + 1) % POLY9) as usize]
                } else {
                    SEQ17[((self.poly17 + self.pending + 9) % POLY17) as usize]
                }
            }
            0x0D => 0x00, // SERIN
            0x0E => self.irqst,
            0x0F => self.skstat,
            _ => 0xFF,
        }
    }

    /// Writes a POKEY register (`address & 0x0F`).
    pub fn write(&mut self, address: u16, value: u8) {
        self.sync();
        match address & 0x0F {
            r @ 0x00..=0x07 => {
                let c = &mut self.ch[usize::from(r >> 1)];
                if r & 1 == 0 {
                    c.audf = value;
                } else {
                    c.audc = value;
                }
            }
            0x08 => self.audctl = value,
            0x09 => {
                // STIMER: reload all 4 channel counters and reset outputs.
                let k = self.clocks();
                for i in 0..4 {
                    self.ch[i].left = self.period(i, &k);
                    self.ch[i].out = false;
                }
            }
            0x0A => {
                // SKREST: reset serial/keyboard status error bits (5..7).
                self.skstat |= 0xE0;
            }
            0x0B => {
                // POTGO: start analog pot counter scan.
                self.pot_counter = 0;
                self.allpot = 0xFF;
                self.pot_scanning = true;
                for i in 0..8 {
                    if self.pot_target[i] == 0 {
                        self.pot_latch[i] = 0;
                        self.allpot &= !(1 << i);
                    }
                }
            }
            0x0D => {} // SEROUT
            0x0E => {
                // IRQEN: clearing a bit in IRQEN also clears (sets to 1) the corresponding IRQST bit.
                self.irqen = value;
                self.irqst |= !value;
            }
            0x0F => {
                self.skctl = value;
                if self.init_mode() {
                    // Init mode holds the polynomial counters and the two slow clocks at their
                    // start, and stops a pot scan.
                    (self.poly4, self.poly5, self.poly9, self.poly17) = (0, 0, 0, 0);
                    (self.div64, self.div15) = (DIV_64K, DIV_15K);
                    self.pot_scanning = false;
                    self.allpot = 0;
                }
            }
            _ => {}
        }
        self.plan();
    }

    /// Advances POKEY by `cycles` 1.79 MHz CPU cycles.
    #[inline]
    pub fn tick(&mut self, cycles: u32) {
        self.pending += cycles;
        if self.pending >= self.until {
            self.catch_up();
        }
    }

    fn catch_up(&mut self) {
        while self.pending >= self.until {
            let n = self.until;
            self.hear(n - self.heard);
            if n == self.event {
                self.pending -= n;
                self.heard = 0;
                self.advance(n);
                self.plan();
            } else {
                self.heard = n;
                if n >= LONG {
                    self.settle();
                }
                self.until = self.event.min(self.heard + self.divider - self.sample_accum);
            }
        }
    }

    /// Brings the state up to the cycles counted.
    fn sync(&mut self) {
        let n = std::mem::take(&mut self.pending);
        self.hear(n - self.heard);
        self.heard = 0;
        if n != 0 {
            self.advance(n);
        }
    }

    /// Brings all but the sound up to the cycles that are in the sound: nothing changes in them.
    fn settle(&mut self) {
        let n = std::mem::take(&mut self.heard);
        if n != 0 {
            self.advance(n);
            self.pending -= n;
            self.event -= n;
            self.until -= n;
        }
    }

    fn clocks(&self) -> Clocks {
        let on = |bit: u8| self.audctl & bit != 0;
        let (join01, join23) = (on(0x10), on(0x08));
        Clocks {
            fast: [on(0x40), on(0x40) && join01, on(0x20), on(0x20) && join23],
            joined: [join01, join01, join23, join23],
            base: if on(0x01) { DIV_15K } else { DIV_64K },
        }
    }

    /// The ticks between the times channel `i`'s divider runs out.
    fn period(&self, i: usize, k: &Clocks) -> u32 {
        let f = |i: usize| u32::from(self.ch[i].audf);
        match (k.joined[i] && i & 1 != 0, k.fast[i]) {
            (true, true) => f(i) * 256 + f(i - 1) + 7,
            (true, false) => f(i) * 256 + f(i - 1) + 1,
            (false, true) => f(i) + 4,
            (false, false) => f(i) + 1,
        }
    }

    /// Whether it matters when channel `i`'s divider runs out: it is heard, it is a filter's clock
    /// or it interrupts. The first channel of a joined pair has no divider of its own.
    fn matters(&self, i: usize, k: &Clocks) -> bool {
        if k.joined[i] && i & 1 == 0 {
            return false;
        }
        let c = &self.ch[i];
        (c.audc & 0x0F != 0 && c.audc & 0x10 == 0)
            || (i == 2 && self.audctl & 0x04 != 0)
            || (i == 3 && self.audctl & 0x02 != 0)
            || self.irqen & Self::timer_irq(i) != 0
    }

    /// The bit of `IRQEN` and `IRQST` for channel `i`'s timer (channel 2 has none).
    const fn timer_irq(i: usize) -> u8 {
        [0x01, 0x02, 0x00, 0x04][i]
    }

    /// Works out the level and when something changes next.
    fn plan(&mut self) {
        let k = self.clocks();
        let mut event = NO_EVENT;
        let stopped = self.init_mode();
        let to_base = if k.base == DIV_64K { self.div64 } else { self.div15 };
        for i in 0..4 {
            if !self.matters(i, &k) {
                continue;
            }
            if k.fast[i] {
                event = event.min(self.ch[i].left);
            } else if !stopped {
                event = event.min(to_base + (self.ch[i].left - 1) * k.base);
            }
        }
        if self.pot_scanning {
            event = event.min(if self.skctl & 0x04 != 0 { 1 } else { self.div15 });
        }
        self.event = event;
        self.until = event.min(self.divider - self.sample_accum);
        let (mut sum, mut current) = (0, 0);
        for (i, c) in self.ch.iter().enumerate() {
            let filtered = match i {
                0 => self.audctl & 0x04 != 0,
                1 => self.audctl & 0x02 != 0,
                _ => false,
            };
            let high = c.audc & 0x10 != 0 || (c.out ^ (filtered && c.hp_latch));
            if high {
                sum += i32::from(c.audc & 0x0F);
                current += PULL[usize::from(c.audc & 0x0F)];
            }
        }
        // A capacitor's speed for a conductance (nS) across it (pF).
        let speed = |pull: i64, picofarads: u32| {
            pull as f64 * 1000.0 / (f64::from(picofarads) * f64::from(self.clock))
        };
        (self.target, self.speed) = match self.load {
            Load::Linear(step) => (f64::from(sum * step), f64::INFINITY),
            Load::PullUp { ohms, picofarads, full } => {
                let up = 1_000_000_000 / i64::from(ohms.max(1));
                let share = |pull: i64| up as f64 / (up + LEAK + pull) as f64;
                let drop = f64::from(full) * (share(0) - share(current));
                (drop, speed(up + LEAK + current, picofarads))
            }
            Load::OpAmp { ohms, picofarads, full } => {
                let gain = f64::from(full) * f64::from(ohms) / 1e9;
                (gain * current as f64, speed(1_000_000_000 / i64::from(ohms.max(1)), picofarads))
            }
        };
        if self.speed > 16.0 {
            self.level = self.target;
        }
    }

    /// Moves all but the sound on by `n` cycles, in which at most the last one changes anything
    /// that matters.
    fn advance(&mut self, n: u32) {
        let (mut ticks64, mut ticks15) = (0, 0);
        if !self.init_mode() {
            self.poly4 = (self.poly4 + n) % POLY4;
            self.poly5 = (self.poly5 + n) % POLY5;
            self.poly9 = (self.poly9 + n) % POLY9;
            self.poly17 = (self.poly17 + n) % POLY17;
            let count = |left: &mut u32, every: u32| {
                if n < *left {
                    *left -= n;
                    return 0;
                }
                let past = n - *left;
                *left = every - past % every;
                1 + past / every
            };
            ticks64 = count(&mut self.div64, DIV_64K);
            ticks15 = count(&mut self.div15, DIV_15K);
        }
        if self.pot_scanning && !self.init_mode() {
            let steps = if self.skctl & 0x04 != 0 { n } else { ticks15 };
            for _ in 0..steps {
                self.step_pots();
            }
        }
        let k = self.clocks();
        let base = if k.base == DIV_64K { ticks64 } else { ticks15 };
        for i in 0..4 {
            let ticks = if k.fast[i] { n } else { base };
            if ticks < self.ch[i].left {
                self.ch[i].left -= ticks;
                continue;
            }
            let past = ticks - self.ch[i].left;
            let period = self.period(i, &k);
            self.ch[i].left = period - past % period;
            if self.matters(i, &k) {
                self.run_out(i);
            } else if !(k.joined[i] && i & 1 == 0) && self.ch[i].audc & 0xA0 == 0xA0 {
                // Unheard, a tone's output still turns over: the next note starts from it.
                self.ch[i].out ^= (past / period) & 1 == 0;
            }
        }
    }

    /// Channel `i`'s divider ran out: its output, the filter it clocks and its interrupt.
    fn run_out(&mut self, i: usize) {
        self.clock_output(i);
        if i == 2 && self.audctl & 0x04 != 0 {
            self.ch[0].hp_latch = self.ch[0].out;
        }
        if i == 3 && self.audctl & 0x02 != 0 {
            self.ch[1].hp_latch = self.ch[1].out;
        }
        self.irqst &= !(self.irqen & Self::timer_irq(i));
    }

    /// Adds `n` cycles of the present level to the sound.
    fn hear(&mut self, mut n: u32) {
        while n != 0 {
            let part = n.min(self.divider - self.sample_accum);
            self.sample_sum += self.target * f64::from(part);
            let away = self.level - self.target;
            if away != 0.0 {
                // Over `part` cycles the capacitor goes the rest of the way but for a share.
                let left = decay(self.speed * f64::from(part));
                self.sample_sum += away * (1.0 - left) / self.speed;
                // Near enough: the way that is left could not be heard.
                self.level =
                    if away.abs() < 0.01 { self.target } else { self.target + away * left };
            }
            self.sample_accum += part;
            n -= part;
            if self.sample_accum == self.divider {
                if self.audio_buf.len() < MAX_AUDIO_SAMPLES {
                    let mean = self.sample_sum / f64::from(self.divider);
                    self.audio_buf.push(mean as i16);
                }
                (self.sample_accum, self.sample_sum) = (0, 0.0);
            }
        }
    }

    /// Clocks channel `i`'s output as `AUDC` says: bit 7 clear lets the 5-bit counter hold it back
    /// when its bit is 1 (so 15 of 31 clocks pass, as heard from MAME 0.289's),
    /// bit 5 set turns it over, and otherwise it takes the 4-bit counter's bit (bit 6 set) or the
    /// 17-bit (or 9-bit) one's. Each channel sees the counters a cycle later than the one before.
    fn clock_output(&mut self, i: usize) {
        let audc = self.ch[i].audc;
        let late = |place: u32, period: u32| ((place + period - i as u32) % period) as usize;
        if audc & 0x80 == 0 && SEQ5[late(self.poly5, POLY5)] & 1 != 0 {
            return;
        }
        self.ch[i].out = if audc & 0x20 != 0 {
            !self.ch[i].out
        } else if audc & 0x40 != 0 {
            SEQ4[late(self.poly4, POLY4)] & 1 != 0
        } else if self.audctl & 0x80 != 0 {
            SEQ9[late(self.poly9, POLY9)] & 1 != 0
        } else {
            SEQ17[late(self.poly17, POLY17)] & 1 != 0
        };
    }

    #[inline]
    fn step_pots(&mut self) {
        if self.pot_counter < 228 {
            self.pot_counter += 1;
            for i in 0..8 {
                if (self.allpot & (1 << i)) != 0 && self.pot_counter >= self.pot_target[i] {
                    self.pot_latch[i] = self.pot_counter;
                    self.allpot &= !(1 << i);
                }
            }
        }
        if self.pot_counter >= 228 || self.allpot == 0 {
            for i in 0..8 {
                if (self.allpot & (1 << i)) != 0 {
                    self.pot_latch[i] = 228;
                }
            }
            self.allpot = 0;
            self.pot_scanning = false;
        }
    }
}
