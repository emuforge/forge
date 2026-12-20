//! OKI MSM6295 4-channel 4-bit ADPCM voice synthesizer.
//!
//! Features:
//! - 4 independent channels decoding 4-bit OKI/Dialogic ADPCM (high nibble first);
//! - 127-entry phrase address table (`0x00008..=0x003FF`) with 18-bit (`256 KiB`) ROM addressing;
//! - 9-level hardware volume attenuation (`0 dB` down to `-24 dB`);
//! - Pin 7 (`SS`) clock divider selection (`132` when high, `165` when low);
//! - Channel busy status bitmask (`read_status`, bits `3..0`);
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization.
//!
//! Sources (facts only): OKI Semiconductor *MSM6295 4-Channel Mixing ADPCM Voice Synthesis LSI
//! Datasheet*.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Master clocks per sample when Pin 7 (`SS`) is high (e.g. `1.056 MHz / 132 = 8.0 kHz`).
pub const DIVIDER_PIN7_HIGH: u32 = 132;

/// Master clocks per sample when Pin 7 (`SS`) is low (e.g. `1.056 MHz / 165 = 6.4 kHz`).
pub const DIVIDER_PIN7_LOW: u32 = 165;

/// 18-bit external voice ROM address mask (`256 KiB` addressable space).
pub const ROM_ADDR_MASK: u32 = 0x3_FFFF;

/// 49-entry OKI/Dialogic ADPCM step-size table (datasheet values `16..=1552`).
pub const STEP_SIZE: [i32; 49] = [
    16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
    143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552,
];

/// Step-index adjustment table indexed by the 3-bit magnitude of a 4-bit ADPCM nibble.
pub const INDEX_SHIFT: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// Hardware volume attenuation multipliers (fixed-point over `32`, `0..=8` active, `9..=15` silent).
///
/// Corresponds to the MSM6295 datasheet steps:
/// `0.0, -3.2, -6.0, -9.2, -12.0, -14.5, -18.0, -20.5, -24.0 dB`.
pub const VOLUME_TABLE: [i32; 16] = [32, 22, 16, 11, 8, 6, 4, 3, 2, 0, 0, 0, 0, 0, 0, 0];

/// Decodes a single 4-bit OKI/Dialogic ADPCM nibble, updating `signal` (`-2048..=2047`) and
/// `step_idx` (`0..=48`) in place, and returns the updated 12-bit signed sample.
#[inline]
pub fn decode_nibble(nibble: u8, signal: &mut i32, step_idx: &mut i32) -> i32 {
    let idx = (*step_idx).clamp(0, 48) as usize;
    let step = STEP_SIZE[idx];
    let mut diff = step >> 3;
    if nibble & 1 != 0 {
        diff += step >> 2;
    }
    if nibble & 2 != 0 {
        diff += step >> 1;
    }
    if nibble & 4 != 0 {
        diff += step;
    }
    if nibble & 8 != 0 {
        diff = -diff;
    }
    *signal = (*signal + diff).clamp(-2048, 2047);
    *step_idx = (*step_idx + INDEX_SHIFT[usize::from(nibble & 7)]).clamp(0, 48);
    *signal
}

/// Decodes the 18-bit `(start, stop)` byte addresses for phrase `phrase` (`1..=127`) from `rom`.
///
/// Returns `None` if `phrase == 0`, the phrase header lies outside `rom`, `stop == 0`, or
/// `start > stop`.
#[must_use]
pub fn lookup_phrase(rom: &[u8], phrase: u8) -> Option<(u32, u32)> {
    if phrase & 0x7F == 0 { None } else { phrase_at(rom, phrase) }
}

/// The addresses in header `phrase`, 0 included ([`Oki6295::set_phrase_zero`]).
fn phrase_at(rom: &[u8], phrase: u8) -> Option<(u32, u32)> {
    let phrase = phrase & 0x7F;
    let off = usize::from(phrase) * 8;
    let hdr = rom.get(off..off + 6)?;
    let start =
        ((u32::from(hdr[0]) << 16) | (u32::from(hdr[1]) << 8) | u32::from(hdr[2])) & ROM_ADDR_MASK;
    let stop =
        ((u32::from(hdr[3]) << 16) | (u32::from(hdr[4]) << 8) | u32::from(hdr[5])) & ROM_ADDR_MASK;
    if stop == 0 || start > stop || (start as usize) >= rom.len() {
        return None;
    }
    Some((start, stop))
}

/// State of one of the 4 MSM6295 ADPCM playback channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OkiChannel {
    /// True while actively playing a phrase.
    pub playing: bool,
    /// Current byte address in the 18-bit voice ROM space.
    pub cur_addr: u32,
    /// Inclusive end byte address of the active phrase.
    pub end_addr: u32,
    /// False when decoding the high nibble (bits 7..4), true for the low nibble (bits 3..0).
    pub low_nibble: bool,
    /// 12-bit signed ADPCM predictor (`-2048..=2047`).
    pub signal: i32,
    /// Quantizer step-size index (`0..=48`).
    pub step_idx: i32,
    /// Volume attenuation code (`0..=15`; `0` = max, `8` = -24 dB, `9..=15` = silent).
    pub volume: u8,
}

impl Default for OkiChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl OkiChannel {
    /// Creates an idle, silent channel.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            playing: false,
            cur_addr: 0,
            end_addr: 0,
            low_nibble: false,
            signal: 0,
            step_idx: 0,
            volume: 0,
        }
    }

    /// Starts playback from `start` through `end` (inclusive) at attenuation level `volume`.
    pub fn start(&mut self, start: u32, end: u32, volume: u8) {
        self.playing = true;
        self.cur_addr = start & ROM_ADDR_MASK;
        self.end_addr = end & ROM_ADDR_MASK;
        self.low_nibble = false;
        self.signal = 0;
        self.step_idx = 0;
        self.volume = volume & 0x0F;
    }

    /// Stops playback immediately.
    pub fn stop(&mut self) {
        self.playing = false;
        self.signal = 0;
        self.step_idx = 0;
    }

    /// Decodes one sample from `rom` and returns the volume-scaled 12-bit contribution
    /// (`-2048..=2047`).
    pub fn step(&mut self, rom: &[u8]) -> i32 {
        if !self.playing {
            return 0;
        }
        if rom.is_empty() {
            self.playing = false;
            return 0;
        }
        let addr = self.cur_addr as usize;
        let byte = if addr < rom.len() { rom[addr] } else { rom[addr % rom.len()] };
        let nibble = if self.low_nibble { byte & 0x0F } else { byte >> 4 };
        let sample = decode_nibble(nibble, &mut self.signal, &mut self.step_idx);
        let gain = VOLUME_TABLE[usize::from(self.volume & 0x0F)];
        let out = (sample * gain) >> 5;

        if self.low_nibble {
            self.low_nibble = false;
            if self.cur_addr >= self.end_addr {
                self.playing = false;
            } else {
                self.cur_addr = (self.cur_addr + 1) & ROM_ADDR_MASK;
            }
        } else {
            self.low_nibble = true;
        }
        out
    }
}

/// OKI MSM6295 4-channel ADPCM synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Oki6295 {
    /// Four independent ADPCM playback channels.
    pub channels: [OkiChannel; 4],
    /// Pending phrase number from the first byte of a 2-byte play command (`Some(1..=127)`).
    pub pending_phrase: Option<u8>,
    /// Pin 7 (`SS`) state: `true` = divider `132`, `false` = divider `165`.
    pub pin7_high: bool,
    /// Last mixed mono PCM output sample.
    pub last_sample: i16,
    /// [`Self::set_phrase_zero`]: wiring, not state.
    phrase_zero: bool,
}

impl Default for Oki6295 {
    fn default() -> Self {
        Self::new(true)
    }
}

impl Oki6295 {
    /// Creates a freshly reset MSM6295 with the given Pin 7 (`SS`) level
    /// (`true` -> divide by `132`, `false` -> divide by `165`).
    #[must_use]
    pub const fn new(pin7_high: bool) -> Self {
        Self {
            channels: [OkiChannel::new(), OkiChannel::new(), OkiChannel::new(), OkiChannel::new()],
            pending_phrase: None,
            pin7_high,
            last_sample: 0,
            phrase_zero: false,
        }
    }

    /// Whether phrase 0 plays the header at the ROM's start. The data sheet numbers phrases from 1,
    /// but some boards bank their music as phrase 0 of each bank. Off by default.
    pub fn set_phrase_zero(&mut self, on: bool) {
        self.phrase_zero = on;
    }

    /// Resets all channels and clears any pending 2-byte command while keeping Pin 7 state.
    pub fn reset(&mut self) {
        for ch in &mut self.channels {
            *ch = OkiChannel::new();
        }
        self.pending_phrase = None;
        self.last_sample = 0;
    }

    /// Sets Pin 7 (`SS`) sampling divider select (`true` = 132, `false` = 165).
    pub fn set_pin7(&mut self, high: bool) {
        self.pin7_high = high;
    }

    /// Returns the current Pin 7 (`SS`) level.
    #[must_use]
    pub const fn pin7(&self) -> bool {
        self.pin7_high
    }

    /// Returns the master clock divider per output sample (`132` or `165`).
    #[must_use]
    pub const fn clocks_per_sample(&self) -> u32 {
        if self.pin7_high { DIVIDER_PIN7_HIGH } else { DIVIDER_PIN7_LOW }
    }

    /// Reads the 4-channel busy status bitmask (`0xF0 | ch_mask`, `bit 0 = ch0 .. bit 3 = ch3`;
    /// upper nibble reads high on hardware, matching MAME `okim6295.cpp`, BSD-3-Clause,
    /// Mirko Buffoni & Aaron Giles).
    #[must_use]
    pub fn read_status(&self) -> u8 {
        let mut status = 0xF0u8;
        for (i, ch) in self.channels.iter().enumerate() {
            if ch.playing {
                status |= 1 << i;
            }
        }
        status
    }

    /// Returns the most recently generated mono output sample.
    #[must_use]
    pub const fn output(&self) -> i16 {
        self.last_sample
    }

    /// Writes a command byte to the MSM6295, reading phrase pointers from `rom` on the second
    /// byte of a play command.
    pub fn write(&mut self, data: u8, rom: &[u8]) {
        if let Some(phrase) = self.pending_phrase.take() {
            // Second byte of play command: bits 7..4 = channel mask (ch3..ch0), bits 3..0 = vol.
            let vol = data & 0x0F;
            let known = if self.phrase_zero { phrase_at } else { lookup_phrase };
            if let Some((start, stop)) = known(rom, phrase) {
                for (i, ch) in self.channels.iter_mut().enumerate() {
                    if (data & (0x10 << i)) != 0 && !ch.playing {
                        ch.start(start, stop, vol);
                    }
                }
            }
        } else if (data & 0x80) != 0 {
            // First byte of play command: bits 6..0 = phrase number (1..=127).
            self.pending_phrase = Some(data & 0x7F);
        } else {
            // Stop command: bits 6..3 = channel mask (ch3..ch0).
            for (i, ch) in self.channels.iter_mut().enumerate() {
                if (data & (0x08 << i)) != 0 {
                    ch.stop();
                }
            }
        }
    }

    /// Advances all 4 channels by one sample period and returns the mixed mono `i16` sample.
    pub fn step_sample(&mut self, rom: &[u8]) -> i16 {
        let mut mix: i32 = 0;
        for ch in &mut self.channels {
            mix += ch.step(rom);
        }
        // Each channel is in -2048..=2047; 4 channels sum to -8192..=8191 -> scale by 4 to i16.
        let sample = (mix << 2).clamp(-32768, 32767) as i16;
        self.last_sample = sample;
        sample
    }

    /// Advances all 4 channels by one sample period and returns dual-mono `(sample, sample)`.
    pub fn step_sample_stereo(&mut self, rom: &[u8]) -> (i16, i16) {
        let s = self.step_sample(rom);
        (s, s)
    }
}

impl Stateful for Oki6295 {
    /// Section `6295`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"6295", 1, |io, _| {
            self.pending_phrase.state(io);
            self.pin7_high.state(io);
            self.last_sample.state(io);
            for ch in &mut self.channels {
                ch.playing.state(io);
                ch.cur_addr.state(io);
                ch.end_addr.state(io);
                ch.low_nibble.state(io);
                ch.signal.state(io);
                ch.step_idx.state(io);
                ch.volume.state(io);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a synthetic OKI voice ROM with phrase headers and sample payloads.
    fn build_test_rom(phrases: &[(u8, u32, &[u8])]) -> Vec<u8> {
        let mut max_end = 0x400usize;
        for &(_, start, data) in phrases {
            max_end = max_end.max(start as usize + data.len());
        }
        let mut rom = vec![0u8; max_end];
        for &(phrase, start, data) in phrases {
            let stop = start + (data.len() as u32).saturating_sub(1);
            let off = usize::from(phrase) * 8;
            rom[off] = ((start >> 16) & 0xFF) as u8;
            rom[off + 1] = ((start >> 8) & 0xFF) as u8;
            rom[off + 2] = (start & 0xFF) as u8;
            rom[off + 3] = ((stop >> 16) & 0xFF) as u8;
            rom[off + 4] = ((stop >> 8) & 0xFF) as u8;
            rom[off + 5] = (stop & 0xFF) as u8;
            rom[start as usize..start as usize + data.len()].copy_from_slice(data);
        }
        rom
    }

    #[test]
    fn phrase_0_plays_only_where_a_board_asks_for_it() {
        let rom = build_test_rom(&[(0, 0x400, &[0x77; 16])]);
        for on in [false, true] {
            let mut oki = Oki6295::new(true);
            oki.set_phrase_zero(on);
            oki.write(0x80, &rom);
            oki.write(0x10, &rom);
            assert_eq!(oki.read_status() & 1 != 0, on);
        }
    }

    #[test]
    fn phrase_table_decode_reads_24bit_big_endian_masked_to_18bit() {
        let payload = [0x12u8, 0x34, 0x56, 0x78];
        let mut rom = build_test_rom(&[(5, 0x000420, &payload)]);
        // Set upper bits above A17 to confirm 18-bit address masking.
        rom[5 * 8] |= 0xFC;
        rom[5 * 8 + 3] |= 0xFC;

        assert_eq!(lookup_phrase(&rom, 5), Some((0x0420, 0x0423)));
        assert_eq!(lookup_phrase(&rom, 0), None);
        assert_eq!(lookup_phrase(&rom, 6), None);
    }

    #[test]
    fn adpcm_predictor_math_and_step_index_clamping() {
        let mut signal = 0i32;
        let mut step_idx = 0i32;

        // Nibble 0 at step_idx=0 (step=16): diff = 16 >> 3 = 2, step_idx clamps at 0.
        assert_eq!(decode_nibble(0x0, &mut signal, &mut step_idx), 2);
        assert_eq!(step_idx, 0);

        // Nibble 7 at step_idx=0 (step=16): diff = 2+4+8+16 = 30 -> signal = 32, step_idx = 8.
        assert_eq!(decode_nibble(0x7, &mut signal, &mut step_idx), 32);
        assert_eq!(step_idx, 8);

        // Repeated maximum positive nibbles clamp signal at +2047 and step_idx at 48.
        for _ in 0..20 {
            decode_nibble(0x7, &mut signal, &mut step_idx);
        }
        assert_eq!(signal, 2047);
        assert_eq!(step_idx, 48);

        // Repeated maximum negative nibbles clamp signal at -2048 and keep step_idx at 48.
        for _ in 0..20 {
            decode_nibble(0xF, &mut signal, &mut step_idx);
        }
        assert_eq!(signal, -2048);
        assert_eq!(step_idx, 48);

        // Repeated small nibbles bring step_idx smoothly back down and clamp at 0.
        for _ in 0..60 {
            decode_nibble(0x0, &mut signal, &mut step_idx);
        }
        assert_eq!(step_idx, 0);
    }

    #[test]
    fn four_channel_simultaneous_playback_and_status_bitmask() {
        let p1 = [0x44u8; 4]; // 8 nibbles
        let p2 = [0x33u8; 6]; // 12 nibbles
        let p3 = [0xCCu8; 8]; // 16 nibbles
        let p4 = [0x55u8; 10]; // 20 nibbles
        let rom =
            build_test_rom(&[(1, 0x400, &p1), (2, 0x420, &p2), (3, 0x440, &p3), (4, 0x460, &p4)]);

        let mut oki = Oki6295::new(true);
        assert_eq!(oki.read_status(), 0xF0);
        assert_eq!(oki.clocks_per_sample(), DIVIDER_PIN7_HIGH);
        oki.set_pin7(false);
        assert_eq!(oki.clocks_per_sample(), DIVIDER_PIN7_LOW);

        // Start channels 0..3 with phrases 1..4 at full volume (0).
        for ch in 0..4u8 {
            oki.write(0x80 | (ch + 1), &rom);
            oki.write(0x10 << ch, &rom);
        }
        assert_eq!(oki.read_status(), 0xFF);

        // Step 8 samples: ch0 finishes (8 nibbles), ch1..3 still active.
        let mut non_zero = 0;
        for _ in 0..8 {
            if oki.step_sample(&rom) != 0 {
                non_zero += 1;
            }
        }
        assert!(non_zero > 0);
        assert_eq!(oki.read_status(), 0xFE);

        // Stop channel 2 (bit 5 = 0x20 in stop command: 0x08 << 2).
        oki.write(0x08 << 2, &rom);
        assert_eq!(oki.read_status(), 0xFA);

        // Step 12 more samples: ch1 (4 remaining) and ch3 (12 remaining) finish.
        for _ in 0..12 {
            oki.step_sample(&rom);
        }
        assert_eq!(oki.read_status(), 0xF0);
        assert_eq!(oki.step_sample(&rom), 0);
    }

    #[test]
    fn volume_attenuation_levels_monotonically_decrease_and_mute_above_8() {
        let payload = [0x77u8; 4];
        let rom = build_test_rom(&[(1, 0x400, &payload)]);

        let mut peaks = [0i32; 10];
        for (vol, slot) in peaks.iter_mut().enumerate() {
            let mut oki = Oki6295::new(true);
            oki.write(0x81, &rom);
            oki.write(0x10 | (vol as u8), &rom);
            let mut peak = 0i32;
            for _ in 0..8 {
                peak = peak.max(i32::from(oki.step_sample(&rom)).abs());
            }
            *slot = peak;
        }
        assert!(peaks[0] > 0);
        for v in 0..8 {
            assert!(
                peaks[v] > peaks[v + 1],
                "volume {v} ({}) should be louder than {} ({})",
                peaks[v],
                v + 1,
                peaks[v + 1]
            );
        }
        assert!(peaks[8] > 0, "volume 8 (-24 dB) should still be audible");
        assert_eq!(peaks[9], 0, "volume 9+ should be silent");
    }

    #[test]
    fn state_save_load_is_bit_exact_deterministic() {
        let p1 = [0x47u8, 0xA2, 0x5C, 0x91, 0x3E, 0xF0, 0x62, 0x8B];
        let p2 = [0x21u8, 0x84, 0xD3, 0x67, 0x19, 0xAB, 0x4F, 0xE2];
        let rom = build_test_rom(&[(1, 0x400, &p1), (2, 0x500, &p2)]);

        let mut oki = Oki6295::new(false);
        oki.write(0x81, &rom);
        oki.write(0x10, &rom);
        oki.write(0x82, &rom);
        oki.write(0x22, &rom);
        for _ in 0..5 {
            oki.step_sample(&rom);
        }
        // Leave a half-written 2-byte play command in flight too.
        oki.write(0x81, &rom);

        let mut io = StateIo::save();
        oki.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Oki6295::new(true);
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, oki);

        // Complete the in-flight play command on channel 2 on both instances.
        oki.write(0x41, &rom);
        restored.write(0x41, &rom);

        for i in 0..25 {
            assert_eq!(oki.step_sample(&rom), restored.step_sample(&rom), "sample {i}");
            assert_eq!(oki.read_status(), restored.read_status(), "status {i}");
        }
    }

    #[test]
    fn busy_channel_ignores_retrigger_until_stopped_and_stereo_matches_mono() {
        let p1 = [0x44u8; 8];
        let p2 = [0xFFu8; 2];
        let rom = build_test_rom(&[(1, 0x400, &p1), (2, 0x420, &p2)]);

        let mut oki = Oki6295::new(true);
        oki.write(0x81, &rom);
        oki.write(0x10, &rom); // start ch0 on phrase 1 (addr 0x400..0x407)
        assert_eq!(oki.channels[0].cur_addr, 0x400);

        // Attempt to start phrase 2 on already-playing ch0: must be ignored.
        oki.write(0x82, &rom);
        oki.write(0x10, &rom);
        assert_eq!(oki.channels[0].cur_addr, 0x400);
        assert_eq!(oki.channels[0].end_addr, 0x407);

        let (l, r) = oki.step_sample_stereo(&rom);
        assert_eq!(l, r);
        assert_eq!(l, oki.output());

        // Stop ch0, then phrase 2 starts normally.
        oki.write(0x08, &rom);
        assert_eq!(oki.read_status(), 0xF0);
        oki.write(0x82, &rom);
        oki.write(0x10, &rom);
        assert_eq!(oki.channels[0].cur_addr, 0x420);
        assert_eq!(oki.channels[0].end_addr, 0x421);
    }

    #[test]
    fn pin7_sample_rates_and_adpcm_alternating_tone_frequency() {
        // At 1.056 MHz master clock: Pin7 high (/132) = 8,000 Hz, Pin7 low (/165) = 6,400 Hz.
        let mut oki = Oki6295::new(true);
        assert_eq!(1_056_000 / oki.clocks_per_sample(), 8_000);
        oki.set_pin7(false);
        assert_eq!(1_056_000 / oki.clocks_per_sample(), 6_400);

        // Repeating [0x3B, 0xB3] (+3, -3, -3, +3) forms a symmetric 4-sample-period bipolar
        // wave (2,000 Hz at 8 kHz): +14, 0, -14, 0 (scaled << 2 -> +56, 0, -56, 0).
        let mut payload = [0u8; 32]; // 64 nibbles
        for (i, slot) in payload.iter_mut().enumerate() {
            *slot = if i & 1 == 0 { 0x3B } else { 0xB3 };
        }
        let rom = build_test_rom(&[(1, 0x400, &payload)]);
        oki.set_pin7(true);
        oki.write(0x81, &rom);
        oki.write(0x10, &rom);
        let samples: Vec<i16> = (0..64).map(|_| oki.step_sample(&rom)).collect();
        let mut rising = 0u32;
        for i in 1..samples.len() {
            if samples[i - 1] <= 0 && samples[i] > 0 {
                rising += 1;
            }
        }
        assert_eq!(rising, 15, "expected 15 rising zero crossings over 64 samples (2 kHz @ 8 kHz)");
        assert_eq!(oki.read_status(), 0xF0);
    }
}
