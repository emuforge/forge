//! Konami K054539 8-channel stereo PCM / 4-bit DPCM wavetable synthesizer with internal
//! reverb delay RAM and periodic timer IRQ.
//!
//! Used in Mystical Warriors, Violent Storm, Metamorphic Force, Xexex, Lethal Enforcers,
//! Konami GX, and Polygonet arcade hardware.
//!
//! Hardware summary:
//! - 8 independent channels addressing a 24-bit external sample ROM (`16 MiB`) via
//!   [`SampleMemory`];
//! - Sample formats selected per channel in `0x200 + ch * 2` bits 3..2:
//!   - `0`: 8-bit signed linear PCM (`0x80` end-of-sample sentinel)
//!   - `1`: 16-bit signed little-endian linear PCM (`0x8000` end-of-sample sentinel)
//!   - `2`: 4-bit Konami power-of-2 DPCM (low nibble first; `0x88` byte end-of-sample sentinel)
//! - 24-bit frequency increment (`8.16` fixed point; `0x01_0000` = 1.0 sample per native 48 kHz tick);
//! - Logarithmic volume attenuation (`-0.5 dB` per register step) and 15-step stereo panning;
//! - 16 KiB internal reverb RAM delay line (`8192` 16-bit samples) with per-channel reverb send;
//! - Periodic 480 Hz timer IRQ (`48,000 / 100 = 480 Hz`) gated by global control `0x22F` bit 4;
//! - `forge-state` serialization (`K545` v1).

use std::sync::OnceLock;

use forge_state::{StateIo, Stateful};

use crate::SampleMemory;

/// Standard K054539 master clock in Hz (`18.432 MHz`).
pub const K054539_CLOCK_HZ: u32 = 18_432_000;

/// Master clocks per native stereo output sample (`18,432,000 / 384 = 48,000 Hz`).
pub const CLOCKS_PER_SAMPLE: u32 = 384;

/// Native stereo output sample rate in Hz at the standard `18.432 MHz` clock (`48,000 Hz`).
pub const NATIVE_SAMPLE_RATE: f64 = 18_432_000.0 / 384.0;

/// Default periodic timer IRQ interval in native samples (`48,000 / 100 = 480 Hz`).
pub const DEFAULT_TIMER_PERIOD_SAMPLES: u32 = 100;

/// Internal reverb delay RAM size in 16-bit samples (`8192` samples = `16 KiB`).
pub const REVERB_RAM_SAMPLES: usize = 8192;

/// 24-bit external sample ROM address mask (`16 MiB`).
pub const ROM_ADDR_MASK: u32 = 0x00FF_FFFF;

/// Konami K054539 4-bit DPCM delta table (exact powers of two, signed 8-bit steps).
pub const DPCM_DELTA: [i8; 16] = [0, 1, 2, 4, 8, 16, 32, 64, -128, -64, -32, -16, -8, -4, -2, -1];

/// Decodes a single 4-bit K054539 DPCM nibble, updating `acc` (`-32768..=32767`) in place.
#[inline(always)]
pub fn decode_dpcm_nibble(nibble: u8, acc: &mut i32) -> i16 {
    let delta = i32::from(DPCM_DELTA[usize::from(nibble & 0x0F)]) << 8;
    *acc = (*acc + delta).clamp(i32::from(i16::MIN), i32::from(i16::MAX));
    *acc as i16
}

/// Returns the precomputed 256-entry logarithmic attenuation table (`0..=65536` fixed-point gain,
/// `-0.5 dB` per step: `vol = 0 -> 65536`, `vol = 12 -> ~32846` = `-6.0 dB`).
pub fn gain_table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            if i >= 0xC0 {
                *slot = 0;
            } else {
                // -0.5 dB per step => 10^(-i / 40.0)
                let lin = 10.0_f64.powf(-(i as f64) / 40.0);
                *slot = (lin * 65536.0).round() as u32;
            }
        }
        t
    })
}

/// Returns stereo pan gains `(left, right)` in `0..=256` for 4-bit pan `0..=15`
/// (`1` = full left, `8` = center, `15` = full right; `0` defaults to center).
#[inline]
#[must_use]
pub const fn pan_gains(pan: u8) -> (i32, i32) {
    let p = pan & 0x0F;
    if p == 0 {
        return (181, 181);
    }
    // Map 1..=15 linearly across 0..=14 with smooth stereo balance.
    let idx = (p - 1) as i32; // 0..=14
    let right = (idx * 256) / 14;
    let left = 256 - right;
    (left, right)
}

/// Sample encoding format per K054539 channel (`0x200 + ch * 2`, bits 3..2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum SampleFormat {
    /// 8-bit signed linear PCM.
    #[default]
    Pcm8 = 0,
    /// 16-bit signed little-endian linear PCM.
    Pcm16 = 1,
    /// 4-bit Konami power-of-2 DPCM (low nibble first).
    Dpcm4 = 2,
}

impl SampleFormat {
    const fn from_ctrl(ctrl: u8) -> Self {
        match (ctrl >> 2) & 0x03 {
            1 => Self::Pcm16,
            2 => Self::Dpcm4,
            _ => Self::Pcm8,
        }
    }

    const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Pcm8),
            1 => Some(Self::Pcm16),
            2 => Some(Self::Dpcm4),
            _ => None,
        }
    }
}

/// Internal state of one K054539 wavetable channel.
#[derive(Debug, Clone, Default)]
struct Channel {
    delta: u32,
    volume: u8,
    reverb_send: u8,
    pan: u8,
    reverb_pan: u8,
    loop_addr: u32,
    start_addr: u32,
    ctrl0: u8,
    ctrl1: u8,
    playing: bool,
    pos: u32,
    frac: u32,
    high_nibble: bool,
    dpcm_acc: i32,
    prev_sample: i16,
    cur_sample: i16,
}

impl Channel {
    fn format(&self) -> SampleFormat {
        SampleFormat::from_ctrl(self.ctrl0)
    }

    fn loop_enable(&self) -> bool {
        (self.ctrl0 & 0x01) != 0
    }

    fn reverse(&self) -> bool {
        (self.ctrl0 & 0x02) != 0
    }

    fn ignore_end_marker(&self) -> bool {
        (self.ctrl0 & 0x20) != 0
    }

    fn key_on<M: SampleMemory + ?Sized>(&mut self, mem: Option<&M>) {
        self.playing = true;
        self.pos = self.start_addr & ROM_ADDR_MASK;
        self.frac = 0;
        self.high_nibble = false;
        self.dpcm_acc = 0;
        self.prev_sample = 0;
        self.cur_sample = 0;
        if let Some(m) = mem {
            self.fetch_next(m);
            self.prev_sample = self.cur_sample;
        }
    }

    fn step_addr(&mut self, bytes: u32) {
        if self.reverse() {
            self.pos = self.pos.wrapping_sub(bytes) & ROM_ADDR_MASK;
        } else {
            self.pos = self.pos.wrapping_add(bytes) & ROM_ADDR_MASK;
        }
    }

    fn handle_end_marker<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> bool {
        if self.loop_enable() {
            self.pos = self.loop_addr & ROM_ADDR_MASK;
            self.high_nibble = false;
            self.dpcm_acc = 0;
            // Fetch first sample at loop start (without recursing infinitely if loop_start is sentinel).
            let raw = mem.read_byte(self.pos);
            match self.format() {
                SampleFormat::Pcm8 => {
                    if !self.ignore_end_marker() && raw == 0x80 {
                        self.playing = false;
                        self.cur_sample = 0;
                        return false;
                    }
                    self.cur_sample = i16::from(raw as i8) << 8;
                    self.step_addr(1);
                }
                SampleFormat::Pcm16 => {
                    let hi = mem.read_byte(self.pos.wrapping_add(1) & ROM_ADDR_MASK);
                    let word = i16::from_le_bytes([raw, hi]);
                    if !self.ignore_end_marker() && word == i16::MIN {
                        self.playing = false;
                        self.cur_sample = 0;
                        return false;
                    }
                    self.cur_sample = word;
                    self.step_addr(2);
                }
                SampleFormat::Dpcm4 => {
                    if !self.ignore_end_marker() && raw == 0x88 {
                        self.playing = false;
                        self.cur_sample = 0;
                        return false;
                    }
                    self.cur_sample = decode_dpcm_nibble(raw & 0x0F, &mut self.dpcm_acc);
                    self.high_nibble = true;
                }
            }
            true
        } else {
            self.playing = false;
            self.cur_sample = 0;
            false
        }
    }

    fn fetch_next<M: SampleMemory + ?Sized>(&mut self, mem: &M) {
        self.prev_sample = self.cur_sample;
        let b0 = mem.read_byte(self.pos);
        match self.format() {
            SampleFormat::Pcm8 => {
                if !self.ignore_end_marker() && b0 == 0x80 {
                    self.handle_end_marker(mem);
                    return;
                }
                self.cur_sample = i16::from(b0 as i8) << 8;
                self.step_addr(1);
            }
            SampleFormat::Pcm16 => {
                let b1 = mem.read_byte(self.pos.wrapping_add(1) & ROM_ADDR_MASK);
                let word = i16::from_le_bytes([b0, b1]);
                if !self.ignore_end_marker() && word == i16::MIN {
                    self.handle_end_marker(mem);
                    return;
                }
                self.cur_sample = word;
                self.step_addr(2);
            }
            SampleFormat::Dpcm4 => {
                if !self.high_nibble && !self.ignore_end_marker() && b0 == 0x88 {
                    self.handle_end_marker(mem);
                    return;
                }
                let nibble = if self.high_nibble { (b0 >> 4) & 0x0F } else { b0 & 0x0F };
                self.cur_sample = decode_dpcm_nibble(nibble, &mut self.dpcm_acc);
                if self.high_nibble {
                    self.high_nibble = false;
                    self.step_addr(1);
                } else {
                    self.high_nibble = true;
                }
            }
        }
    }

    /// Steps channel by one native 48 kHz sample and returns `(dry_l, dry_r, reverb_send)`.
    fn step<M: SampleMemory + ?Sized>(&mut self, mem: &M, gains: &[u32; 256]) -> (i32, i32, i32) {
        if !self.playing {
            return (0, 0, 0);
        }

        // Linearly interpolate between prev_sample and cur_sample using 16-bit frac.
        let s0 = i32::from(self.prev_sample);
        let s1 = i32::from(self.cur_sample);
        let interp = s0 + (((s1 - s0) * (self.frac as i32)) >> 16);

        // Advance 8.16 fractional phase accumulator.
        let total = u64::from(self.frac) + u64::from(self.delta);
        let whole_steps = (total >> 16) as u32;
        self.frac = (total & 0xFFFF) as u32;
        for _ in 0..whole_steps {
            if !self.playing {
                break;
            }
            self.fetch_next(mem);
        }

        let vol_gain = i64::from(gains[usize::from(self.volume)]);
        let scaled = ((i64::from(interp) * vol_gain) >> 16) as i32;
        let (pan_l, pan_r) = pan_gains(self.pan);
        let dry_l = (scaled * pan_l) >> 8;
        let dry_r = (scaled * pan_r) >> 8;

        let rev_gain = if (self.ctrl1 & 0x01) != 0 {
            i64::from(gains[usize::from(self.reverb_send)])
        } else {
            0
        };
        let rev_in = ((i64::from(interp) * rev_gain) >> 16) as i32;
        (dry_l, dry_r, rev_in)
    }
}

/// Konami K054539 8-channel stereo wavetable synthesizer with reverb RAM and timer IRQ.
#[derive(Debug, Clone)]
pub struct K054539 {
    clock_hz: u32,
    regs: [u8; 0x230],
    control: u8,
    reverb_pos: u16,
    reverb_delay: u16,
    reverb_feedback: u8,
    reverb_ram: Vec<i16>,
    timer_period: u32,
    timer_counter: u32,
    timer_irq_pending: bool,
    channels: [Channel; 8],
}

impl Default for K054539 {
    fn default() -> Self {
        Self::new()
    }
}

impl K054539 {
    /// Creates a new K054539 clocked at `18.432 MHz` (`48,000 Hz` native sample rate).
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(K054539_CLOCK_HZ)
    }

    /// Creates a new K054539 with a custom master clock frequency in Hz.
    ///
    /// # Panics
    /// Panics if `clock_hz == 0`.
    #[must_use]
    pub fn with_clock(clock_hz: u32) -> Self {
        assert!(clock_hz > 0, "K054539 master clock must be non-zero");
        let mut channels: [Channel; 8] = core::array::from_fn(|_| Channel::default());
        for ch in &mut channels {
            ch.pan = 8; // Center default
            ch.reverb_send = 0xFF; // Silent reverb send by default
        }
        Self {
            clock_hz,
            regs: [0; 0x230],
            control: 0x01, // Master sound output enabled
            reverb_pos: 0,
            reverb_delay: 1024,
            reverb_feedback: 96, // ~37.5% reverb decay feedback
            reverb_ram: vec![0i16; REVERB_RAM_SAMPLES],
            timer_period: DEFAULT_TIMER_PERIOD_SAMPLES,
            timer_counter: 0,
            timer_irq_pending: false,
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

    /// Returns the native stereo output sample rate in Hz (`clock_hz / 384`).
    #[must_use]
    pub fn sample_rate(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCKS_PER_SAMPLE)
    }

    /// Configures the periodic timer IRQ interval in native samples (default `100` -> `480 Hz`).
    pub fn set_timer_period(&mut self, samples: u32) {
        self.timer_period = samples.max(1);
    }

    /// Configures the reverb delay tap length (`1..=8191` samples) and feedback (`0..=255`).
    pub fn set_reverb_params(&mut self, delay_samples: u16, feedback: u8) {
        self.reverb_delay = delay_samples.clamp(1, (REVERB_RAM_SAMPLES - 1) as u16);
        self.reverb_feedback = feedback;
    }

    /// Returns `true` if the K054539 periodic timer IRQ is currently pending.
    #[must_use]
    pub const fn irq_pending(&self) -> bool {
        self.timer_irq_pending && (self.control & 0x10) != 0
    }

    /// Acknowledges / clears the pending timer IRQ flag.
    pub fn ack_irq(&mut self) {
        self.timer_irq_pending = false;
    }

    /// Reads one K054539 register (`0x000..=0x22F`).
    #[must_use]
    pub fn read(&self, addr: u16) -> u8 {
        let a = usize::from(addr & 0x03FF);
        match a {
            0x22C => {
                let mut status = 0u8;
                for (i, ch) in self.channels.iter().enumerate() {
                    if ch.playing {
                        status |= 1 << i;
                    }
                }
                status
            }
            0x22F => self.control,
            0x000..=0x22E => self.regs[a],
            _ => 0,
        }
    }

    /// Writes one K054539 register (`0x000..=0x22F`).
    pub fn write<M: SampleMemory + ?Sized>(&mut self, addr: u16, data: u8, mem: Option<&M>) {
        let a = usize::from(addr & 0x03FF);
        if a < self.regs.len() {
            self.regs[a] = data;
        }
        match a {
            0x000..=0x0FF => {
                let ch_idx = a >> 5;
                let off = a & 0x1F;
                let ch = &mut self.channels[ch_idx];
                match off {
                    0x00 => ch.delta = (ch.delta & 0x00FF_FF00) | u32::from(data),
                    0x01 => ch.delta = (ch.delta & 0x00FF_00FF) | (u32::from(data) << 8),
                    0x02 => ch.delta = (ch.delta & 0x0000_FFFF) | (u32::from(data) << 16),
                    0x03 => ch.volume = data,
                    0x04 => ch.reverb_send = data,
                    0x05 => ch.pan = data & 0x0F,
                    0x06 => ch.reverb_pan = data & 0x0F,
                    0x08 => ch.loop_addr = (ch.loop_addr & 0x00FF_FF00) | u32::from(data),
                    0x09 => ch.loop_addr = (ch.loop_addr & 0x00FF_00FF) | (u32::from(data) << 8),
                    0x0A => ch.loop_addr = (ch.loop_addr & 0x0000_FFFF) | (u32::from(data) << 16),
                    0x0C => ch.start_addr = (ch.start_addr & 0x00FF_FF00) | u32::from(data),
                    0x0D => ch.start_addr = (ch.start_addr & 0x00FF_00FF) | (u32::from(data) << 8),
                    0x0E => ch.start_addr = (ch.start_addr & 0x0000_FFFF) | (u32::from(data) << 16),
                    _ => {}
                }
            }
            0x200..=0x20F => {
                let ch_idx = (a - 0x200) >> 1;
                if (a & 1) == 0 {
                    self.channels[ch_idx].ctrl0 = data;
                } else {
                    self.channels[ch_idx].ctrl1 = data;
                }
            }
            0x214 => {
                // Key-On bitmask (bits 7..0).
                for (i, ch) in self.channels.iter_mut().enumerate() {
                    if (data & (1 << i)) != 0 {
                        ch.key_on(mem);
                    }
                }
            }
            0x215 => {
                // Key-Off bitmask (bits 7..0).
                for (i, ch) in self.channels.iter_mut().enumerate() {
                    if (data & (1 << i)) != 0 {
                        ch.playing = false;
                        ch.cur_sample = 0;
                    }
                }
            }
            0x22D => {
                self.reverb_delay = ((self.reverb_delay & 0xFF00) | u16::from(data)).clamp(1, 8191);
            }
            0x22E => {
                self.reverb_delay =
                    ((self.reverb_delay & 0x00FF) | (u16::from(data & 0x1F) << 8)).clamp(1, 8191);
            }
            0x22F => {
                self.control = data;
                if (data & 0x10) == 0 {
                    self.timer_irq_pending = false;
                }
                if (data & 0x80) != 0 {
                    self.reverb_ram.fill(0);
                    self.reverb_pos = 0;
                }
            }
            _ => {}
        }
    }

    /// Advances all 8 channels, the reverb delay line, and the periodic timer by one native
    /// sample (`48 kHz`), calling `on_timer_irq()` whenever the timer fires, and returns stereo
    /// `(left, right)` PCM.
    pub fn step_sample_stereo_with_irq<M, F>(&mut self, mem: &M, mut on_timer_irq: F) -> (i16, i16)
    where
        M: SampleMemory + ?Sized,
        F: FnMut(),
    {
        // Step periodic timer IRQ generator.
        if (self.control & 0x10) != 0 {
            self.timer_counter += 1;
            if self.timer_counter >= self.timer_period {
                self.timer_counter = 0;
                self.timer_irq_pending = true;
                on_timer_irq();
            }
        }

        let gains = gain_table();
        let mut mix_l = 0i32;
        let mut mix_r = 0i32;
        let mut rev_bus = 0i32;

        for ch in &mut self.channels {
            let (dl, dr, rv) = ch.step(mem, gains);
            mix_l += dl;
            mix_r += dr;
            rev_bus += rv;
        }

        // Process internal 16 KiB reverb delay line if enabled (`control` bit 5).
        if (self.control & 0x20) != 0 {
            let write_idx = usize::from(self.reverb_pos) & (REVERB_RAM_SAMPLES - 1);
            let delay = usize::from(self.reverb_delay).clamp(1, REVERB_RAM_SAMPLES - 1);
            let read_idx = (write_idx + REVERB_RAM_SAMPLES - delay) & (REVERB_RAM_SAMPLES - 1);
            let delayed = i32::from(self.reverb_ram[read_idx]);
            let fb = (delayed * i32::from(self.reverb_feedback)) >> 8;
            let next_val = (rev_bus + fb).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            self.reverb_ram[write_idx] = next_val;
            self.reverb_pos = ((write_idx + 1) & (REVERB_RAM_SAMPLES - 1)) as u16;
            mix_l += delayed >> 1;
            mix_r += delayed >> 1;
        }

        if (self.control & 0x01) == 0 {
            return (0, 0);
        }

        let out_l = (mix_l >> 2).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let out_r = (mix_r >> 2).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        (out_l, out_r)
    }

    /// Advances by one native 48 kHz sample and returns stereo `(left, right)` PCM.
    pub fn step_sample_stereo<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> (i16, i16) {
        self.step_sample_stereo_with_irq(mem, || {})
    }

    /// Advances by one native 48 kHz sample and returns a mono downmix.
    pub fn step_sample<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> i16 {
        let (l, r) = self.step_sample_stereo(mem);
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }
}

impl Stateful for K054539 {
    /// Section `K545`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"K545", 1, |io, _| {
            self.clock_hz.state(io);
            self.regs.state(io);
            self.control.state(io);
            self.reverb_pos.state(io);
            self.reverb_delay.state(io);
            self.reverb_feedback.state(io);
            self.reverb_ram.state(io);
            self.timer_period.state(io);
            self.timer_counter.state(io);
            self.timer_irq_pending.state(io);
            for ch in &mut self.channels {
                ch.delta.state(io);
                ch.volume.state(io);
                ch.reverb_send.state(io);
                ch.pan.state(io);
                ch.reverb_pan.state(io);
                ch.loop_addr.state(io);
                ch.start_addr.state(io);
                ch.ctrl0.state(io);
                ch.ctrl1.state(io);
                let mut fmt = ch.format() as u8;
                fmt.state(io);
                if io.loading() && SampleFormat::from_u8(fmt).is_none() {
                    io.fail("K054539 sample format invalid");
                }
                ch.playing.state(io);
                ch.pos.state(io);
                ch.frac.state(io);
                ch.high_nibble.state(io);
                ch.dpcm_acc.state(io);
                ch.prev_sample.state(io);
                ch.cur_sample.state(io);
            }
            if io.loading()
                && (self.clock_hz == 0
                    || self.timer_period == 0
                    || self.reverb_ram.len() != REVERB_RAM_SAMPLES)
            {
                io.fail("K054539 internal state invalid");
            }
        });
    }
}
