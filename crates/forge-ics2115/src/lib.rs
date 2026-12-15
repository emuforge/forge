//! ICS2115 WaveFront 32-voice wavetable digital audio synthesizer.
//!
//! Features:
//! - 32 independent wavetable voices with indirect per-voice register bank (`0x00..=0x1F`) and
//!   global control/timer registers (`0x40..=0x4F`);
//! - 16-bit signed linear PCM, 8-bit signed linear PCM, and 8-bit ITU-T G.711 u-law sample fetch
//!   from external wave ROM via [`Ics2115Memory`];
//! - 20-bit integer + 12-bit fractional phase accumulator with 6.9 fixed-point frequency step,
//!   linear sample interpolation, forward looping, and bidirectional (ping-pong) looping;
//! - Hardware logarithmic volume envelope generator (12-bit exponent/mantissa volume table at
//!   -6 dB per 256 steps) with 4-rate prescaler, loop/ping-pong ramps, and ramp IRQs;
//! - 8-bit per-voice stereo panning (`0x00` = full left, `0x80` = center, `0xFF` = full right);
//! - Dual programmable timers with prescalers and IRQ status/callback support;
//! - Native chip output rate (`33,075 Hz` at `33.8688 MHz / 1024`), safe Rust
//!   (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`I215` v1).
//!
//! Sources (facts only): Integrated Circuit Systems *ICS2115 WaveFront Synthesizer* technical
//! documentation and ITU-T G.711 u-law specification.

#![forbid(unsafe_code)]

mod state;

/// Standard ICS2115 master crystal clock in Hz (`33.8688 MHz`).
pub const ICS2115_CLOCK_HZ: u32 = 33_868_800;

/// Master clocks per native stereo output sample (`32 voices * 32 clocks = 1024`).
pub const CLOCKS_PER_SAMPLE: u32 = 1024;

/// Native stereo output sample rate in Hz at the standard `33.8688 MHz` clock (`33,075 Hz`).
pub const NATIVE_SAMPLE_RATE: f64 = 33_868_800.0 / 1024.0;

/// Number of hardware wavetable oscillators (voices).
pub const NUM_VOICES: usize = 32;

/// Fractional precision bits in the internal 32-bit wave accumulator (`20.12` fixed point).
pub const ACC_FRAC_BITS: u32 = 12;

/// Mask for the 12-bit fractional phase component (`0x0FFF`).
pub const ACC_FRAC_MASK: u32 = (1 << ACC_FRAC_BITS) - 1;

/// Mask for the 20-bit integer sample offset within a wave bank (`0x0F_FFFF`).
pub const ACC_INT_MASK: u32 = 0x000F_FFFF;

/// Indirect per-voice and global register addresses.
pub mod reg {
    /// Oscillator Configuration (8-bit, MSB).
    pub const OSC_CONF: u8 = 0x00;
    /// Wavesample Frequency Increment (16-bit, 6.9 fixed point; `0x0400` = 1.0x).
    pub const OSC_FC: u8 = 0x01;
    /// Loop Start Address High (16-bit, integer bits 19..4).
    pub const OSC_STRT_H: u8 = 0x02;
    /// Loop Start Address Low (8-bit, MSB: integer bits 3..0 + frac bits 11..8).
    pub const OSC_STRT_L: u8 = 0x03;
    /// Loop End Address High (16-bit, integer bits 19..4).
    pub const OSC_END_H: u8 = 0x04;
    /// Loop End Address Low (8-bit, MSB: integer bits 3..0 + frac bits 11..8).
    pub const OSC_END_L: u8 = 0x05;
    /// Volume Increment / Ramp Rate (8-bit, MSB: bits 7..6 rate prescaler, bits 5..0 step).
    pub const V_INCR: u8 = 0x06;
    /// Volume Ramp Start Boundary (8-bit, MSB).
    pub const V_START: u8 = 0x07;
    /// Volume Ramp End Boundary (8-bit, MSB).
    pub const V_END: u8 = 0x08;
    /// Current Volume Accumulator (16-bit; top 12 bits index the log volume table).
    pub const VOL_ACC: u8 = 0x09;
    /// Current Wave Address High (16-bit, integer bits 19..4).
    pub const OSC_ACC_H: u8 = 0x0A;
    /// Current Wave Address Low (16-bit: integer bits 3..0 in 15..12, frac in 11..0).
    pub const OSC_ACC_L: u8 = 0x0B;
    /// Stereo Pan (`0x00` = full left, `0x80` = center, `0xFF` = full right; 8-bit, MSB).
    pub const OSC_PAN: u8 = 0x0C;
    /// Volume Envelope Control (8-bit, MSB).
    pub const V_CTL: u8 = 0x0D;
    /// Active Oscillator Count (`0..=31` -> `1..=32` active voices; 8-bit, MSB).
    pub const ACTIVE_OSC: u8 = 0x0E;
    /// Voice Interrupt Source Readback (8-bit, MSB; clears returned voice IRQ on read).
    pub const IRQV: u8 = 0x0F;
    /// Oscillator Control: bit 0 = stopped (`1` = off, `0` = running), bit 1 = done (8-bit, MSB).
    pub const OSC_CTL: u8 = 0x10;
    /// Static Wave Bank Address bits 27..20 (8-bit, MSB).
    pub const OSC_SADDR: u8 = 0x11;

    /// Timer 1 Preset / Reload (`0` stops timer; `1..=255` sets period; 8-bit, MSB).
    pub const TIMER1_PRESET: u8 = 0x40;
    /// Timer 2 Preset / Reload (`0` stops timer; `1..=255` sets period; 8-bit, MSB).
    pub const TIMER2_PRESET: u8 = 0x41;
    /// Timer 1 Prescaler (`0..=255`, divides native sample tick by `prescale + 1`; 8-bit, MSB).
    pub const TIMER1_PRESCALE: u8 = 0x42;
    /// Timer 2 Prescaler (`0..=255`, divides native sample tick by `prescale + 1`; 8-bit, MSB).
    pub const TIMER2_PRESCALE: u8 = 0x43;
    /// Global IRQ Enable Mask (bit 0 = T1, bit 1 = T2, bit 2 = Wave, bit 3 = Ramp; 8-bit, MSB).
    pub const IRQ_ENABLE: u8 = 0x4A;
    /// Global IRQ Pending Status (read) / Timer IRQ Ack (write-1-to-clear bits 0..1; 8-bit, MSB).
    pub const IRQ_STATUS: u8 = 0x4B;
    /// Selected Oscillator for Per-Voice Register Access (`0..=31`; 8-bit, MSB).
    pub const OSC_SELECT: u8 = 0x4F;
}

/// Bit flags for [`reg::OSC_CONF`] (`0x00`).
pub mod osc_conf {
    /// Bit 0: `1` = 8-bit u-law compressed sample, `0` = linear PCM.
    pub const ULAW: u8 = 0x01;
    /// Bit 1: `1` = 8-bit signed linear PCM, `0` = 16-bit signed linear PCM (when `ULAW == 0`).
    pub const PCM_8BIT: u8 = 0x02;
    /// Bit 3: Loop enable (`1` = loop between `OscStrt` and `OscEnd`, `0` = one-shot).
    pub const LOOP: u8 = 0x08;
    /// Bit 4: Bidirectional (ping-pong) loop enable.
    pub const BIDIR: u8 = 0x10;
    /// Bit 5: Wave boundary IRQ enable.
    pub const IRQ_ENABLE: u8 = 0x20;
    /// Bit 6: Playback direction (`0` = forward, `1` = reverse).
    pub const REVERSE: u8 = 0x40;
    /// Bit 7: Wave IRQ pending status flag.
    pub const IRQ_PENDING: u8 = 0x80;
}

/// Bit flags for [`reg::V_CTL`] (`0x0D`).
pub mod v_ctl {
    /// Bit 0: Volume ramp stopped (`1` = stopped, `0` = running).
    pub const STOPPED: u8 = 0x01;
    /// Bit 1: Volume ramp completed flag (set on one-shot boundary hit).
    pub const DONE: u8 = 0x02;
    /// Bit 3: Volume ramp loop enable.
    pub const LOOP: u8 = 0x08;
    /// Bit 4: Volume ramp bidirectional (ping-pong) enable.
    pub const BIDIR: u8 = 0x10;
    /// Bit 5: Volume ramp IRQ enable.
    pub const IRQ_ENABLE: u8 = 0x20;
    /// Bit 6: Ramp direction (`0` = up / increasing, `1` = down / decreasing).
    pub const REVERSE: u8 = 0x40;
    /// Bit 7: Volume ramp IRQ pending status flag.
    pub const IRQ_PENDING: u8 = 0x80;
}

/// Bit flags for [`reg::OSC_CTL`] (`0x10`).
pub mod osc_ctl {
    /// Bit 0: Oscillator stopped (`1` = off/stopped, `0` = running).
    pub const STOPPED: u8 = 0x01;
    /// Bit 1: Oscillator reached end boundary in one-shot mode.
    pub const DONE: u8 = 0x02;
}

/// Bit flags for [`reg::IRQ_ENABLE`] (`0x4A`), [`reg::IRQ_STATUS`] (`0x4B`), and Port 0 status.
pub mod irq_bits {
    /// Bit 0: Timer 1 IRQ.
    pub const TIMER1: u8 = 0x01;
    /// Bit 1: Timer 2 IRQ.
    pub const TIMER2: u8 = 0x02;
    /// Bit 2: Oscillator wave boundary IRQ.
    pub const WAVE: u8 = 0x04;
    /// Bit 3: Volume envelope ramp IRQ.
    pub const RAMP: u8 = 0x08;
    /// Bit 7: Master IRQ line active (Port 0 status read only).
    pub const MASTER: u8 = 0x80;
}

/// External wave ROM/RAM interface for [`Ics2115`].
///
/// Implemented automatically for slices (`[u8]`), fixed arrays (`[u8; N]`), `Vec<u8>`, and
/// references, or implement directly for custom banked wave memory.
pub trait Ics2115Memory {
    /// Reads one byte from external wave memory at byte address `addr`.
    fn read_byte(&self, addr: u32) -> u8;
}

impl Ics2115Memory for [u8] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        if self.is_empty() {
            return 0;
        }
        let a = addr as usize;
        self[if a < self.len() { a } else { a % self.len() }]
    }
}

impl<const N: usize> Ics2115Memory for [u8; N] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl Ics2115Memory for Vec<u8> {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl<T: Ics2115Memory + ?Sized> Ics2115Memory for &T {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        (**self).read_byte(addr)
    }
}

/// Decodes an 8-bit ITU-T G.711 u-law byte to a signed 16-bit linear PCM sample (`-32124..=32124`).
///
/// Matches the standard G.711 / MIL-STD-188-113 companding law:
/// - `0xFF` -> `0`, `0x7F` -> `0`
/// - `0x80` -> `+32124`, `0x00` -> `-32124`
#[inline]
#[must_use]
pub const fn decode_ulaw(byte: u8) -> i16 {
    let u = !byte;
    let sign = u & 0x80;
    let exponent = ((u >> 4) & 0x07) as u32;
    let mantissa = (u & 0x0F) as i32;
    let magnitude = ((((mantissa << 1) + 33) << exponent) - 33) << 2;
    if sign != 0 { -magnitude as i16 } else { magnitude as i16 }
}

/// Converts a 12-bit ICS2115 logarithmic volume index (`0..=4095`) into a 16-bit linear gain
/// (`0..=65408`).
///
/// The 12-bit index consists of a 4-bit exponent (bits 11..8) and an 8-bit mantissa (bits 7..0):
/// - `0` produces exact silence (`0`);
/// - Each decrement of 256 (one exponent step) halves linear amplitude (`-6.02 dB`);
/// - `0xFFF` (`4095`) produces full gain (`65408`, 0 dB).
#[inline]
#[must_use]
pub const fn volume_to_linear(vol12: u16) -> u16 {
    let idx = vol12 & 0x0FFF;
    if idx == 0 {
        return 0;
    }
    let exp = (idx >> 8) as u32;
    let mantissa = 0x0100u32 | ((idx & 0x00FF) as u32);
    ((mantissa << exp) >> 8) as u16
}

/// Builds the full 4096-entry ICS2115 logarithmic volume lookup table at compile time.
const fn build_volume_table() -> [u16; 4096] {
    let mut table = [0u16; 4096];
    let mut i = 0usize;
    while i < 4096 {
        table[i] = volume_to_linear(i as u16);
        i += 1;
    }
    table
}

/// Precomputed 4096-entry logarithmic volume table.
const VOLUME_TABLE: [u16; 4096] = build_volume_table();

/// Internal programmable timer state (Timer 1 or Timer 2).
#[derive(Debug, Clone, Default)]
pub(crate) struct Timer {
    pub preset: u8,
    pub prescale: u8,
    pub prescale_cnt: u8,
    pub counter: u8,
    pub running: bool,
}

impl Timer {
    fn write_preset(&mut self, val: u8) {
        self.preset = val;
        if val == 0 {
            self.running = false;
            self.counter = 0;
            self.prescale_cnt = 0;
        } else {
            self.running = true;
            self.counter = val;
            self.prescale_cnt = self.prescale;
        }
    }

    fn write_prescale(&mut self, val: u8) {
        self.prescale = val;
        self.prescale_cnt = val;
    }

    /// Advances the timer by one native sample tick. Returns `true` when the timer expires.
    fn step(&mut self) -> bool {
        if !self.running || self.preset == 0 {
            return false;
        }
        if self.prescale_cnt > 0 {
            self.prescale_cnt -= 1;
            return false;
        }
        self.prescale_cnt = self.prescale;
        if self.counter > 1 {
            self.counter -= 1;
            false
        } else {
            self.counter = self.preset;
            true
        }
    }
}

/// Internal per-voice wavetable oscillator & volume envelope state.
#[derive(Debug, Clone)]
pub(crate) struct Voice {
    pub osc_conf: u8,
    pub osc_fc: u16,
    pub start: u32,
    pub end: u32,
    pub acc: u32,
    pub vincr: u8,
    pub vstart: u8,
    pub vend: u8,
    pub vol_acc: u16,
    pub vol_prescale_cnt: u16,
    pub pan: u8,
    pub vctl: u8,
    pub osc_ctl: u8,
    pub saddr: u8,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            osc_conf: 0,
            osc_fc: 0,
            start: 0,
            end: 0,
            acc: 0,
            vincr: 0,
            vstart: 0,
            vend: 0,
            vol_acc: 0,
            vol_prescale_cnt: 0,
            pan: 0x80,
            vctl: v_ctl::STOPPED,
            osc_ctl: osc_ctl::STOPPED,
            saddr: 0,
        }
    }
}

impl Voice {
    /// Returns whether this oscillator is actively advancing.
    #[inline(always)]
    fn is_running(&self) -> bool {
        (self.osc_ctl & osc_ctl::STOPPED) == 0
    }

    /// Reads one decoded 16-bit signed sample at 20-bit sample index `sample_idx` within `saddr`.
    #[inline]
    fn fetch_sample<M: Ics2115Memory + ?Sized>(&self, mem: &M, sample_idx: u32) -> i32 {
        let bank_base = u32::from(self.saddr) << 20;
        let idx = sample_idx & ACC_INT_MASK;
        if (self.osc_conf & osc_conf::ULAW) != 0 {
            i32::from(decode_ulaw(mem.read_byte(bank_base | idx)))
        } else if (self.osc_conf & osc_conf::PCM_8BIT) != 0 {
            i32::from(mem.read_byte(bank_base | idx) as i8) << 8
        } else {
            let byte_addr = bank_base.wrapping_add(idx << 1);
            let lo = mem.read_byte(byte_addr);
            let hi = mem.read_byte(byte_addr.wrapping_add(1));
            i32::from(i16::from_le_bytes([lo, hi]))
        }
    }

    /// Computes the next sample index for linear interpolation along the current playback bounds.
    #[inline]
    fn next_interp_index(&self, cur_idx: u32) -> u32 {
        let start_idx = (self.start >> ACC_FRAC_BITS) & ACC_INT_MASK;
        let end_idx = (self.end >> ACC_FRAC_BITS) & ACC_INT_MASK;
        let reverse = (self.osc_conf & osc_conf::REVERSE) != 0;
        let looping = (self.osc_conf & osc_conf::LOOP) != 0;
        let bidir = (self.osc_conf & osc_conf::BIDIR) != 0;

        if !reverse {
            let next = cur_idx.wrapping_add(1) & ACC_INT_MASK;
            if next >= end_idx && end_idx > start_idx {
                if looping { if bidir { cur_idx } else { start_idx } } else { cur_idx }
            } else {
                next
            }
        } else if cur_idx <= start_idx && end_idx > start_idx {
            if looping { if bidir { cur_idx } else { end_idx.saturating_sub(1) } } else { cur_idx }
        } else {
            cur_idx.wrapping_sub(1) & ACC_INT_MASK
        }
    }

    /// Steps the hardware volume ramp by one native sample tick.
    fn step_volume_ramp(&mut self) {
        if (self.vctl & v_ctl::STOPPED) != 0 {
            return;
        }
        let rate_shift = u32::from((self.vincr >> 6) & 0x03);
        let period: u16 = 1u16 << (rate_shift * 3); // 1, 8, 64, or 512 native samples
        if self.vol_prescale_cnt > 0 {
            self.vol_prescale_cnt -= 1;
            return;
        }
        self.vol_prescale_cnt = period - 1;

        let step = u32::from(self.vincr & 0x3F) << 4;
        if step == 0 {
            return;
        }

        let lo = u32::from(self.vstart.min(self.vend)) << 8;
        let hi = u32::from(self.vstart.max(self.vend)) << 8;
        let cur = u32::from(self.vol_acc);
        let reverse = (self.vctl & v_ctl::REVERSE) != 0;
        let looping = (self.vctl & v_ctl::LOOP) != 0;
        let bidir = (self.vctl & v_ctl::BIDIR) != 0;

        if !reverse {
            let next = cur + step;
            if next >= hi {
                if (self.vctl & v_ctl::IRQ_ENABLE) != 0 {
                    self.vctl |= v_ctl::IRQ_PENDING;
                }
                if looping {
                    if bidir {
                        self.vctl |= v_ctl::REVERSE;
                        let overshoot = next - hi;
                        self.vol_acc = hi.saturating_sub(overshoot).max(lo) as u16;
                    } else {
                        let span = hi.saturating_sub(lo);
                        self.vol_acc =
                            if span > 0 { (lo + ((next - lo) % span)) as u16 } else { lo as u16 };
                    }
                } else {
                    self.vol_acc = hi as u16;
                    self.vctl |= v_ctl::STOPPED | v_ctl::DONE;
                }
            } else {
                self.vol_acc = next as u16;
            }
        } else if cur <= lo + step {
            if (self.vctl & v_ctl::IRQ_ENABLE) != 0 {
                self.vctl |= v_ctl::IRQ_PENDING;
            }
            if looping {
                if bidir {
                    self.vctl &= !v_ctl::REVERSE;
                    let overshoot = (lo + step) - cur;
                    self.vol_acc = (lo + overshoot).min(hi) as u16;
                } else {
                    let span = hi.saturating_sub(lo);
                    let under = (lo + step) - cur;
                    self.vol_acc = if span > 0 {
                        (hi - (under % span)).clamp(lo, hi) as u16
                    } else {
                        hi as u16
                    };
                }
            } else {
                self.vol_acc = lo as u16;
                self.vctl |= v_ctl::STOPPED | v_ctl::DONE;
            }
        } else {
            self.vol_acc = (cur - step) as u16;
        }
    }

    /// Steps the oscillator by one native sample and returns its stereo `(left, right)` contribution.
    fn step<M: Ics2115Memory + ?Sized>(&mut self, mem: &M) -> (i32, i32) {
        self.step_volume_ramp();

        if !self.is_running() {
            return (0, 0);
        }

        // Interpolated sample read at current 20.12 accumulator position.
        let int_idx = (self.acc >> ACC_FRAC_BITS) & ACC_INT_MASK;
        let frac = (self.acc & ACC_FRAC_MASK) as i32;
        let s0 = self.fetch_sample(mem, int_idx);
        let sample = if frac == 0 {
            s0
        } else {
            let s1 = self.fetch_sample(mem, self.next_interp_index(int_idx));
            s0 + (((s1 - s0) * frac) >> ACC_FRAC_BITS)
        };

        // Advance wave phase accumulator (6.9 fixed-point OscFC aligned to 20.12 accumulator).
        let step = u64::from(self.osc_fc & 0xFFFE) << 2;
        let start = u64::from(self.start);
        let end = u64::from(self.end);
        let cur = u64::from(self.acc);
        let reverse = (self.osc_conf & osc_conf::REVERSE) != 0;
        let looping = (self.osc_conf & osc_conf::LOOP) != 0;
        let bidir = (self.osc_conf & osc_conf::BIDIR) != 0;

        if !reverse {
            let next = cur + step;
            if end > start && next >= end {
                if (self.osc_conf & osc_conf::IRQ_ENABLE) != 0 {
                    self.osc_conf |= osc_conf::IRQ_PENDING;
                }
                if looping {
                    if bidir {
                        self.osc_conf |= osc_conf::REVERSE;
                        let overshoot = next - end;
                        self.acc = end.saturating_sub(overshoot).max(start) as u32;
                    } else {
                        let span = end - start;
                        self.acc = (start + ((next - start) % span)) as u32;
                    }
                } else {
                    self.acc = end as u32;
                    self.osc_ctl |= osc_ctl::STOPPED | osc_ctl::DONE;
                }
            } else {
                self.acc = next as u32;
            }
        } else if end > start && cur <= start + step {
            if (self.osc_conf & osc_conf::IRQ_ENABLE) != 0 {
                self.osc_conf |= osc_conf::IRQ_PENDING;
            }
            if looping {
                if bidir {
                    self.osc_conf &= !osc_conf::REVERSE;
                    let overshoot = (start + step) - cur;
                    self.acc = (start + overshoot).min(end) as u32;
                } else {
                    let span = end - start;
                    let under = (start + step) - cur;
                    self.acc = (end - (under % span)).clamp(start, end) as u32;
                }
            } else {
                self.acc = start as u32;
                self.osc_ctl |= osc_ctl::STOPPED | osc_ctl::DONE;
            }
        } else {
            self.acc = cur.wrapping_sub(step) as u32;
        }

        // Apply 12-bit logarithmic volume gain and 8-bit stereo panning.
        let vol_idx = usize::from(self.vol_acc >> 4);
        let vol_gain = i64::from(VOLUME_TABLE[vol_idx]);
        let scaled = ((i64::from(sample) * vol_gain) >> 16) as i32;

        let right_pan = i32::from(self.pan);
        let left_pan = 255 - right_pan;
        let left = (scaled * left_pan) >> 8;
        let right = (scaled * right_pan) >> 8;
        (left, right)
    }
}

/// ICS2115 WaveFront 32-voice wavetable sound synthesizer.
#[derive(Debug, Clone)]
pub struct Ics2115 {
    pub(crate) clock_hz: u32,
    pub(crate) reg_select: u8,
    pub(crate) active_osc: u8,
    pub(crate) active_osc_count: u8,
    pub(crate) irq_enable: u8,
    pub(crate) timer_irq_pending: u8,
    pub(crate) last_irq_line: bool,
    pub(crate) timers: [Timer; 2],
    pub(crate) voices: [Voice; NUM_VOICES],
}

impl Default for Ics2115 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ics2115 {
    /// Creates a new ICS2115 synthesizer clocked at the standard `33.8688 MHz` crystal
    /// (`33,075 Hz` native output sample rate).
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(ICS2115_CLOCK_HZ)
    }

    /// Creates a new ICS2115 synthesizer with a custom master clock frequency in Hz.
    ///
    /// # Panics
    /// Panics if `clock_hz == 0`.
    #[must_use]
    pub fn with_clock(clock_hz: u32) -> Self {
        assert!(clock_hz > 0, "ICS2115 master clock must be non-zero");
        Self {
            clock_hz,
            reg_select: 0,
            active_osc: 0,
            active_osc_count: (NUM_VOICES - 1) as u8,
            irq_enable: 0,
            timer_irq_pending: 0,
            last_irq_line: false,
            timers: [Timer::default(), Timer::default()],
            voices: core::array::from_fn(|_| Voice::default()),
        }
    }

    /// Resets all voices, timers, and global registers to power-on state while preserving clock.
    pub fn reset(&mut self) {
        let clock_hz = self.clock_hz;
        *self = Self::with_clock(clock_hz);
    }

    /// Returns the configured master clock frequency in Hz.
    #[must_use]
    pub const fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Returns the native stereo output sample rate in Hz (`clock_hz / 1024`).
    #[must_use]
    pub fn sample_rate(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCKS_PER_SAMPLE)
    }

    /// Returns the number of currently active oscillators (`1..=32`).
    #[must_use]
    pub const fn active_voice_count(&self) -> usize {
        (self.active_osc_count as usize) + 1
    }

    /// Computes raw pending IRQ source flags (`irq_bits::TIMER1 | TIMER2 | WAVE | RAMP`).
    #[must_use]
    pub fn raw_irq_status(&self) -> u8 {
        let mut flags = self.timer_irq_pending & (irq_bits::TIMER1 | irq_bits::TIMER2);
        let limit = self.active_voice_count();
        for voice in &self.voices[..limit] {
            if (voice.osc_conf & osc_conf::IRQ_PENDING) != 0 {
                flags |= irq_bits::WAVE;
            }
            if (voice.vctl & v_ctl::IRQ_PENDING) != 0 {
                flags |= irq_bits::RAMP;
            }
        }
        flags
    }

    /// Returns `true` if any enabled IRQ source is currently asserting the chip's IRQ output line.
    #[must_use]
    pub fn irq_pending(&self) -> bool {
        let raw = self.raw_irq_status();
        (raw & self.irq_enable) != 0
    }

    /// Reads one of the 4 host CPU I/O ports (`offset & 3`):
    /// - `0`: Interrupt status register (`bit 7 = master IRQ`, `bits 3..0 = ramp/wave/T2/T1`)
    /// - `1`: Selected indirect register index
    /// - `2`: Data low byte of selected indirect register
    /// - `3`: Data high byte of selected indirect register (or 8-bit register value)
    pub fn read(&mut self, offset: u8) -> u8 {
        match offset & 3 {
            0 => {
                let raw = self.raw_irq_status();
                let master = if (raw & self.irq_enable) != 0 { irq_bits::MASTER } else { 0 };
                master | raw
            }
            1 => self.reg_select,
            2 => (self.read_reg_u16(self.reg_select) & 0x00FF) as u8,
            3 => (self.read_reg_u16(self.reg_select) >> 8) as u8,
            _ => unreachable!(),
        }
    }

    /// Writes one of the 4 host CPU I/O ports (`offset & 3`):
    /// - `0`: Ignored (status register is read-only)
    /// - `1`: Select indirect register index (`0x00..=0x4F`)
    /// - `2`: Write low byte of selected 16-bit indirect register
    /// - `3`: Write high byte of selected 16-bit indirect register (or 8-bit register value)
    pub fn write(&mut self, offset: u8, data: u8) {
        match offset & 3 {
            0 => {}
            1 => self.reg_select = data,
            2 => self.write_reg_byte(self.reg_select, false, data),
            3 => self.write_reg_byte(self.reg_select, true, data),
            _ => unreachable!(),
        }
    }

    /// Convenience helper to select the active voice (`0..=31`, equivalent to writing `0x4F`).
    pub fn select_voice(&mut self, voice: u8) {
        self.active_osc = voice & 0x1F;
    }

    /// Reads a 16-bit indirect register directly (8-bit registers return their value in the
    /// high byte `bits 15..8`, matching Port 3 access).
    pub fn read_reg_u16(&mut self, reg: u8) -> u16 {
        let osc = usize::from(self.active_osc);
        match reg {
            reg::OSC_CONF => u16::from(self.voices[osc].osc_conf) << 8,
            reg::OSC_FC => self.voices[osc].osc_fc,
            reg::OSC_STRT_H => (self.voices[osc].start >> 16) as u16,
            reg::OSC_STRT_L => (((self.voices[osc].start >> 8) & 0xFF) as u16) << 8,
            reg::OSC_END_H => (self.voices[osc].end >> 16) as u16,
            reg::OSC_END_L => (((self.voices[osc].end >> 8) & 0xFF) as u16) << 8,
            reg::V_INCR => u16::from(self.voices[osc].vincr) << 8,
            reg::V_START => u16::from(self.voices[osc].vstart) << 8,
            reg::V_END => u16::from(self.voices[osc].vend) << 8,
            reg::VOL_ACC => self.voices[osc].vol_acc,
            reg::OSC_ACC_H => (self.voices[osc].acc >> 16) as u16,
            reg::OSC_ACC_L => (self.voices[osc].acc & 0xFFFF) as u16,
            reg::OSC_PAN => u16::from(self.voices[osc].pan) << 8,
            reg::V_CTL => u16::from(self.voices[osc].vctl) << 8,
            reg::ACTIVE_OSC => u16::from(self.active_osc_count) << 8,
            reg::IRQV => u16::from(self.poll_and_clear_voice_irq()) << 8,
            reg::OSC_CTL => u16::from(self.voices[osc].osc_ctl) << 8,
            reg::OSC_SADDR => u16::from(self.voices[osc].saddr) << 8,
            reg::TIMER1_PRESET => u16::from(self.timers[0].preset) << 8,
            reg::TIMER2_PRESET => u16::from(self.timers[1].preset) << 8,
            reg::TIMER1_PRESCALE => u16::from(self.timers[0].prescale) << 8,
            reg::TIMER2_PRESCALE => u16::from(self.timers[1].prescale) << 8,
            reg::IRQ_ENABLE => u16::from(self.irq_enable) << 8,
            reg::IRQ_STATUS => u16::from(self.raw_irq_status()) << 8,
            reg::OSC_SELECT => u16::from(self.active_osc) << 8,
            _ => 0,
        }
    }

    /// Writes a 16-bit value to an indirect register directly.
    ///
    /// For 8-bit registers, the high byte (`(value >> 8) as u8`) is written.
    pub fn write_reg_u16(&mut self, reg: u8, value: u16) {
        self.write_reg_byte(reg, false, (value & 0x00FF) as u8);
        self.write_reg_byte(reg, true, (value >> 8) as u8);
    }

    /// Writes an 8-bit value to an 8-bit indirect register directly (equivalent to writing Port 3).
    pub fn write_reg_u8(&mut self, reg: u8, value: u8) {
        self.write_reg_byte(reg, true, value);
    }

    /// Finds the lowest-indexed voice with a pending wave or volume ramp IRQ, clears those pending
    /// flags on that voice, and returns `(flags | voice_idx)` where bit 7 = wave IRQ, bit 6 = ramp
    /// IRQ, and bits 4..0 = voice index. Returns `0xFF` if no voice IRQ is pending.
    fn poll_and_clear_voice_irq(&mut self) -> u8 {
        let limit = self.active_voice_count();
        for (idx, voice) in self.voices[..limit].iter_mut().enumerate() {
            let wave = (voice.osc_conf & osc_conf::IRQ_PENDING) != 0;
            let ramp = (voice.vctl & v_ctl::IRQ_PENDING) != 0;
            if wave || ramp {
                voice.osc_conf &= !osc_conf::IRQ_PENDING;
                voice.vctl &= !v_ctl::IRQ_PENDING;
                let mut val = (idx as u8) & 0x1F;
                if wave {
                    val |= 0x80;
                }
                if ramp {
                    val |= 0x40;
                }
                self.last_irq_line = self.irq_pending();
                return val;
            }
        }
        0xFF
    }

    fn write_reg_byte(&mut self, reg: u8, high_byte: bool, data: u8) {
        let osc = usize::from(self.active_osc);
        match reg {
            reg::OSC_CONF if high_byte => {
                // Preserve IRQ pending bit unless explicitly cleared by bit 5 disabling IRQ.
                let pending = self.voices[osc].osc_conf & osc_conf::IRQ_PENDING;
                self.voices[osc].osc_conf = (data & !osc_conf::IRQ_PENDING)
                    | if (data & osc_conf::IRQ_ENABLE) != 0 { pending } else { 0 };
            }
            reg::OSC_FC => {
                let cur = self.voices[osc].osc_fc;
                self.voices[osc].osc_fc = if high_byte {
                    (cur & 0x00FF) | (u16::from(data) << 8)
                } else {
                    (cur & 0xFF00) | u16::from(data)
                };
            }
            reg::OSC_STRT_H => {
                let cur = self.voices[osc].start;
                self.voices[osc].start = if high_byte {
                    (cur & 0x00FF_FFFF) | (u32::from(data) << 24)
                } else {
                    (cur & 0xFF00_FFFF) | (u32::from(data) << 16)
                };
            }
            reg::OSC_STRT_L if high_byte => {
                let cur = self.voices[osc].start;
                self.voices[osc].start = (cur & 0xFFFF_00FF) | (u32::from(data) << 8);
            }
            reg::OSC_END_H => {
                let cur = self.voices[osc].end;
                self.voices[osc].end = if high_byte {
                    (cur & 0x00FF_FFFF) | (u32::from(data) << 24)
                } else {
                    (cur & 0xFF00_FFFF) | (u32::from(data) << 16)
                };
            }
            reg::OSC_END_L if high_byte => {
                let cur = self.voices[osc].end;
                self.voices[osc].end = (cur & 0xFFFF_00FF) | (u32::from(data) << 8);
            }
            reg::V_INCR if high_byte => {
                self.voices[osc].vincr = data;
                self.voices[osc].vol_prescale_cnt = 0;
            }
            reg::V_START if high_byte => {
                self.voices[osc].vstart = data;
            }
            reg::V_END if high_byte => {
                self.voices[osc].vend = data;
            }
            reg::VOL_ACC => {
                let cur = self.voices[osc].vol_acc;
                self.voices[osc].vol_acc = if high_byte {
                    (cur & 0x00FF) | (u16::from(data) << 8)
                } else {
                    (cur & 0xFF00) | u16::from(data)
                };
            }
            reg::OSC_ACC_H => {
                let cur = self.voices[osc].acc;
                self.voices[osc].acc = if high_byte {
                    (cur & 0x00FF_FFFF) | (u32::from(data) << 24)
                } else {
                    (cur & 0xFF00_FFFF) | (u32::from(data) << 16)
                };
            }
            reg::OSC_ACC_L => {
                let cur = self.voices[osc].acc;
                self.voices[osc].acc = if high_byte {
                    (cur & 0xFFFF_00FF) | (u32::from(data) << 8)
                } else {
                    (cur & 0xFFFF_FF00) | u32::from(data)
                };
            }
            reg::OSC_PAN if high_byte => {
                self.voices[osc].pan = data;
            }
            reg::V_CTL if high_byte => {
                let pending = self.voices[osc].vctl & v_ctl::IRQ_PENDING;
                self.voices[osc].vctl = (data & !v_ctl::IRQ_PENDING)
                    | if (data & v_ctl::IRQ_ENABLE) != 0 { pending } else { 0 };
                if (data & v_ctl::STOPPED) == 0 {
                    self.voices[osc].vctl &= !v_ctl::DONE;
                }
            }
            reg::ACTIVE_OSC if high_byte => {
                self.active_osc_count = data & 0x1F;
            }
            reg::OSC_CTL if high_byte => {
                self.voices[osc].osc_ctl = data & 0x03;
                if (data & osc_ctl::STOPPED) == 0 {
                    self.voices[osc].osc_ctl &= !osc_ctl::DONE;
                }
            }
            reg::OSC_SADDR if high_byte => {
                self.voices[osc].saddr = data;
            }
            reg::TIMER1_PRESET if high_byte => {
                self.timers[0].write_preset(data);
                self.timer_irq_pending &= !irq_bits::TIMER1;
            }
            reg::TIMER2_PRESET if high_byte => {
                self.timers[1].write_preset(data);
                self.timer_irq_pending &= !irq_bits::TIMER2;
            }
            reg::TIMER1_PRESCALE if high_byte => {
                self.timers[0].write_prescale(data);
            }
            reg::TIMER2_PRESCALE if high_byte => {
                self.timers[1].write_prescale(data);
            }
            reg::IRQ_ENABLE if high_byte => {
                self.irq_enable = data & 0x0F;
                if (data & irq_bits::TIMER1) == 0 {
                    self.timer_irq_pending &= !irq_bits::TIMER1;
                }
                if (data & irq_bits::TIMER2) == 0 {
                    self.timer_irq_pending &= !irq_bits::TIMER2;
                }
            }
            reg::IRQ_STATUS if high_byte => {
                self.timer_irq_pending &= !(data & (irq_bits::TIMER1 | irq_bits::TIMER2));
            }
            reg::OSC_SELECT if high_byte => {
                self.active_osc = data & 0x1F;
            }
            _ => {}
        }
        self.last_irq_line = self.irq_pending();
    }

    /// Advances all active oscillators and both programmable timers by one native sample
    /// (`1024` master clocks = `33,075 Hz` at `33.8688 MHz`), invoking `on_irq(asserted)`
    /// whenever the chip's IRQ line transitions state, and returns stereo `(left, right)` PCM.
    pub fn step_sample_stereo_with_irq<M, F>(&mut self, mem: &M, mut on_irq: F) -> (i16, i16)
    where
        M: Ics2115Memory + ?Sized,
        F: FnMut(bool),
    {
        if self.timers[0].step() {
            self.timer_irq_pending |= irq_bits::TIMER1;
        }
        if self.timers[1].step() {
            self.timer_irq_pending |= irq_bits::TIMER2;
        }

        let limit = self.active_voice_count();
        let mut mix_l = 0i32;
        let mut mix_r = 0i32;
        for voice in &mut self.voices[..limit] {
            let (l, r) = voice.step(mem);
            mix_l += l;
            mix_r += r;
        }

        let irq_now = self.irq_pending();
        if irq_now != self.last_irq_line {
            self.last_irq_line = irq_now;
            on_irq(irq_now);
        }

        // Shift by 2 for 32-voice polyphonic headroom (4 full-scale voices hit peak i16).
        let out_l = (mix_l >> 2).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let out_r = (mix_r >> 2).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        (out_l, out_r)
    }

    /// Advances all active oscillators and timers by one native sample and returns stereo
    /// `(left, right)` PCM samples in `i16`.
    pub fn step_sample_stereo<M: Ics2115Memory + ?Sized>(&mut self, mem: &M) -> (i16, i16) {
        self.step_sample_stereo_with_irq(mem, |_| {})
    }

    /// Advances all active oscillators and timers by one native sample and returns a mono downmix.
    pub fn step_sample<M: Ics2115Memory + ?Sized>(&mut self, mem: &M) -> i16 {
        let (l, r) = self.step_sample_stereo(mem);
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }

    /// Generates `out.len()` native stereo `(left, right)` samples into `out`.
    pub fn generate_stereo<M: Ics2115Memory + ?Sized>(&mut self, mem: &M, out: &mut [(i16, i16)]) {
        for slot in out.iter_mut() {
            *slot = self.step_sample_stereo(mem);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f64::consts::TAU;
    use forge_state::{StateIo, Stateful};

    fn make_sine_pcm16(len: usize, amplitude: f64) -> Vec<u8> {
        let mut rom = Vec::with_capacity(len * 2);
        for i in 0..len {
            let s = ((TAU * (i as f64) / (len as f64)).sin() * amplitude).round() as i16;
            rom.extend_from_slice(&s.to_le_bytes());
        }
        rom
    }

    fn make_sine_pcm8(len: usize, amplitude: f64) -> Vec<u8> {
        (0..len)
            .map(|i| ((TAU * (i as f64) / (len as f64)).sin() * amplitude).round() as i8 as u8)
            .collect()
    }

    fn measure_zero_crossing_hz(samples: &[i16], sample_rate: f64) -> f64 {
        let mut crossings = Vec::new();
        for i in 1..samples.len() {
            let prev = f64::from(samples[i - 1]);
            let cur = f64::from(samples[i]);
            if prev <= 0.0 && cur > 0.0 {
                let frac = -prev / (cur - prev);
                crossings.push((i - 1) as f64 + frac);
            }
        }
        assert!(crossings.len() >= 4, "not enough rising zero crossings: {}", crossings.len());
        let first = crossings[1];
        let last = *crossings.last().unwrap();
        let cycles = (crossings.len() - 2) as f64;
        sample_rate * cycles / (last - first)
    }

    fn write_voice_addr(chip: &mut Ics2115, hi_reg: u8, lo_reg: u8, sample_idx: u32) {
        let fixed = sample_idx << ACC_FRAC_BITS;
        chip.write_reg_u16(hi_reg, (fixed >> 16) as u16);
        if lo_reg == reg::OSC_ACC_L {
            chip.write_reg_u16(lo_reg, (fixed & 0xFFFF) as u16);
        } else {
            chip.write_reg_u8(lo_reg, ((fixed >> 8) & 0xFF) as u8);
        }
    }

    fn configure_looping_voice(
        chip: &mut Ics2115,
        voice: u8,
        conf: u8,
        fc: u16,
        start: u32,
        end: u32,
    ) {
        chip.select_voice(voice);
        chip.write_reg_u8(reg::OSC_SADDR, 0);
        write_voice_addr(chip, reg::OSC_STRT_H, reg::OSC_STRT_L, start);
        write_voice_addr(chip, reg::OSC_END_H, reg::OSC_END_L, end);
        write_voice_addr(chip, reg::OSC_ACC_H, reg::OSC_ACC_L, start);
        chip.write_reg_u16(reg::OSC_FC, fc);
        chip.write_reg_u16(reg::VOL_ACC, 0xFFF0);
        chip.write_reg_u8(reg::V_CTL, v_ctl::STOPPED);
        chip.write_reg_u8(reg::OSC_PAN, 0x80);
        chip.write_reg_u8(reg::OSC_CONF, conf);
        chip.write_reg_u8(reg::OSC_CTL, 0x00); // Start oscillator
    }

    #[test]
    fn exact_playback_pitch_hz_across_frequency_steps() {
        // 64-sample sine wave at native 33,075 Hz -> 1.0x pitch = 33,075 / 64 = 516.796875 Hz.
        let wave_len = 64usize;
        let rom = make_sine_pcm16(wave_len, 28_000.0);
        let base_hz = NATIVE_SAMPLE_RATE / (wave_len as f64);

        // Test 1.0x (0x0400), 2.0x (0x0800), 0.5x (0x0200), and fractional 1.5x (0x0600).
        for (fc, mult) in [(0x0400u16, 1.0f64), (0x0800, 2.0), (0x0200, 0.5), (0x0600, 1.5)] {
            let mut chip = Ics2115::new();
            configure_looping_voice(&mut chip, 0, osc_conf::LOOP, fc, 0, wave_len as u32);
            let samples: Vec<i16> = (0..4096).map(|_| chip.step_sample(&rom)).collect();
            let measured = measure_zero_crossing_hz(&samples, chip.sample_rate());
            let expected = base_hz * mult;
            let err_hz = (measured - expected).abs();
            assert!(
                err_hz < 1.0,
                "fc={fc:#06X}: expected {expected:.2} Hz, measured {measured:.2} Hz (err {err_hz:.3} Hz)"
            );
        }
    }

    #[test]
    fn ulaw_decode_matches_g711_standard() {
        // Exact G.711 boundaries.
        assert_eq!(decode_ulaw(0xFF), 0);
        assert_eq!(decode_ulaw(0x7F), 0);
        assert_eq!(decode_ulaw(0xFE), 8);
        assert_eq!(decode_ulaw(0x7E), -8);
        assert_eq!(decode_ulaw(0x80), 32_124);
        assert_eq!(decode_ulaw(0x00), -32_124);

        // Symmetry and strict monotonicity across all 128 positive/negative levels.
        let mut prev = -1i16;
        for mag in 0u8..=127 {
            let pos = decode_ulaw(0xFF - mag);
            let neg = decode_ulaw(0x7F - mag);
            assert_eq!(pos, -neg, "asymmetry at magnitude step {mag}");
            assert!(pos > prev, "non-monotonic u-law at step {mag}: {prev} -> {pos}");
            prev = pos;
        }
    }

    #[test]
    fn pcm8_and_ulaw_voice_playback_produce_expected_pitch() {
        let wave_len = 64usize;
        let rom8 = make_sine_pcm8(wave_len, 110.0);
        let expected_hz = NATIVE_SAMPLE_RATE / (wave_len as f64);

        let mut chip8 = Ics2115::new();
        configure_looping_voice(
            &mut chip8,
            1,
            osc_conf::PCM_8BIT | osc_conf::LOOP,
            0x0400,
            0,
            wave_len as u32,
        );
        let samples8: Vec<i16> = (0..2048).map(|_| chip8.step_sample(&rom8)).collect();
        let hz8 = measure_zero_crossing_hz(&samples8, chip8.sample_rate());
        assert!((hz8 - expected_hz).abs() < 1.0, "PCM8 pitch mismatch: {hz8} vs {expected_hz}");

        // Encode a 64-sample square-like u-law wave (+peak first half, -peak second half).
        let mut rom_ulaw = vec![0x80u8; wave_len];
        for b in &mut rom_ulaw[wave_len / 2..] {
            *b = 0x00;
        }
        let mut chip_u = Ics2115::new();
        configure_looping_voice(
            &mut chip_u,
            2,
            osc_conf::ULAW | osc_conf::LOOP,
            0x0400,
            0,
            wave_len as u32,
        );
        let samples_u: Vec<i16> = (0..2048).map(|_| chip_u.step_sample(&rom_ulaw)).collect();
        let hz_u = measure_zero_crossing_hz(&samples_u, chip_u.sample_rate());
        assert!((hz_u - expected_hz).abs() < 1.5, "u-law pitch mismatch: {hz_u} vs {expected_hz}");
        assert!(samples_u.iter().copied().max().unwrap() > 3000);
        assert!(samples_u.iter().copied().min().unwrap() < -3000);
    }

    #[test]
    fn forward_loop_and_bidirectional_ping_pong_exact_sequence() {
        // 8-sample linear ramp in 16-bit PCM: 1000, 2000, ..., 8000 (indices 0..=7).
        let mut rom = Vec::new();
        for i in 1i16..=8 {
            rom.extend_from_slice(&(i * 3000).to_le_bytes());
        }

        // Forward loop [0, 4) -> sample indices repeat 0, 1, 2, 3, 0, 1, 2, 3.
        let mut chip_fwd = Ics2115::new();
        configure_looping_voice(&mut chip_fwd, 0, osc_conf::LOOP, 0x0400, 0, 4);
        let fwd: Vec<i16> = (0..8).map(|_| chip_fwd.step_sample(&rom)).collect();
        assert_eq!(fwd[0..4], fwd[4..8], "forward loop did not wrap identically: {fwd:?}");
        assert!(fwd[0] < fwd[1] && fwd[1] < fwd[2] && fwd[2] < fwd[3]);

        // Bidirectional ping-pong loop [0, 4] -> climbs 0,1,2,3,4 then reverses 3,2,1,0,1...
        let mut chip_pp = Ics2115::new();
        configure_looping_voice(&mut chip_pp, 0, osc_conf::LOOP | osc_conf::BIDIR, 0x0400, 0, 4);
        let pp: Vec<i16> = (0..12).map(|_| chip_pp.step_sample(&rom)).collect();
        assert!(pp[0] < pp[1] && pp[1] < pp[2] && pp[2] < pp[3], "ascending leg failed: {pp:?}");
        assert!(pp[4] > pp[5] && pp[5] > pp[6] && pp[6] > pp[7], "descending leg failed: {pp:?}");
        assert!(pp[8] < pp[9] && pp[9] < pp[10], "second ascending leg failed: {pp:?}");
    }

    #[test]
    fn logarithmic_volume_table_and_ramp_rate_accuracy() {
        // Verify -6.02 dB (exact 0.5x amplitude) per 256-step exponent decrease.
        assert_eq!(volume_to_linear(0), 0);
        let full = f64::from(volume_to_linear(0x0FFF));
        let minus_6db = f64::from(volume_to_linear(0x0EFF));
        let minus_12db = f64::from(volume_to_linear(0x0DFF));
        assert!(((minus_6db / full) - 0.5).abs() < 1e-6);
        assert!(((minus_12db / full) - 0.25).abs() < 1e-6);

        // Verify hardware ramp rate: VStart=0x80 -> VEnd=0xC0 (delta = 0x4000 in VolAcc = 1024 in
        // top 12 bits). With step=16 (16 << 4 = 0x100 per ramp tick) and rate=1 (every 8 samples),
        // reaching 0xC000 takes 64 ramp ticks -> 1 + 63 * 8 = 505 samples (exact!).
        let rom = [0x00u8, 0x7F, 0x00, 0x7F, 0x00, 0x7F, 0x00, 0x7F];
        let mut chip = Ics2115::new();
        chip.select_voice(0);
        chip.write_reg_u8(reg::IRQ_ENABLE, irq_bits::RAMP);
        write_voice_addr(&mut chip, reg::OSC_STRT_H, reg::OSC_STRT_L, 0);
        write_voice_addr(&mut chip, reg::OSC_END_H, reg::OSC_END_L, 4);
        write_voice_addr(&mut chip, reg::OSC_ACC_H, reg::OSC_ACC_L, 0);
        chip.write_reg_u16(reg::OSC_FC, 0x0400);
        chip.write_reg_u8(reg::OSC_CONF, osc_conf::LOOP);
        chip.write_reg_u8(reg::V_START, 0x80);
        chip.write_reg_u8(reg::V_END, 0xC0);
        chip.write_reg_u16(reg::VOL_ACC, 0x8000);
        chip.write_reg_u8(reg::V_INCR, (1 << 6) | 16); // rate=1 (div 8), step=16
        chip.write_reg_u8(reg::V_CTL, v_ctl::IRQ_ENABLE); // running up, IRQ enabled
        chip.write_reg_u8(reg::OSC_CTL, 0x00);

        let mut irq_tick = None;
        for tick in 1..=600 {
            let _ = chip.step_sample_stereo(&rom);
            if chip.irq_pending() && irq_tick.is_none() {
                irq_tick = Some(tick);
            }
        }
        assert_eq!(irq_tick, Some(505), "volume ramp hit target on unexpected tick");
        assert_eq!(chip.read_reg_u16(reg::VOL_ACC), 0xC000);
        assert_ne!(chip.read_reg_u16(reg::V_CTL) >> 8 & u16::from(v_ctl::DONE), 0);

        // Reading IRQV reports voice 0 ramp IRQ (0x40 | 0) and clears it.
        let irqv = (chip.read_reg_u16(reg::IRQV) >> 8) as u8;
        assert_eq!(irqv, 0x40);
        assert!(!chip.irq_pending());
    }

    #[test]
    fn stereo_panning_left_center_right() {
        // Constant positive 16-bit PCM sample (+24000).
        let mut rom = Vec::new();
        for _ in 0..8 {
            rom.extend_from_slice(&24_000i16.to_le_bytes());
        }

        let mut chip = Ics2115::new();
        configure_looping_voice(&mut chip, 0, osc_conf::LOOP, 0x0400, 0, 8);

        chip.write_reg_u8(reg::OSC_PAN, 0x00);
        let (l_left, r_left) = chip.step_sample_stereo(&rom);
        assert!(l_left > 5000 && r_left == 0, "full left failed: ({l_left}, {r_left})");

        chip.write_reg_u8(reg::OSC_PAN, 0x80);
        let (l_mid, r_mid) = chip.step_sample_stereo(&rom);
        assert!(l_mid > 2500 && (l_mid - r_mid).abs() <= 30, "center failed: ({l_mid}, {r_mid})");

        chip.write_reg_u8(reg::OSC_PAN, 0xFF);
        let (l_right, r_right) = chip.step_sample_stereo(&rom);
        assert!(l_right == 0 && r_right > 5000, "full right failed: ({l_right}, {r_right})");
    }

    #[test]
    fn dual_programmable_timers_exact_irq_periods_and_callback() {
        let rom = [0u8; 16];
        let mut chip = Ics2115::new();

        // Program Timer 1 via host I/O ports: prescale = 4 (div 5), preset = 11 -> period = 55 samples.
        chip.write(1, reg::TIMER1_PRESCALE);
        chip.write(3, 4);
        chip.write(1, reg::TIMER1_PRESET);
        chip.write(3, 11);
        // Timer 2: prescale = 2 (div 3), preset = 10 -> period = 30 samples.
        chip.write(1, reg::TIMER2_PRESCALE);
        chip.write(3, 2);
        chip.write(1, reg::TIMER2_PRESET);
        chip.write(3, 10);
        chip.write(1, reg::IRQ_ENABLE);
        chip.write(3, irq_bits::TIMER1 | irq_bits::TIMER2);

        let mut t1_ticks = Vec::new();
        let mut t2_ticks = Vec::new();
        let mut cb_asserts = 0usize;

        for tick in 1..=165 {
            let _ = chip.step_sample_stereo_with_irq(&rom, |asserted| {
                if asserted {
                    cb_asserts += 1;
                }
            });
            let status = chip.read(0);
            if (status & irq_bits::TIMER1) != 0 {
                t1_ticks.push(tick);
                chip.write_reg_u8(reg::IRQ_STATUS, irq_bits::TIMER1);
            }
            if (status & irq_bits::TIMER2) != 0 {
                t2_ticks.push(tick);
                chip.write_reg_u8(reg::IRQ_STATUS, irq_bits::TIMER2);
            }
        }

        assert_eq!(t1_ticks, vec![55, 110, 165], "Timer 1 period mismatch");
        assert_eq!(t2_ticks, vec![30, 60, 90, 120, 150], "Timer 2 period mismatch");
        assert_eq!(cb_asserts, 8, "IRQ callback edge count mismatch");
    }

    #[test]
    fn oneshot_stop_triggers_wave_irq_and_halts_voice() {
        let rom = make_sine_pcm16(16, 20_000.0);
        let mut chip = Ics2115::new();
        chip.write_reg_u8(reg::IRQ_ENABLE, irq_bits::WAVE);
        configure_looping_voice(&mut chip, 3, osc_conf::IRQ_ENABLE, 0x0400, 0, 8);

        let mut stopped_at = None;
        for tick in 1..=20 {
            let _ = chip.step_sample_stereo(&rom);
            if chip.irq_pending() && stopped_at.is_none() {
                stopped_at = Some(tick);
            }
        }
        assert_eq!(stopped_at, Some(8));
        assert_eq!(chip.step_sample_stereo(&rom), (0, 0));

        // Reading IRQV returns voice 3 with wave flag (0x80 | 3) and clears pending IRQ.
        let irqv = (chip.read_reg_u16(reg::IRQV) >> 8) as u8;
        assert_eq!(irqv, 0x83);
        assert!(!chip.irq_pending());
    }

    #[test]
    fn savestate_roundtrip_is_bit_exact() {
        let rom = make_sine_pcm16(64, 24_000.0);
        let mut chip = Ics2115::new();
        configure_looping_voice(&mut chip, 0, osc_conf::LOOP, 0x0580, 0, 64);
        configure_looping_voice(&mut chip, 5, osc_conf::LOOP | osc_conf::BIDIR, 0x0320, 0, 64);
        chip.write_reg_u8(reg::TIMER1_PRESCALE, 3);
        chip.write_reg_u8(reg::TIMER1_PRESET, 17);
        chip.write_reg_u8(reg::IRQ_ENABLE, irq_bits::TIMER1);

        // Advance mid-playback so accumulators, volume ramps, and timers are mid-cycle.
        for _ in 0..137 {
            let _ = chip.step_sample_stereo(&rom);
        }

        let mut save_io = StateIo::save();
        chip.state(&mut save_io);
        let bytes = save_io.into_bytes();

        let mut restored = Ics2115::new();
        let mut load_io = StateIo::load(bytes);
        restored.state(&mut load_io);
        assert!(load_io.failed().is_none(), "savestate load failed: {:?}", load_io.failed());

        for i in 0..512 {
            assert_eq!(
                chip.step_sample_stereo(&rom),
                restored.step_sample_stereo(&rom),
                "sample divergence at step {i}"
            );
            assert_eq!(chip.raw_irq_status(), restored.raw_irq_status());
        }
    }
}
