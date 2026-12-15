//! Yamaha YMZ280B (PCMD8) 8-channel ADPCM / PCM digital audio synthesizer.
//!
//! Features:
//! - 8 independent playback channels supporting 4-bit Yamaha ADPCM, 8-bit signed linear PCM, and
//!   16-bit big-endian signed linear PCM from external 24-bit ROM/RAM via [`Ymz280bMemory`];
//! - 16-bit fractional pitch interpolation (`$00/$01` frequency step registers);
//! - 24-bit Start, Loop-Start, Loop-End, and End addresses per channel (`$20..$7F`);
//! - Per-channel 8-bit linear volume (`$02`) and 4-bit stereo panning (`$03`);
//! - Per-channel IRQ mask (`$FE`), master key-on / IRQ / memory control (`$FF`), and clear-on-read
//!   end-of-sample status readback;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`Y280` v1).
//!
//! Sources (facts only): Yamaha *YMZ280B PCMD8 8-Channel ADPCM/PCM Sound Generator Datasheet*.

#![forbid(unsafe_code)]

mod state;

/// Standard YMZ280B master input clock in Hz (`16.9344 MHz`).
pub const YMZ280B_CLOCK_HZ: u32 = 16_934_400;

/// Master input clocks per native stereo output sample (`16,934,400 / 384 = 44,100 Hz`).
pub const CLOCKS_PER_SAMPLE: u32 = 384;

/// Native stereo output sample rate in Hz at the standard `16.9344 MHz` clock (`44,100 Hz`).
pub const NATIVE_SAMPLE_RATE: f64 = 16_934_400.0 / 384.0;

/// 24-bit external sample ROM/RAM address mask (`16 MiB` addressable space).
pub const ROM_ADDR_MASK: u32 = 0x00FF_FFFF;

/// Yamaha YMZ280B 4-bit ADPCM step-size scale factors over `256` (`256` = 1.0x).
const ADPCM_STEP_SCALE: [i32; 8] = [230, 230, 230, 230, 307, 409, 512, 614];

/// External 24-bit sample ROM/RAM interface for [`Ymz280b`].
///
/// Implemented automatically for slices (`[u8]`), fixed arrays (`[u8; N]`), `Vec<u8>`, and
/// references, or implement directly for bank-switched sample memory.
pub trait Ymz280bMemory {
    /// Reads one byte from 24-bit address `addr` (`0x00_0000..=0xFF_FFFF`).
    fn read_byte(&self, addr: u32) -> u8;
}

impl Ymz280bMemory for [u8] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        if self.is_empty() {
            return 0;
        }
        let a = (addr & ROM_ADDR_MASK) as usize;
        self[if a < self.len() { a } else { a % self.len() }]
    }
}

impl<const N: usize> Ymz280bMemory for [u8; N] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl Ymz280bMemory for Vec<u8> {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl<T: Ymz280bMemory + ?Sized> Ymz280bMemory for &T {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        (**self).read_byte(addr)
    }
}

/// Sample encoding format selected per channel via `$01 + ch*4` bits 6..5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SampleMode {
    /// Mode `0`: disabled / silent.
    Off = 0,
    /// Mode `1`: 4-bit Yamaha ADPCM (high nibble first).
    Adpcm4 = 1,
    /// Mode `2`: 8-bit signed linear PCM.
    Pcm8 = 2,
    /// Mode `3`: 16-bit big-endian signed linear PCM.
    Pcm16 = 3,
}

impl SampleMode {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::Adpcm4),
            2 => Some(Self::Pcm8),
            3 => Some(Self::Pcm16),
            _ => None,
        }
    }
}

/// Decodes a single 4-bit Yamaha YMZ280B ADPCM nibble, updating `signal` (`-32768..=32767`)
/// and `step_size` (`127..=24576`) in place, and returns the updated 16-bit signed sample.
#[inline(always)]
pub fn decode_adpcm_nibble(nibble: u8, signal: &mut i32, step_size: &mut i32) -> i32 {
    let mag = i32::from(nibble & 7);
    let mut delta = ((2 * mag + 1) * *step_size) >> 3;
    if nibble & 8 != 0 {
        delta = -delta;
    }
    *signal = (*signal + delta).clamp(-32768, 32767);
    *step_size = ((*step_size * ADPCM_STEP_SCALE[mag as usize]) >> 8).clamp(127, 24576);
    *signal
}

/// Computes `(left_gain, right_gain)` (`0..=15`) from the 4-bit YMZ280B pan register (`0..=15`).
///
/// - `0`: full left `(15, 0)`
/// - `8`: center `(15, 15)`
/// - `15`: full right `(0, 15)`
#[must_use]
#[inline(always)]
pub const fn pan_gains(pan: u8) -> (i32, i32) {
    let p = (pan & 0x0F) as i32;
    if p <= 7 {
        (15, p * 2)
    } else if p == 8 {
        (15, 15)
    } else {
        ((15 - p) * 2, 15)
    }
}

/// State of a single YMZ280B playback channel (`0..=7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ymz280bChannel {
    /// 9-bit frequency/pitch register (`$00` bits 7..0, `$01` bit 0).
    pub fn_reg: u16,
    /// Key-on latch (`$01` bit 7).
    pub key_on: bool,
    /// Active sample decoding mode (`$01` bits 6..5).
    pub mode: SampleMode,
    /// Loop enable (`$01` bit 4).
    pub loop_enable: bool,
    /// Linear output volume (`$02`, `0..=255`).
    pub volume: u8,
    /// 4-bit stereo pan (`$03` bits 3..0; `0` = left, `8` = center, `15` = right).
    pub pan: u8,
    /// 24-bit playback start address (`$20/$40/$60`).
    pub start_addr: u32,
    /// 24-bit loop start address (`$21/$41/$61`).
    pub loop_start: u32,
    /// 24-bit loop end address (`$22/$42/$62`).
    pub loop_end: u32,
    /// 24-bit playback end address (`$23/$43/$63`).
    pub end_addr: u32,
    /// True while the voice is actively decoding audio.
    pub playing: bool,
    /// Current 24-bit byte cursor in external sample ROM/RAM.
    pub cur_addr: u32,
    /// False when decoding the high nibble of `cur_addr` in ADPCM mode, true for low nibble.
    pub low_nibble: bool,
    /// 16-bit fractional interpolation phase (`0..0x1_0000`).
    pub phase: u32,
    /// Current 16-bit ADPCM predictor (`-32768..=32767`).
    pub signal: i32,
    /// Current ADPCM adaptive step size (`127..=24576`).
    pub step_size: i32,
    /// Previous decoded sample for linear interpolation.
    pub prev_sample: i32,
    /// Current decoded sample for linear interpolation.
    pub cur_sample: i32,
    /// Saved ADPCM predictor captured when playback crosses `loop_start`.
    pub loop_signal: i32,
    /// Saved ADPCM step size captured when playback crosses `loop_start`.
    pub loop_step: i32,
    /// True once ADPCM state at `loop_start` has been captured for clean looping.
    pub loop_state_saved: bool,
}

impl Default for Ymz280bChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Ymz280bChannel {
    /// Creates an idle, centered, silent channel.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            fn_reg: 0,
            key_on: false,
            mode: SampleMode::Off,
            loop_enable: false,
            volume: 0,
            pan: 8,
            start_addr: 0,
            loop_start: 0,
            loop_end: 0,
            end_addr: 0,
            playing: false,
            cur_addr: 0,
            low_nibble: false,
            phase: 0,
            signal: 0,
            step_size: 127,
            prev_sample: 0,
            cur_sample: 0,
            loop_signal: 0,
            loop_step: 127,
            loop_state_saved: false,
        }
    }

    fn start_voice(&mut self) {
        if self.mode == SampleMode::Off {
            self.playing = false;
            return;
        }
        self.playing = true;
        self.cur_addr = self.start_addr & ROM_ADDR_MASK;
        self.low_nibble = false;
        self.phase = 0;
        self.signal = 0;
        self.step_size = 127;
        self.prev_sample = 0;
        self.cur_sample = 0;
        self.loop_signal = 0;
        self.loop_step = 127;
        self.loop_state_saved = self.cur_addr == (self.loop_start & ROM_ADDR_MASK);
    }

    fn stop_voice(&mut self) {
        self.playing = false;
        self.prev_sample = 0;
        self.cur_sample = 0;
    }

    /// Computes the 16-bit fractional phase step per output sample (`0x1_0000` = 1 input sample).
    #[must_use]
    #[inline(always)]
    pub const fn phase_step(&self) -> u32 {
        match self.mode {
            SampleMode::Off => 0,
            SampleMode::Adpcm4 => ((self.fn_reg & 0xFF) as u32 + 1) << 8,
            SampleMode::Pcm8 | SampleMode::Pcm16 => ((self.fn_reg & 0x1FF) as u32 + 1) << 8,
        }
    }

    /// Fetches and decodes one source sample from `mem`. Returns `true` if the channel reached
    /// `end_addr` and finished playback.
    fn decode_next<M: Ymz280bMemory + ?Sized>(&mut self, mem: &M) -> bool {
        if self.loop_enable && !self.loop_state_saved && self.cur_addr >= self.loop_start {
            self.loop_signal = self.signal;
            self.loop_step = self.step_size;
            self.loop_state_saved = true;
        }

        let sample = match self.mode {
            SampleMode::Off => {
                self.playing = false;
                return false;
            }
            SampleMode::Adpcm4 => {
                let byte = mem.read_byte(self.cur_addr);
                let nibble = if self.low_nibble { byte & 0x0F } else { byte >> 4 };
                let s = decode_adpcm_nibble(nibble, &mut self.signal, &mut self.step_size);
                if self.low_nibble {
                    self.low_nibble = false;
                    self.cur_addr = (self.cur_addr + 1) & ROM_ADDR_MASK;
                } else {
                    self.low_nibble = true;
                }
                s
            }
            SampleMode::Pcm8 => {
                let byte = mem.read_byte(self.cur_addr);
                self.cur_addr = (self.cur_addr + 1) & ROM_ADDR_MASK;
                i32::from(byte as i8) << 8
            }
            SampleMode::Pcm16 => {
                let hi = mem.read_byte(self.cur_addr);
                let lo = mem.read_byte((self.cur_addr + 1) & ROM_ADDR_MASK);
                self.cur_addr = (self.cur_addr + 2) & ROM_ADDR_MASK;
                i32::from(i16::from_be_bytes([hi, lo]))
            }
        };

        self.prev_sample = self.cur_sample;
        self.cur_sample = sample;

        // Check loop wrap (only on full-byte boundaries for ADPCM).
        if self.loop_enable
            && !self.low_nibble
            && self.loop_end > self.loop_start
            && self.cur_addr >= self.loop_end
        {
            self.cur_addr = self.loop_start & ROM_ADDR_MASK;
            self.low_nibble = false;
            if self.mode == SampleMode::Adpcm4 {
                self.signal = self.loop_signal;
                self.step_size = self.loop_step;
            }
            return false;
        }

        // Check end-of-sample termination.
        if !self.low_nibble && self.cur_addr >= self.end_addr {
            self.playing = false;
            return true;
        }
        false
    }

    /// Advances the channel by one native output sample, returning `(left, right, reached_eos)`.
    fn step<M: Ymz280bMemory + ?Sized>(&mut self, mem: &M) -> (i32, i32, bool) {
        if !self.playing {
            return (0, 0, false);
        }
        let step = self.phase_step();
        if step == 0 {
            return (0, 0, false);
        }

        let mut eos = false;
        self.phase += step;
        while self.phase >= 0x1_0000 {
            self.phase -= 0x1_0000;
            if self.decode_next(mem) {
                eos = true;
                break;
            }
        }

        let diff = i64::from(self.cur_sample) - i64::from(self.prev_sample);
        let interp = self.prev_sample + ((diff * i64::from(self.phase)) >> 16) as i32;
        let vol_scaled = (interp * i32::from(self.volume)) >> 8;
        let (gl, gr) = pan_gains(self.pan);
        let l = (vol_scaled * gl) >> 5;
        let r = (vol_scaled * gr) >> 5;
        (l, r, eos)
    }
}

/// Yamaha YMZ280B (PCMD8) 8-channel digital sound chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ymz280b {
    /// Latched register address (written to Port 0).
    pub addr: u8,
    /// Latched end-of-sample status flags (bit `ch` = channel `ch` finished playback).
    pub status: u8,
    /// Per-channel IRQ enable mask (`$FE`: bit `ch` = 1 enables IRQ for channel `ch`).
    pub irq_mask: u8,
    /// Master key-on enable (`$FF` bit 7).
    pub key_on_enable: bool,
    /// Master IRQ enable (`$FF` bit 6).
    pub irq_enable: bool,
    /// External memory CPU read/write enable (`$FF` bit 4).
    pub mem_enable: bool,
    /// 24-bit external memory utility address (`$84` high, `$85` mid, `$86` low).
    pub mem_addr: u32,
    /// Eight independent ADPCM/PCM channels.
    pub channels: [Ymz280bChannel; 8],
}

impl Default for Ymz280b {
    fn default() -> Self {
        Self::new()
    }
}

impl Ymz280b {
    /// Creates a freshly reset Yamaha YMZ280B.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            addr: 0,
            status: 0,
            irq_mask: 0,
            key_on_enable: false,
            irq_enable: false,
            mem_enable: false,
            mem_addr: 0,
            channels: [
                Ymz280bChannel::new(),
                Ymz280bChannel::new(),
                Ymz280bChannel::new(),
                Ymz280bChannel::new(),
                Ymz280bChannel::new(),
                Ymz280bChannel::new(),
                Ymz280bChannel::new(),
                Ymz280bChannel::new(),
            ],
        }
    }

    /// Resets all registers, status flags, and channels to power-on defaults.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Returns `true` if `/IRQ` is currently asserted (`irq_enable && (status & irq_mask) != 0`).
    #[must_use]
    #[inline(always)]
    pub const fn irq(&self) -> bool {
        self.irq_enable && (self.status & self.irq_mask) != 0
    }

    /// Peeks the end-of-sample status flags without clearing them.
    #[must_use]
    #[inline(always)]
    pub const fn peek_status(&self) -> u8 {
        self.status
    }

    /// Reads the end-of-sample status register (`A0 = 1`) and clears all status flags.
    #[must_use]
    pub fn read_status(&mut self) -> u8 {
        let s = self.status;
        self.status = 0;
        s
    }

    /// Reads the 2-port CPU interface using `mem` for external memory reads:
    /// - `port & 1 == 0`: reads external memory byte at `mem_addr` (auto-incrementing) when
    ///   `mem_enable` (`$FF` bit 4) is set, otherwise `0xFF`;
    /// - `port & 1 == 1`: reads and clears the end-of-sample status register.
    pub fn read_port<M: Ymz280bMemory + ?Sized>(&mut self, port: u8, mem: &M) -> u8 {
        if port & 1 == 0 {
            if self.mem_enable {
                let b = mem.read_byte(self.mem_addr);
                self.mem_addr = (self.mem_addr + 1) & ROM_ADDR_MASK;
                b
            } else {
                0xFF
            }
        } else {
            self.read_status()
        }
    }

    /// Writes the 2-port CPU interface (`port & 1 == 0` address latch, `port & 1 == 1` data).
    pub fn write_port(&mut self, port: u8, val: u8) {
        if port & 1 == 0 {
            self.addr = val;
        } else {
            self.write_reg(self.addr, val);
        }
    }

    /// Directly writes register `reg` with `val`.
    pub fn write_reg(&mut self, reg: u8, val: u8) {
        match reg {
            0x00..=0x1F => {
                let ch_idx = usize::from(reg >> 2);
                let sub = reg & 3;
                let key_on_en = self.key_on_enable;
                let ch = &mut self.channels[ch_idx];
                match sub {
                    0 => {
                        ch.fn_reg = (ch.fn_reg & 0x100) | u16::from(val);
                    }
                    1 => {
                        let new_key_on = (val & 0x80) != 0;
                        ch.mode = SampleMode::from_u8((val >> 5) & 3).unwrap_or(SampleMode::Off);
                        ch.loop_enable = (val & 0x10) != 0;
                        ch.fn_reg = (ch.fn_reg & 0x0FF) | (u16::from(val & 1) << 8);
                        if new_key_on && !ch.key_on {
                            ch.key_on = true;
                            if key_on_en {
                                ch.start_voice();
                            }
                        } else if !new_key_on && ch.key_on {
                            ch.key_on = false;
                            ch.stop_voice();
                        }
                    }
                    2 => ch.volume = val,
                    3 => ch.pan = val & 0x0F,
                    _ => unreachable!(),
                }
            }
            0x20..=0x7F => {
                let bank = (reg - 0x20) >> 5; // 0 = high, 1 = mid, 2 = low
                let offset = (reg - 0x20) & 0x1F;
                let ch_idx = usize::from(offset >> 2);
                let field = offset & 3; // 0 = start, 1 = loop_start, 2 = loop_end, 3 = end
                let ch = &mut self.channels[ch_idx];
                let target = match field {
                    0 => &mut ch.start_addr,
                    1 => &mut ch.loop_start,
                    2 => &mut ch.loop_end,
                    3 => &mut ch.end_addr,
                    _ => unreachable!(),
                };
                match bank {
                    0 => *target = (*target & 0x0000_FFFF) | (u32::from(val) << 16),
                    1 => *target = (*target & 0x00FF_00FF) | (u32::from(val) << 8),
                    2 => *target = (*target & 0x00FF_FF00) | u32::from(val),
                    _ => unreachable!(),
                }
            }
            0x84 => self.mem_addr = (self.mem_addr & 0x0000_FFFF) | (u32::from(val) << 16),
            0x85 => self.mem_addr = (self.mem_addr & 0x00FF_00FF) | (u32::from(val) << 8),
            0x86 => self.mem_addr = (self.mem_addr & 0x00FF_FF00) | u32::from(val),
            0xFE => {
                self.irq_mask = val;
            }
            0xFF => {
                let prev_kon = self.key_on_enable;
                self.key_on_enable = (val & 0x80) != 0;
                self.irq_enable = (val & 0x40) != 0;
                self.mem_enable = (val & 0x10) != 0;
                if !self.key_on_enable {
                    for ch in &mut self.channels {
                        ch.stop_voice();
                    }
                } else if !prev_kon {
                    for ch in &mut self.channels {
                        if ch.key_on && !ch.playing {
                            ch.start_voice();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Advances all 8 channels by one native sample (`384` master clocks = 44.1 kHz at 16.9344 MHz)
    /// reading sample data from `mem`, and returns stereo `(left, right)` PCM samples in `i16`.
    pub fn step_sample_stereo<M: Ymz280bMemory + ?Sized>(&mut self, mem: &M) -> (i16, i16) {
        if !self.key_on_enable {
            return (0, 0);
        }
        let mut mix_l = 0i32;
        let mut mix_r = 0i32;
        for (i, ch) in self.channels.iter_mut().enumerate() {
            let (l, r, eos) = ch.step(mem);
            if eos {
                self.status |= 1 << i;
            }
            mix_l += l;
            mix_r += r;
        }
        (mix_l.clamp(-32768, 32767) as i16, mix_r.clamp(-32768, 32767) as i16)
    }

    /// Advances all 8 channels by one native sample and returns a mono downmix.
    pub fn step_sample<M: Ymz280bMemory + ?Sized>(&mut self, mem: &M) -> i16 {
        let (l, r) = self.step_sample_stereo(mem);
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    fn write_addr(chip: &mut Ymz280b, ch: u8, field: u8, addr: u32) {
        let base = ch * 4 + field;
        chip.write_reg(0x20 + base, ((addr >> 16) & 0xFF) as u8);
        chip.write_reg(0x40 + base, ((addr >> 8) & 0xFF) as u8);
        chip.write_reg(0x60 + base, (addr & 0xFF) as u8);
    }

    #[test]
    fn four_bit_adpcm_playback_and_eos_irq_status_work() {
        let mut rom = [0u8; 64];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = if i & 1 == 0 { 0x65 } else { 0xE3 };
        }
        let mut chip = Ymz280b::new();
        chip.write_reg(0xFE, 0x01); // Unmask ch 0 IRQ
        chip.write_reg(0xFF, 0xC0); // Master KON + IRQ enable

        write_addr(&mut chip, 0, 0, 0x00_0000); // start
        write_addr(&mut chip, 0, 3, 0x00_0020); // end = 32 bytes (64 nibbles)
        chip.write_reg(0x00, 0xFF); // FN = 255 -> 1.0x native rate
        chip.write_reg(0x02, 0xFF); // Full volume
        chip.write_reg(0x03, 0x08); // Center pan
        chip.write_reg(0x01, 0xA0); // KON=1, Mode=01 (ADPCM), Loop=0

        let mut peak = 0i32;
        for _ in 0..80 {
            let (l, r) = chip.step_sample_stereo(&rom);
            assert_eq!(l, r);
            peak = peak.max(i32::from(l).abs());
        }
        assert!(peak > 500, "ADPCM playback should produce audible output, peak={peak}");
        assert!(!chip.channels[0].playing);
        assert!(chip.irq(), "IRQ should assert on ch 0 EOS");
        assert_eq!(chip.peek_status(), 0x01);

        // Reading status via port 1 returns 0x01 and clears the flag + IRQ.
        assert_eq!(chip.read_port(1, &rom), 0x01);
        assert!(!chip.irq());
        assert_eq!(chip.peek_status(), 0x00);
    }

    #[test]
    fn pcm8_and_pcm16_playback_and_pitch_interpolation_work() {
        // 8-bit signed PCM ramp (0 -> 93).
        let mut rom = vec![0u8; 128];
        for (i, slot) in rom.iter_mut().take(32).enumerate() {
            *slot = (i as u8) * 3;
        }
        // 16-bit big-endian signed PCM at offset 0x40 (16 samples = 32 bytes).
        for i in 0..16 {
            let val: i16 = if i % 2 == 0 { 16000 } else { -16000 };
            let bytes = val.to_be_bytes();
            rom[0x40 + i * 2] = bytes[0];
            rom[0x40 + i * 2 + 1] = bytes[1];
        }

        // Test 8-bit PCM at half rate (FN = 127 -> 0.5x) to exercise linear interpolation.
        let mut chip = Ymz280b::new();
        chip.write_reg(0xFF, 0x80); // Master KON enable
        write_addr(&mut chip, 1, 0, 0x00_0000);
        write_addr(&mut chip, 1, 3, 0x00_0020);
        chip.write_reg(0x04, 0x7F); // Ch 1 FN = 127 (0.5x speed)
        chip.write_reg(0x06, 0xFF); // Volume
        chip.write_reg(0x07, 0x08); // Center
        chip.write_reg(0x05, 0xC0); // KON=1, Mode=10 (8-bit PCM)

        let mut samples_8 = Vec::new();
        for _ in 0..70 {
            samples_8.push(chip.step_sample(&rom));
        }
        let max_8 = samples_8.iter().copied().max().unwrap_or(0);
        assert!(max_8 > 4000, "8-bit PCM peak too low: {max_8}");
        assert!(!chip.channels[1].playing);
        assert_eq!(chip.read_status(), 0x02);

        // Test 16-bit big-endian PCM on Ch 2 at 1.0x rate (FN = 255).
        write_addr(&mut chip, 2, 0, 0x00_0040);
        write_addr(&mut chip, 2, 3, 0x00_0060);
        chip.write_reg(0x08, 0xFF); // Ch 2 FN = 255
        chip.write_reg(0x0A, 0xFF); // Volume
        chip.write_reg(0x0B, 0x08); // Center
        chip.write_reg(0x09, 0xE0); // KON=1, Mode=11 (16-bit PCM)

        let mut saw_pos = false;
        let mut saw_neg = false;
        for _ in 0..24 {
            let s = chip.step_sample(&rom);
            if s > 4000 {
                saw_pos = true;
            }
            if s < -4000 {
                saw_neg = true;
            }
        }
        assert!(saw_pos && saw_neg, "16-bit PCM should reproduce positive and negative peaks");
        assert!(!chip.channels[2].playing);
        assert_eq!(chip.read_status(), 0x04);
    }

    #[test]
    fn looping_wraps_cleanly_without_setting_eos_and_stereo_pan_routes() {
        let mut rom = [0u8; 32];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = if i % 2 == 0 { 100u8 } else { (-100i8) as u8 };
        }

        let mut chip = Ymz280b::new();
        chip.write_reg(0xFF, 0x80);
        write_addr(&mut chip, 3, 0, 0x00_0000); // start
        write_addr(&mut chip, 3, 1, 0x00_0004); // loop start
        write_addr(&mut chip, 3, 2, 0x00_000C); // loop end
        write_addr(&mut chip, 3, 3, 0x00_0020); // end
        chip.write_reg(0x0C, 0xFF); // Ch 3 FN = 255
        chip.write_reg(0x0E, 0xFF); // Volume
        chip.write_reg(0x0F, 0x00); // Full Left pan
        chip.write_reg(0x0D, 0xD0); // KON=1, Mode=10 (PCM8), Loop=1

        let mut peak_l = 0i32;
        let mut peak_r = 0i32;
        for _ in 0..100 {
            let (l, r) = chip.step_sample_stereo(&rom);
            peak_l = peak_l.max(i32::from(l).abs());
            peak_r = peak_r.max(i32::from(r).abs());
        }
        assert!(peak_l > 4000 && peak_r == 0, "Left pan failed: L={peak_l}, R={peak_r}");
        assert!(chip.channels[3].playing, "Looping channel must stay active");
        assert_eq!(chip.peek_status(), 0x00, "Looping channel must not trigger EOS");

        // Switch to Full Right pan (0x0F).
        chip.write_reg(0x0F, 0x0F);
        peak_l = 0;
        peak_r = 0;
        for _ in 0..40 {
            let (l, r) = chip.step_sample_stereo(&rom);
            peak_l = peak_l.max(i32::from(l).abs());
            peak_r = peak_r.max(i32::from(r).abs());
        }
        assert!(peak_l == 0 && peak_r > 4000, "Right pan failed: L={peak_l}, R={peak_r}");
    }

    #[test]
    fn custom_memory_trait_and_cpu_rom_readback_work() {
        struct RampRom;
        impl Ymz280bMemory for RampRom {
            fn read_byte(&self, addr: u32) -> u8 {
                (addr & 0x7F) as u8
            }
        }
        let rom = RampRom;
        let mut chip = Ymz280b::new();
        chip.write_port(0, 0xFF);
        chip.write_port(1, 0x90); // KON_EN + MEM_EN
        chip.write_reg(0x84, 0x00);
        chip.write_reg(0x85, 0x00);
        chip.write_reg(0x86, 0x10);
        assert_eq!(chip.read_port(0, &rom), 0x10);
        assert_eq!(chip.read_port(0, &rom), 0x11);
    }

    #[test]
    fn state_save_load_is_bit_exact_deterministic() {
        let mut rom = [0u8; 128];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = ((i as u8).wrapping_mul(37)) ^ 0x5A;
        }

        let mut chip = Ymz280b::new();
        chip.write_reg(0xFE, 0xFF);
        chip.write_reg(0xFF, 0xC0);

        // Ch 0: ADPCM looping.
        write_addr(&mut chip, 0, 0, 0x00_0000);
        write_addr(&mut chip, 0, 1, 0x00_0008);
        write_addr(&mut chip, 0, 2, 0x00_0030);
        write_addr(&mut chip, 0, 3, 0x00_0040);
        chip.write_reg(0x00, 0xC0);
        chip.write_reg(0x02, 0xE0);
        chip.write_reg(0x03, 0x04);
        chip.write_reg(0x01, 0xB0); // KON + ADPCM + Loop

        // Ch 5: 16-bit PCM one-shot.
        write_addr(&mut chip, 5, 0, 0x00_0040);
        write_addr(&mut chip, 5, 3, 0x00_0080);
        chip.write_reg(0x14, 0x90);
        chip.write_reg(0x16, 0xFF);
        chip.write_reg(0x17, 0x0C);
        chip.write_reg(0x15, 0xE0); // KON + PCM16

        for _ in 0..35 {
            chip.step_sample_stereo(&rom);
        }

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Ymz280b::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, chip);

        for i in 0..200 {
            assert_eq!(
                chip.step_sample_stereo(&rom),
                restored.step_sample_stereo(&rom),
                "sample {i}"
            );
            assert_eq!(chip.peek_status(), restored.peek_status(), "status {i}");
            assert_eq!(chip.irq(), restored.irq(), "irq {i}");
        }
        // Out-of-range channel fields in saved state are rejected.
        let mut bad = Ymz280b::new();
        bad.channels[0].pan = 99;
        let mut io = StateIo::save();
        bad.state(&mut io);
        let raw = io.into_bytes();
        let mut target = Ymz280b::new();
        let mut io = StateIo::load(raw);
        target.state(&mut io);
        assert!(io.failed().is_some());
    }

    #[test]
    fn state_layout_matches_v1() {
        let mut io = StateIo::probe();
        Ymz280b::new().state(&mut io);
        assert_eq!(io.shape_hash(), 5_584_774_143_039_156_923, "{}", io.shape());
    }

    #[test]
    fn pcm8_loop_pitch_matches_ymz280b_fn_formula_up_to_88_2khz() {
        // 100-byte single-cycle signed 8-bit sine wave at 0x0000..0x0064.
        // At 44,100 Hz native rate:
        // - FN=255 (1.0x = 44.1 kHz) -> 44,100 / 100 = 441.0 Hz
        // - FN=127 (0.5x = 22.05 kHz) -> 220.5 Hz
        // - FN=511 (2.0x = 88.2 kHz, 9-bit PCM FN) -> 882.0 Hz
        let mut rom = vec![0u8; 128];
        for (i, slot) in rom.iter_mut().take(100).enumerate() {
            let s = ((i as f64) * std::f64::consts::TAU / 100.0).sin();
            *slot = ((s * 100.0).round() as i8) as u8;
        }
        for &(fn_reg, expected_hz) in &[(127u16, 220.5f64), (255, 441.0), (511, 882.0)] {
            let mut chip = Ymz280b::new();
            chip.write_reg(0xFF, 0x80);
            write_addr(&mut chip, 0, 0, 0x00_0000);
            write_addr(&mut chip, 0, 1, 0x00_0000);
            write_addr(&mut chip, 0, 2, 100);
            write_addr(&mut chip, 0, 3, 120);
            chip.write_reg(0x00, (fn_reg & 0xFF) as u8);
            chip.write_reg(0x02, 0xFF);
            chip.write_reg(0x03, 0x08);
            chip.write_reg(0x01, 0xD0 | ((fn_reg >> 8) as u8 & 1)); // KON + PCM8 + Loop + FN[8]

            let samples: Vec<i16> = (0..4096).map(|_| chip.step_sample(&rom)).collect();
            let mut crossings = Vec::new();
            for i in 65..samples.len() {
                if samples[i - 1] <= 0 && samples[i] > 0 {
                    let frac = f64::from(-samples[i - 1])
                        / f64::from(i32::from(samples[i]) - i32::from(samples[i - 1]));
                    crossings.push((i - 1) as f64 + frac);
                }
            }
            assert!(crossings.len() >= 10);
            let measured = ((crossings.len() - 1) as f64) * NATIVE_SAMPLE_RATE
                / (crossings.last().unwrap() - crossings[0]);
            assert!(
                (measured - expected_hz).abs() / expected_hz < 0.01,
                "YMZ280B FN={fn_reg}: measured {measured:.2} Hz, expected {expected_hz:.2} Hz"
            );
        }
    }
}
