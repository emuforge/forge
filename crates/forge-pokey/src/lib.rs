//! The Atari POKEY (C012294): 4-channel polynomial audio, timer IRQs, hardware RNG, 8 analog
//! pot counters, and keyboard/keypad scanning.
//!
//! # Sample rate
//!
//! Produces mono 16-bit samples at one sample per [`AUDIO_DIVIDER`] (`57`) CPU cycles
//! (`1.7897725 MHz / 57 = 31,399.5 Hz` NTSC, `1.773447 MHz / 57 = 31,113.1 Hz` PAL), which
//! matches `forge-tia`'s exact `114` color-clock sample rate 1-to-1 for zero-resample mixing on
//! the Atari 7800.
#![forbid(unsafe_code)]

mod state;
#[cfg(test)]
mod tests;

/// CPU cycles per output audio sample (57 CPU cycles = 114 TIA color clocks ≈ 31.4 kHz NTSC).
pub const AUDIO_DIVIDER: u32 = 57;
/// Maximum mono audio samples buffered per frame.
pub const MAX_AUDIO_SAMPLES: usize = 1024;

/// 64 kHz base clock divider (`1.7897725 MHz / 28 = 63,920 Hz`).
const DIV_64K: u8 = 28;
/// 15 kHz base clock divider (`1.7897725 MHz / 114 = 15,699 Hz`).
const DIV_15K: u8 = 114;

/// One of POKEY's four audio/timer channels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Channel {
    /// `AUDF`: 8-bit frequency divider reload.
    audf: u8,
    /// `AUDC`: bits 7..5 distortion, bit 4 volume-only, bits 3..0 volume (`0..15`).
    audc: u8,
    /// Current countdown counter (`0..=255`; reloads to `audf` on underflow).
    counter: u8,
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
    /// 64 kHz prescaler counter (`0..28`).
    div64: u8,
    /// 15 kHz prescaler counter (`0..114`).
    div15: u8,
    /// 4-bit polynomial LFSR (period 15).
    poly4: u8,
    /// 5-bit polynomial LFSR (period 31).
    poly5: u8,
    /// 17-bit polynomial LFSR (also used as 9-bit when `AUDCTL.7` is set; feeds `RANDOM`).
    poly17: u32,

    // --- Analog pot ADC (`POT0..POT7`) ---
    /// External pot target values (`0..=228`) set by the console.
    pot_target: [u8; 8],
    /// Latched pot counter values (`POT0..POT7`).
    pot_latch: [u8; 8],
    /// Current pot scan counter (`0..=228`).
    pot_counter: u8,
    /// Scanline prescaler for normal pot scan (114 CPU cycles per step).
    pot_sub: u8,
    /// Active bitmask of pots still charging (`ALLPOT`, 1 = still charging, 0 = latched).
    allpot: u8,
    /// Whether a pot scan is currently running (started by `POTGO`).
    pot_scanning: bool,

    // --- Audio downsampling ---
    /// CPU cycle accumulator toward `AUDIO_DIVIDER`.
    sample_accum: u32,
    /// Sum of instantaneous sample levels over the current `AUDIO_DIVIDER` window.
    sample_sum: i32,
    /// Output mono PCM buffer for the current frame.
    audio_buf: Vec<i16>,
}

impl Default for Pokey {
    fn default() -> Self {
        Self::new()
    }
}

impl Pokey {
    /// Creates a POKEY at power on.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ch: std::array::from_fn(|_| Channel::default()),
            audctl: 0,
            irqen: 0,
            irqst: 0xFF,
            skctl: 0x03,
            skstat: 0xFF,
            kbcode: 0,
            div64: DIV_64K,
            div15: DIV_15K,
            poly4: 0x0F,
            poly5: 0x1F,
            poly17: 0x1FFFF,
            pot_target: [114; 8],
            pot_latch: [114; 8],
            pot_counter: 0,
            pot_sub: DIV_15K,
            allpot: 0,
            pot_scanning: false,
            sample_accum: 0,
            sample_sum: 0,
            audio_buf: Vec::with_capacity(MAX_AUDIO_SAMPLES),
        }
    }

    /// Resets POKEY registers and clears audio.
    pub fn reset(&mut self) {
        *self = Self::new();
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

    /// Reads a POKEY register (`address & 0x0F`).
    #[inline]
    #[must_use]
    pub fn read(&self, address: u16) -> u8 {
        match address & 0x0F {
            0x00..=0x07 => self.pot_latch[usize::from(address & 0x07)],
            0x08 => self.allpot,
            0x09 => self.kbcode,
            0x0A => {
                // RANDOM: upper 8 bits of 17-bit (or 9-bit) poly counter; reads $FF in init mode.
                if (self.skctl & 0x03) == 0 {
                    0xFF
                } else if (self.audctl & 0x80) != 0 {
                    ((self.poly17 >> 1) & 0xFF) as u8
                } else {
                    ((self.poly17 >> 9) & 0xFF) as u8
                }
            }
            0x0D => 0x00, // SERIN
            0x0E => self.irqst,
            0x0F => self.skstat,
            _ => 0xFF,
        }
    }

    /// Writes a POKEY register (`address & 0x0F`).
    #[inline]
    pub fn write(&mut self, address: u16, value: u8) {
        match address & 0x0F {
            0x00 => self.ch[0].audf = value,
            0x01 => self.ch[0].audc = value,
            0x02 => self.ch[1].audf = value,
            0x03 => self.ch[1].audc = value,
            0x04 => self.ch[2].audf = value,
            0x05 => self.ch[2].audc = value,
            0x06 => self.ch[3].audf = value,
            0x07 => self.ch[3].audc = value,
            0x08 => self.audctl = value,
            0x09 => {
                // STIMER: reload all 4 channel counters and reset outputs.
                for c in &mut self.ch {
                    c.counter = c.audf;
                    c.out = false;
                }
            }
            0x0A => {
                // SKREST: reset serial/keyboard status error bits (5..7).
                self.skstat |= 0xE0;
            }
            0x0B => {
                // POTGO: start analog pot counter scan.
                self.pot_counter = 0;
                self.pot_sub = DIV_15K;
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
                if (value & 0x03) == 0 {
                    // Init mode resets polynomials and stops pot scan.
                    self.pot_scanning = false;
                    self.allpot = 0;
                }
            }
            _ => {}
        }
    }

    /// Advances POKEY by `cycles` 1.79 MHz CPU cycles.
    pub fn tick(&mut self, cycles: u32) {
        let init_mode = (self.skctl & 0x03) == 0;
        let base_15k = (self.audctl & 0x01) != 0;
        let ch0_fast = (self.audctl & 0x40) != 0;
        let ch2_fast = (self.audctl & 0x20) != 0;
        let join01 = (self.audctl & 0x10) != 0;
        let join23 = (self.audctl & 0x08) != 0;
        let hp02 = (self.audctl & 0x04) != 0;
        let hp13 = (self.audctl & 0x02) != 0;
        let poly9_mode = (self.audctl & 0x80) != 0;
        let fast_pot = (self.skctl & 0x04) != 0;

        // Fast idle path: if all 4 channels are silent, no timer IRQs are enabled, and no pot
        // scan is running, advance RNG & audio buffer in bulk.
        let silent = self.ch.iter().all(|c| (c.audc & 0x0F) == 0);
        if silent && (self.irqen & 0x07) == 0 && !self.pot_scanning {
            if !init_mode {
                // Keep poly17 advancing for RANDOM reads.
                for _ in 0..cycles.min(256) {
                    self.step_polys(poly9_mode);
                }
            }
            self.sample_accum += cycles;
            while self.sample_accum >= AUDIO_DIVIDER {
                self.sample_accum -= AUDIO_DIVIDER;
                if self.audio_buf.len() < MAX_AUDIO_SAMPLES {
                    self.audio_buf.push(0);
                }
            }
            self.sample_sum = 0;
            return;
        }

        for _ in 0..cycles {
            // 1. Advance polynomials unless held in init mode.
            if !init_mode {
                self.step_polys(poly9_mode);
            }

            // 2. Base 64 kHz and 15 kHz clocks.
            self.div64 -= 1;
            let tick64 = if self.div64 == 0 {
                self.div64 = DIV_64K;
                true
            } else {
                false
            };
            self.div15 -= 1;
            let tick15 = if self.div15 == 0 {
                self.div15 = DIV_15K;
                true
            } else {
                false
            };
            let base_tick = if base_15k { tick15 } else { tick64 };

            // 3. Pot scanner.
            if self.pot_scanning && (fast_pot || tick15) {
                self.step_pots();
            }

            // 4. Channel 0 and Channel 1.
            let c0_clk = ch0_fast || base_tick;
            let mut c0_underflow = false;
            if c0_clk {
                if self.ch[0].counter == 0 {
                    c0_underflow = true;
                    if !join01 {
                        self.ch[0].counter = self.ch[0].audf;
                        self.update_channel_out(0);
                        if (self.irqen & 0x01) != 0 {
                            self.irqst &= !0x01;
                        }
                    } else {
                        self.ch[0].counter = 0xFF;
                    }
                } else {
                    self.ch[0].counter -= 1;
                }
            }

            let c1_clk = if join01 { c0_underflow } else { base_tick };
            if c1_clk {
                if self.ch[1].counter == 0 {
                    self.ch[1].counter = self.ch[1].audf;
                    if join01 {
                        self.ch[0].counter = self.ch[0].audf;
                    }
                    self.update_channel_out(1);
                    if (self.irqen & 0x02) != 0 {
                        self.irqst &= !0x02;
                    }
                } else {
                    self.ch[1].counter -= 1;
                }
            }

            // 5. Channel 2 and Channel 3.
            let c2_clk = ch2_fast || base_tick;
            let mut c2_underflow = false;
            if c2_clk {
                if self.ch[2].counter == 0 {
                    c2_underflow = true;
                    if !join23 {
                        self.ch[2].counter = self.ch[2].audf;
                        self.update_channel_out(2);
                        if hp02 {
                            self.ch[0].hp_latch = self.ch[0].out;
                        }
                    } else {
                        self.ch[2].counter = 0xFF;
                    }
                } else {
                    self.ch[2].counter -= 1;
                }
            }

            let c3_clk = if join23 { c2_underflow } else { base_tick };
            if c3_clk {
                if self.ch[3].counter == 0 {
                    self.ch[3].counter = self.ch[3].audf;
                    if join23 {
                        self.ch[2].counter = self.ch[2].audf;
                    }
                    self.update_channel_out(3);
                    if hp13 {
                        self.ch[1].hp_latch = self.ch[1].out;
                    }
                    if (self.irqen & 0x04) != 0 {
                        self.irqst &= !0x04;
                    }
                } else {
                    self.ch[3].counter -= 1;
                }
            }

            // 6. Mix instantaneous output into the 57-cycle boxcar filter.
            let mut total = 0i32;
            for idx in 0..4 {
                let audc = self.ch[idx].audc;
                let vol = i32::from(audc & 0x0F);
                if vol == 0 {
                    continue;
                }
                if (audc & 0x10) != 0 {
                    total += vol;
                } else {
                    let bit = match idx {
                        0 if hp02 => self.ch[0].out ^ self.ch[0].hp_latch,
                        1 if hp13 => self.ch[1].out ^ self.ch[1].hp_latch,
                        _ => self.ch[idx].out,
                    };
                    if bit {
                        total += vol;
                    }
                }
            }
            self.sample_sum += total;
            self.sample_accum += 1;
            if self.sample_accum >= AUDIO_DIVIDER {
                self.sample_accum = 0;
                // Max `total` across 4 channels is 60 (`4 * 15`); scale cleanly into i16.
                let avg = self.sample_sum / AUDIO_DIVIDER as i32;
                self.sample_sum = 0;
                if self.audio_buf.len() < MAX_AUDIO_SAMPLES {
                    self.audio_buf.push((avg * 360).clamp(-30000, 30000) as i16);
                }
            }
        }
    }

    #[inline(always)]
    fn step_polys(&mut self, poly9_mode: bool) {
        let fb4 = (self.poly4 & 1) ^ ((self.poly4 >> 1) & 1);
        self.poly4 = (self.poly4 >> 1) | (fb4 << 3);

        let fb5 = (self.poly5 & 1) ^ ((self.poly5 >> 2) & 1);
        self.poly5 = (self.poly5 >> 1) | (fb5 << 4);

        if poly9_mode {
            let fb9 = (self.poly17 & 1) ^ ((self.poly17 >> 5) & 1);
            self.poly17 = ((self.poly17 >> 1) & 0xFF) | (fb9 << 8);
            if self.poly17 == 0 {
                self.poly17 = 0x1FF;
            }
        } else {
            let fb17 = (self.poly17 & 1) ^ ((self.poly17 >> 5) & 1);
            self.poly17 = ((self.poly17 >> 1) & 0xFFFF) | (fb17 << 16);
            if self.poly17 == 0 {
                self.poly17 = 0x1FFFF;
            }
        }
    }

    #[inline(always)]
    fn update_channel_out(&mut self, idx: usize) {
        let audc = self.ch[idx].audc;
        if (audc & 0x10) != 0 {
            return;
        }
        let dist = audc >> 5;
        // Bit 2 of distortion (`dist & 4 == 0`) gates the clock with poly5.
        if (dist & 4) == 0 && (self.poly5 & 1) == 0 {
            return;
        }
        if (dist & 2) != 0 {
            // Pure square tone toggle (`dist = 2, 3, 6, 7`).
            self.ch[idx].out = !self.ch[idx].out;
        } else if (dist & 1) != 0 {
            // 4-bit poly (`dist = 1, 5`).
            self.ch[idx].out = (self.poly4 & 1) != 0;
        } else {
            // 17-bit / 9-bit poly (`dist = 0, 4`).
            self.ch[idx].out = (self.poly17 & 1) != 0;
        }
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
