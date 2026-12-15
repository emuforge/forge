//! NEC uPD7759 ADPCM speech and sample synthesizer.
//!
//! Features:
//! - Standalone (master) ROM mode with `0x5A 0xA5 0x69 0x55` signature validation and 16-bit
//!   phrase pointer table (`address * 2`, up to 128 KiB ROM);
//! - Full phrase script block state machine:
//!   - `0x00`: end-of-phrase marker;
//!   - `0x01..=0x3F`: silence block;
//!   - `0x40..=0x7F`: fixed 256-nibble (128-byte) ADPCM block with 6-bit sample-rate divider;
//!   - `0x80..=0xBF`: variable-length (1..=256 nibbles) ADPCM block with 6-bit sample-rate divider;
//!   - `0xC0..=0xFF`: repeat block (`1..=8` repetitions of the following block);
//! - 16-entry NEC ADPCM step/delta table decoding 4-bit nibbles into 9-bit signed PCM;
//! - Slave CPU mode with host-fed byte FIFO and `DRQ` handshaking flag;
//! - `START`, `RESET`, and `BUSY` pins;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`7759` v2).
//!
//! Sources (facts only):
//! - NEC Electronics *uPD7759 / uPD7759GC Speech Synthesis LSI Datasheet*.
//! - M. D. Paez & T. H. Glisson, "Minimum Mean-Squared-Error Quantization in Speech PCM and DPCM
//!   Systems", *IEEE Trans. Communications*, vol. 20, no. 2, pp. 225-230, Apr. 1972 (16-level
//!   Max-Lloyd Laplacian quantizer centroids).

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful, state_enum};

/// Mandatory 4-byte ROM header signature at byte offsets `1..=4` in standalone mode.
pub const ROM_SIGNATURE: [u8; 4] = [0x5A, 0xA5, 0x69, 0x55];

/// Internal slave-mode byte FIFO capacity (no heap allocation).
pub const SLAVE_FIFO_CAP: usize = 8;

/// 16-entry geometric ADPCM peak step table spanning 9-bit signed PCM (`10..=214`, growth
/// factor `(214/10)^(1/15) ~= 1.227` per quantizer state).
pub const STEP_TABLE: [i32; 16] =
    [10, 12, 15, 18, 22, 27, 34, 41, 51, 62, 77, 94, 115, 142, 174, 214];

/// 8-magnitude Max-Lloyd optimal 16-level Laplacian quantizer reconstruction weights
/// (Paez & Glisson, 1972), normalized to `[0..=1024]` (`1024` = full step magnitude).
pub const LAPLACIAN_WEIGHTS: [i32; 8] = [29, 94, 168, 257, 365, 503, 697, 1024];

/// 16-entry NEC ADPCM state-index adjustment table indexed by 4-bit nibble (`0..=15`).
///
/// Small magnitudes reduce the step state; medium magnitudes hold steady; large magnitudes
/// expand the step state quickly.
pub const STATE_DELTA: [i32; 16] = [-1, -1, 0, 0, 1, 2, 2, 3, -1, -1, 0, 0, 1, 2, 2, 3];

/// Operating mode selected by the `MD` pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Standalone (master) mode (`MD` high): fetches phrase table and scripts from external ROM.
    #[default]
    Standalone,
    /// Slave CPU mode (`MD` low): host CPU feeds phrase script bytes via `DRQ` handshaking.
    Slave,
}

state_enum!(Mode { Standalone, Slave });

/// Internal phrase script playback state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayState {
    /// Idle (`BUSY` low).
    #[default]
    Idle,
    /// Fetching the next phrase block header byte.
    Header,
    /// Waiting for the nibble-count byte of a variable-length (`0x80..=0xBF`) ADPCM block.
    WaitNibbleCount,
    /// Emitting silence samples for a silence block (`0x01..=0x3F`).
    Silence,
    /// Decoding 4-bit ADPCM nibbles (high nibble first, then low nibble).
    Adpcm,
}

state_enum!(PlayState { Idle, Header, WaitNibbleCount, Silence, Adpcm });

/// Decodes a single 4-bit NEC uPD7759 ADPCM nibble, updating the 9-bit signed `sample`
/// (`-256..=255`) and 4-bit quantizer `state` (`0..=15`) in place.
///
/// Returns the updated 9-bit signed sample (`-256..=255`).
#[inline]
pub fn decode_nibble(nibble: u8, sample: &mut i32, state: &mut i32) -> i32 {
    let idx = (*state).clamp(0, 15) as usize;
    let mag = usize::from(nibble & 0x07);
    let mut diff = (STEP_TABLE[idx] * LAPLACIAN_WEIGHTS[mag]) >> 10;
    if (nibble & 0x08) != 0 {
        diff = -diff;
    }
    *sample = (*sample + diff).clamp(-256, 255);
    *state = (*state + STATE_DELTA[usize::from(nibble & 0x0F)]).clamp(0, 15);
    *sample
}

/// Validates a standalone uPD7759 voice ROM header (`0x5A 0xA5 0x69 0x55`) and looks up the
/// starting byte offset for `phrase` (`0..=rom[0]`).
///
/// The returned byte offset (`entry * 2`) points to the 1-byte dummy preamble byte that precedes
/// the phrase's first block header byte at `offset + 1`.
///
/// Returns `None` if the ROM signature is invalid, `phrase` exceeds the header's maximum phrase
/// index, or the decoded byte offset (`entry * 2`) lies outside `rom`.
#[must_use]
pub fn lookup_phrase(rom: &[u8], phrase: u8) -> Option<u32> {
    if rom.len() < 5 || rom[1..5] != ROM_SIGNATURE {
        return None;
    }
    let last_phrase = rom[0];
    if phrase > last_phrase {
        return None;
    }
    let entry_off = 5 + usize::from(phrase) * 2;
    let entry = rom.get(entry_off..entry_off + 2)?;
    let addr = u32::from(u16::from_be_bytes([entry[0], entry[1]])) * 2;
    if (addr as usize) >= rom.len() {
        return None;
    }
    Some(addr)
}

/// NEC uPD7759 ADPCM speech/sample synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upd7759 {
    /// Operating mode (`Standalone` ROM master or `Slave` CPU stream).
    pub mode: Mode,
    /// Current script parser state.
    pub state: PlayState,
    /// `RESET` pin state (`true` = held in reset).
    pub reset_pin: bool,
    /// Previous `START` pin state for edge detection.
    pub start_pin: bool,
    /// Latched 8-bit port input (phrase index in standalone mode).
    pub port_data: u8,
    /// Current byte address in external voice ROM (standalone mode).
    pub rom_addr: u32,
    /// Saved ROM address of the block being repeated (`0xC0..=0xFF` repeat block).
    pub repeat_addr: u32,
    /// Remaining extra repetitions of the current block (`0..=7`).
    pub repeat_remaining: u8,
    /// Active block sample-rate divider (`1..=64`; master clock divider is `4 * sample_rate_div`).
    pub sample_rate_div: u32,
    /// Remaining silence samples in the active silence block.
    pub silence_remaining: u32,
    /// Remaining 4-bit nibbles in the active ADPCM block (`0..=256`).
    pub nibbles_remaining: u16,
    /// Currently latched ADPCM byte (high nibble decoded first, then low nibble).
    pub current_byte: u8,
    /// `true` when the low nibble of `current_byte` is still pending.
    pub has_low_nibble: bool,
    /// 9-bit signed ADPCM predictor (`-256..=255`).
    pub sample: i32,
    /// 4-bit ADPCM quantizer state (`0..=15`).
    pub adpcm_state: i32,
    /// Master clock accumulator for [`Self::step_clocks`].
    pub clock_accum: u32,
    /// Slave-mode fixed-capacity byte ring buffer.
    pub slave_fifo: [u8; SLAVE_FIFO_CAP],
    /// Read cursor in `slave_fifo`.
    pub slave_head: u8,
    /// Number of buffered bytes in `slave_fifo`.
    pub slave_len: u8,
    /// Most recent 16-bit scaled mono output sample.
    pub last_sample: i16,
    /// `true` once at least one non-zero block header has been decoded in the active phrase.
    ///
    /// Leading `0x00` headers before the first non-zero header act as 1024-clock silence
    /// intervals rather than end-of-phrase markers.
    pub first_valid_header: bool,
}

impl Default for Upd7759 {
    fn default() -> Self {
        Self::new(Mode::Standalone)
    }
}

impl Upd7759 {
    /// Creates a freshly reset uPD7759 in the given [`Mode`].
    #[must_use]
    pub const fn new(mode: Mode) -> Self {
        Self {
            mode,
            state: PlayState::Idle,
            reset_pin: false,
            start_pin: false,
            port_data: 0,
            rom_addr: 0,
            repeat_addr: 0,
            repeat_remaining: 0,
            sample_rate_div: 16,
            silence_remaining: 0,
            nibbles_remaining: 0,
            current_byte: 0,
            has_low_nibble: false,
            sample: 0,
            adpcm_state: 0,
            clock_accum: 0,
            slave_fifo: [0; SLAVE_FIFO_CAP],
            slave_head: 0,
            slave_len: 0,
            last_sample: 0,
            first_valid_header: false,
        }
    }

    /// Resets playback, ADPCM predictor/state, and slave FIFO while preserving [`Mode`].
    pub fn reset(&mut self) {
        self.state = PlayState::Idle;
        self.rom_addr = 0;
        self.repeat_addr = 0;
        self.repeat_remaining = 0;
        self.sample_rate_div = 16;
        self.silence_remaining = 0;
        self.nibbles_remaining = 0;
        self.current_byte = 0;
        self.has_low_nibble = false;
        self.sample = 0;
        self.adpcm_state = 0;
        self.clock_accum = 0;
        self.slave_fifo = [0; SLAVE_FIFO_CAP];
        self.slave_head = 0;
        self.slave_len = 0;
        self.last_sample = 0;
        self.first_valid_header = false;
    }

    /// Switches between standalone ROM mode and slave CPU mode and resets playback state.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.reset();
    }

    /// Sets the `RESET` pin. While asserted (`true`), playback is stopped, `BUSY` and `DRQ`
    /// remain low, and start triggers are ignored.
    pub fn set_reset(&mut self, active: bool) {
        self.reset_pin = active;
        if active {
            self.reset();
        }
    }

    /// Returns `true` when the `RESET` pin is asserted.
    #[must_use]
    pub const fn is_reset(&self) -> bool {
        self.reset_pin
    }

    /// Returns the `BUSY` pin state (`true` while a phrase is actively playing).
    #[must_use]
    pub const fn busy(&self) -> bool {
        !matches!(self.state, PlayState::Idle)
    }

    /// Returns the `DRQ` (Data Request) pin state in slave CPU mode.
    ///
    /// Asserted (`true`) when in [`Mode::Slave`], actively playing (`BUSY`), not in reset, and
    /// the internal FIFO needs the next stream byte from the host CPU.
    #[must_use]
    pub const fn drq(&self) -> bool {
        matches!(self.mode, Mode::Slave)
            && !self.reset_pin
            && self.busy()
            && self.slave_len == 0
            && !self.has_low_nibble
            && !matches!(self.state, PlayState::Silence)
    }

    /// Returns the current master clock divider per step (`1024` master clocks per silence
    /// interval during [`PlayState::Silence`], or `4 * sample_rate_div` during ADPCM playback).
    #[must_use]
    pub const fn clocks_per_sample(&self) -> u32 {
        if matches!(self.state, PlayState::Silence) { 1024 } else { 4 * self.sample_rate_div }
    }

    /// Returns the most recently generated 16-bit signed mono sample.
    #[must_use]
    pub const fn output(&self) -> i16 {
        self.last_sample
    }

    /// Writes a byte to the data port.
    ///
    /// - In [`Mode::Standalone`]: latches the phrase index to start on the next `START` edge.
    /// - In [`Mode::Slave`]: pushes a stream byte into the slave FIFO (identical to
    ///   [`Self::write_slave_byte`]).
    pub fn write_port(&mut self, data: u8) {
        self.port_data = data;
        if matches!(self.mode, Mode::Slave) {
            self.write_slave_byte(data);
        }
    }

    /// Pushes a stream byte into the slave-mode FIFO. Returns `false` if the FIFO is full.
    pub fn write_slave_byte(&mut self, data: u8) -> bool {
        if usize::from(self.slave_len) >= SLAVE_FIFO_CAP {
            return false;
        }
        let tail = (usize::from(self.slave_head) + usize::from(self.slave_len)) % SLAVE_FIFO_CAP;
        self.slave_fifo[tail] = data;
        self.slave_len += 1;
        true
    }

    /// Sets the `START` pin. A rising edge (`false -> true`) while not in reset triggers
    /// playback:
    /// - In [`Mode::Standalone`]: looks up the latched `port_data` phrase index in `rom`.
    /// - In [`Mode::Slave`]: enters active slave stream playback (`BUSY = true`, `DRQ = true`).
    pub fn set_start(&mut self, active: bool, rom: &[u8]) {
        let rising = active && !self.start_pin;
        self.start_pin = active;
        if rising && !self.reset_pin {
            self.trigger_start(rom);
        }
    }

    /// Starts playback of `phrase` directly in standalone mode (convenience wrapper setting
    /// `port_data` and pulsing `START`). Returns `true` if the phrase header was valid.
    pub fn start_phrase(&mut self, phrase: u8, rom: &[u8]) -> bool {
        if self.reset_pin {
            return false;
        }
        self.port_data = phrase;
        self.trigger_start(rom)
    }

    /// Starts slave-mode stream playback directly (convenience wrapper for `START` in slave mode).
    pub fn start_slave(&mut self) {
        if self.reset_pin {
            return;
        }
        self.mode = Mode::Slave;
        self.reset_playback_core();
        self.state = PlayState::Header;
    }

    fn reset_playback_core(&mut self) {
        self.repeat_addr = 0;
        self.repeat_remaining = 0;
        self.sample_rate_div = 16;
        self.silence_remaining = 0;
        self.nibbles_remaining = 0;
        self.current_byte = 0;
        self.has_low_nibble = false;
        self.sample = 0;
        self.adpcm_state = 0;
        self.clock_accum = 0;
        self.first_valid_header = false;
    }

    fn trigger_start(&mut self, rom: &[u8]) -> bool {
        match self.mode {
            Mode::Standalone => {
                if let Some(addr) = lookup_phrase(rom, self.port_data) {
                    self.reset_playback_core();
                    // Standalone ROM phrases store a 1-byte dummy preamble at `entry * 2`
                    // that the hardware discards before fetching the first block header.
                    self.rom_addr = addr.saturating_add(1);
                    self.state = PlayState::Header;
                    self.advance_headers(rom);
                    true
                } else {
                    false
                }
            }
            Mode::Slave => {
                self.reset_playback_core();
                self.state = PlayState::Header;
                true
            }
        }
    }

    /// Pulls the next byte from external ROM (standalone) or the slave FIFO (slave mode).
    fn fetch_byte(&mut self, rom: &[u8]) -> Option<u8> {
        match self.mode {
            Mode::Standalone => {
                let idx = self.rom_addr as usize;
                let byte = *rom.get(idx)?;
                self.rom_addr = self.rom_addr.wrapping_add(1);
                Some(byte)
            }
            Mode::Slave => {
                if self.slave_len == 0 {
                    return None;
                }
                let byte = self.slave_fifo[usize::from(self.slave_head)];
                self.slave_head = ((usize::from(self.slave_head) + 1) % SLAVE_FIFO_CAP) as u8;
                self.slave_len -= 1;
                Some(byte)
            }
        }
    }

    /// Finishes the current silence or ADPCM block, rewinding to `repeat_addr` if repeats remain.
    fn finish_block(&mut self) {
        self.has_low_nibble = false;
        if self.repeat_remaining > 0 && matches!(self.mode, Mode::Standalone) {
            self.repeat_remaining -= 1;
            self.rom_addr = self.repeat_addr;
        }
        self.state = PlayState::Header;
    }

    /// Advances the header parser until ready to emit a sample, idle, or waiting for slave data.
    fn advance_headers(&mut self, rom: &[u8]) {
        // Bound header loop to avoid an infinite loop on malformed ROMs full of 0xC0 repeat ops.
        for _ in 0..16 {
            match self.state {
                PlayState::Idle | PlayState::Silence | PlayState::Adpcm => return,
                PlayState::Header => {
                    let Some(hdr) = self.fetch_byte(rom) else {
                        if matches!(self.mode, Mode::Standalone) {
                            self.stop_to_idle();
                        }
                        return;
                    };
                    if hdr == 0x00 && self.first_valid_header {
                        self.stop_to_idle();
                        return;
                    }
                    if hdr != 0x00 {
                        self.first_valid_header = true;
                    }
                    match hdr & 0xC0 {
                        0x00 => {
                            // Silence block: ((hdr & 0x3F) + 1) intervals of 1024 master clocks,
                            // predictor and quantizer state reset to 0.
                            self.silence_remaining = u32::from((hdr & 0x3F) + 1);
                            self.sample = 0;
                            self.adpcm_state = 0;
                            self.state = PlayState::Silence;
                            return;
                        }
                        0x40 => {
                            // Fixed 256-nibble (128-byte) ADPCM block.
                            self.sample_rate_div = u32::from((hdr & 0x3F) + 1);
                            self.nibbles_remaining = 256;
                            self.has_low_nibble = false;
                            self.state = PlayState::Adpcm;
                            return;
                        }
                        0x80 => {
                            // Variable-length ADPCM block: next byte specifies (nibbles - 1).
                            self.sample_rate_div = u32::from((hdr & 0x3F) + 1);
                            self.has_low_nibble = false;
                            self.state = PlayState::WaitNibbleCount;
                        }
                        _ => {
                            // 0xC0..=0xFF: repeat the following block (hdr & 0x07) + 1 times.
                            self.repeat_remaining = hdr & 0x07;
                            self.repeat_addr = self.rom_addr;
                        }
                    }
                }
                PlayState::WaitNibbleCount => {
                    let Some(count) = self.fetch_byte(rom) else {
                        if matches!(self.mode, Mode::Standalone) {
                            self.stop_to_idle();
                        }
                        return;
                    };
                    self.nibbles_remaining = u16::from(count) + 1;
                    self.has_low_nibble = false;
                    self.state = PlayState::Adpcm;
                    return;
                }
            }
        }
        // Malformed chain of >16 consecutive repeat headers: terminate safely.
        self.stop_to_idle();
    }

    fn stop_to_idle(&mut self) {
        self.state = PlayState::Idle;
        self.repeat_remaining = 0;
        self.silence_remaining = 0;
        self.nibbles_remaining = 0;
        self.has_low_nibble = false;
        self.sample = 0;
        self.adpcm_state = 0;
        self.last_sample = 0;
        self.first_valid_header = false;
    }

    /// Advances playback by one sample period and returns the 16-bit signed mono sample.
    pub fn step_sample(&mut self, rom: &[u8]) -> i16 {
        if self.reset_pin {
            self.last_sample = 0;
            return 0;
        }
        self.advance_headers(rom);
        match self.state {
            PlayState::Idle => {
                self.last_sample = 0;
                0
            }
            PlayState::Header | PlayState::WaitNibbleCount => {
                // Slave mode waiting for host CPU to supply header bytes.
                self.last_sample
            }
            PlayState::Silence => {
                self.last_sample = 0;
                self.silence_remaining = self.silence_remaining.saturating_sub(1);
                if self.silence_remaining == 0 {
                    self.finish_block();
                    // Immediately check if the next block is the 0x00 end marker in standalone.
                    if matches!(self.mode, Mode::Standalone) {
                        self.advance_headers(rom);
                    }
                }
                0
            }
            PlayState::Adpcm => {
                let nibble = if self.has_low_nibble {
                    self.has_low_nibble = false;
                    self.current_byte & 0x0F
                } else {
                    let Some(byte) = self.fetch_byte(rom) else {
                        if matches!(self.mode, Mode::Standalone) {
                            self.stop_to_idle();
                            return 0;
                        }
                        // Slave mode: hold last sample while DRQ requests the next byte.
                        return self.last_sample;
                    };
                    self.current_byte = byte;
                    self.has_low_nibble = true;
                    byte >> 4
                };

                let s = decode_nibble(nibble, &mut self.sample, &mut self.adpcm_state);
                let out = (s << 7).clamp(-32768, 32767) as i16;
                self.last_sample = out;

                self.nibbles_remaining = self.nibbles_remaining.saturating_sub(1);
                if self.nibbles_remaining == 0 {
                    self.finish_block();
                    if matches!(self.mode, Mode::Standalone) {
                        self.advance_headers(rom);
                    }
                }
                out
            }
        }
    }

    /// Advances playback by one sample period and returns dual-mono `(sample, sample)`.
    pub fn step_sample_stereo(&mut self, rom: &[u8]) -> (i16, i16) {
        let s = self.step_sample(rom);
        (s, s)
    }

    /// Advances playback by `master_clocks` ticks (e.g. 640 kHz nominal master clock) using the
    /// active block's `clocks_per_sample()` divider, returning the latest mono `i16` sample.
    pub fn step_clocks(&mut self, master_clocks: u32, rom: &[u8]) -> i16 {
        if self.reset_pin || !self.busy() {
            self.last_sample = 0;
            return 0;
        }
        self.advance_headers(rom);
        if !self.busy() {
            self.last_sample = 0;
            return 0;
        }
        let mut out = self.last_sample;
        self.clock_accum = self.clock_accum.saturating_add(master_clocks);
        loop {
            let div = self.clocks_per_sample().max(4);
            if self.clock_accum < div {
                break;
            }
            self.clock_accum -= div;
            out = self.step_sample(rom);
            if !self.busy() {
                break;
            }
        }
        out
    }
}

impl Stateful for Upd7759 {
    /// Section `7759`, version 2 (loads version 1 states with `first_valid_header` inferred).
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"7759", 2, |io, v| {
            self.mode.state(io);
            self.state.state(io);
            self.reset_pin.state(io);
            self.start_pin.state(io);
            self.port_data.state(io);
            self.rom_addr.state(io);
            self.repeat_addr.state(io);
            self.repeat_remaining.state(io);
            self.sample_rate_div.state(io);
            self.silence_remaining.state(io);
            self.nibbles_remaining.state(io);
            self.current_byte.state(io);
            self.has_low_nibble.state(io);
            self.sample.state(io);
            self.adpcm_state.state(io);
            self.clock_accum.state(io);
            self.slave_fifo.state(io);
            self.slave_head.state(io);
            self.slave_len.state(io);
            self.last_sample.state(io);
            if v >= 2 {
                self.first_valid_header.state(io);
            } else if io.loading() {
                self.first_valid_header = !matches!(self.state, PlayState::Idle);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a valid standalone uPD7759 ROM with phrase table, 1-byte dummy preamble per phrase,
    /// and block scripts.
    fn build_rom(phrases: &[&[u8]]) -> Vec<u8> {
        let count = phrases.len();
        assert!(count > 0 && count <= 256);
        let table_end = 5 + count * 2;
        // Align phrase starts to even offsets (table stores addr / 2).
        let mut rom = vec![0u8; table_end + (table_end & 1)];
        rom[0] = (count - 1) as u8;
        rom[1..5].copy_from_slice(&ROM_SIGNATURE);
        for (i, script) in phrases.iter().enumerate() {
            if rom.len() & 1 != 0 {
                rom.push(0);
            }
            let addr_div2 = (rom.len() / 2) as u16;
            let off = 5 + i * 2;
            rom[off..off + 2].copy_from_slice(&addr_div2.to_be_bytes());
            // Real NEC uPD7759 standalone ROMs place a 1-byte dummy byte (0x00) at entry * 2
            // before the first block header byte.
            rom.push(0x00);
            rom.extend_from_slice(script);
        }
        rom
    }

    #[test]
    fn rom_header_signature_and_phrase_table_lookup() {
        let p0 = [0x80 | 0x0F, 0x01, 0x35, 0x00];
        let p1 = [0x04, 0x00];
        let mut rom = build_rom(&[&p0, &p1]);

        let addr0 = lookup_phrase(&rom, 0).expect("phrase 0 valid");
        let addr1 = lookup_phrase(&rom, 1).expect("phrase 1 valid");
        assert_eq!(rom[addr0 as usize], 0x00);
        assert_eq!(&rom[addr0 as usize + 1..addr0 as usize + 1 + p0.len()], &p0);
        assert_eq!(rom[addr1 as usize], 0x00);
        assert_eq!(&rom[addr1 as usize + 1..addr1 as usize + 1 + p1.len()], &p1);
        assert_eq!(lookup_phrase(&rom, 2), None);

        // Corrupt signature byte: lookup must reject the ROM.
        rom[2] ^= 0xFF;
        assert_eq!(lookup_phrase(&rom, 0), None);
    }

    #[test]
    fn adpcm_nibble_decode_clamps_sample_and_state() {
        let mut sample = 0i32;
        let mut state = 0i32;

        // Zero nibble produces zero delta (no DC drift) and clamps state at 0.
        assert_eq!(decode_nibble(0x0, &mut sample, &mut state), 0);
        assert_eq!(state, 0);

        // Repeated max positive nibbles saturate at +255 and state 15.
        for _ in 0..20 {
            decode_nibble(0x7, &mut sample, &mut state);
        }
        assert_eq!(sample, 255);
        assert_eq!(state, 15);

        // Repeated max negative nibbles saturate at -256 and stay at state 15.
        for _ in 0..20 {
            decode_nibble(0xF, &mut sample, &mut state);
        }
        assert_eq!(sample, -256);
        assert_eq!(state, 15);

        // Repeated zero nibbles decay state back down to 0, then produce zero delta at state 0.
        for _ in 0..20 {
            decode_nibble(0x0, &mut sample, &mut state);
        }
        assert_eq!(state, 0);
        let settled = sample;
        assert_eq!(decode_nibble(0x0, &mut sample, &mut state), settled);
        assert_eq!(state, 0);
    }

    #[test]
    fn standalone_phrase_blocks_silence_variable_fixed_repeat_and_end() {
        // Phrase 0: silence (0x02 -> 3 intervals) -> repeat 3x of 2-nibble ADPCM (0x53) -> end.
        let script = [
            0x02,        // silence for (2 + 1) = 3 intervals of 1024 clocks
            0xC2,        // repeat following block 1 + 2 = 3 times
            0x80 | 0x09, // variable ADPCM, rate_div = 10
            0x01,        // 2 nibbles (1 byte)
            0x53,        // high nibble 5, low nibble 3
            0x00,        // end of phrase
        ];
        let rom = build_rom(&[&script]);

        let mut chip = Upd7759::new(Mode::Standalone);
        assert!(!chip.busy());
        chip.write_port(0);
        chip.set_start(true, &rom);
        chip.set_start(false, &rom);
        assert!(chip.busy());
        assert_eq!(chip.clocks_per_sample(), 1024);

        // 3 silence intervals.
        for _ in 0..3 {
            assert_eq!(chip.step_sample(&rom), 0);
            assert!(chip.busy());
        }
        assert_eq!(chip.clocks_per_sample(), 40);

        // 3 repeats * 2 nibbles = 6 non-zero ADPCM samples.
        let mut played = Vec::new();
        for _ in 0..6 {
            assert!(chip.busy());
            played.push(chip.step_sample(&rom));
        }
        assert!(played.iter().all(|&s| s > 0));
        // After the final repeated nibble, the 0x00 end marker transitions cleanly to idle.
        assert!(!chip.busy());
        assert_eq!(chip.step_sample(&rom), 0);
    }

    #[test]
    fn standalone_fixed_256_nibble_block_plays_exactly_256_samples() {
        let mut script = Vec::with_capacity(130);
        script.push(0x40 | 0x0F); // fixed 256-nibble block, rate_div = 16 -> 64 clocks/sample
        script.extend_from_slice(&[0x33; 128]);
        script.push(0x00);
        let rom = build_rom(&[&script]);

        let mut chip = Upd7759::new(Mode::Standalone);
        assert!(chip.start_phrase(0, &rom));
        for i in 0..256 {
            assert!(chip.busy(), "should still be busy at sample {i}");
            chip.step_sample(&rom);
        }
        assert!(!chip.busy());
        assert_eq!(chip.clocks_per_sample(), 64);
    }

    #[test]
    fn slave_mode_drq_handshaking_and_reset_pin() {
        let mut chip = Upd7759::new(Mode::Slave);
        assert!(!chip.busy());
        assert!(!chip.drq());

        chip.set_start(true, &[]);
        chip.set_start(false, &[]);
        assert!(chip.busy());
        assert!(chip.drq());

        // Feed a variable 2-nibble block + end marker one byte at a time as DRQ asserts.
        let stream = [0x80 | 0x07, 0x01, 0x62, 0x00];
        let mut idx = 0usize;
        let mut samples = Vec::new();
        for _ in 0..10 {
            while chip.drq() && idx < stream.len() {
                chip.write_port(stream[idx]);
                idx += 1;
            }
            if !chip.busy() {
                break;
            }
            samples.push(chip.step_sample(&[]));
        }
        assert_eq!(idx, stream.len());
        assert!(!chip.busy());
        assert!(!chip.drq());
        assert!(samples.iter().any(|&s| s > 0));

        // RESET immediately aborts active slave playback and clears BUSY/DRQ.
        chip.start_slave();
        assert!(chip.busy() && chip.drq());
        chip.set_reset(true);
        assert!(chip.is_reset());
        assert!(!chip.busy() && !chip.drq());
        chip.set_start(true, &[]);
        assert!(!chip.busy());
    }

    #[test]
    fn odd_nibble_count_step_clocks_and_malformed_rom_termination() {
        // Variable block of 3 nibbles (2 bytes: 0x35 -> nibbles 3, 5; 0x7F -> nibble 7, pad F)
        // followed by a 2-interval silence block (0x01) and end marker.
        let script = [0x80 | 0x03, 0x02, 0x35, 0x7F, 0x01, 0x00];
        let bad_repeat = [0xC1; 20]; // pathological repeat chain
        let truncated = [0x80 | 0x03, 0x10, 0x22]; // ends at ROM EOF without 0x00
        let rom = build_rom(&[&script, &bad_repeat, &truncated]);

        let mut chip = Upd7759::new(Mode::Standalone);
        assert!(chip.start_phrase(0, &rom));
        // rate_div = 4 -> 16 clocks per sample; step 3 samples via step_clocks.
        let mut adpcm_samples = Vec::new();
        for _ in 0..3 {
            adpcm_samples.push(chip.step_clocks(16, &rom));
        }
        assert!(adpcm_samples.iter().all(|&s| s > 0));
        // Padding nibble 0xF was discarded; next 2 intervals (0x01 -> 2 * 1024 clocks) are silence.
        assert_eq!(chip.clocks_per_sample(), 1024);
        assert_eq!(chip.step_sample(&rom), 0);
        assert_eq!(chip.step_sample(&rom), 0);
        assert!(!chip.busy());

        // Pathological repeat chain terminates safely without infinite loop.
        assert!(chip.start_phrase(1, &rom));
        chip.step_sample(&rom);
        assert!(!chip.busy());

        // Truncated ROM stops cleanly when bytes run out at EOF.
        assert!(chip.start_phrase(2, &rom));
        for _ in 0..8 {
            chip.step_sample(&rom);
        }
        assert!(!chip.busy());

        // Slave FIFO rejects writes past SLAVE_FIFO_CAP.
        let mut slave = Upd7759::new(Mode::Slave);
        for b in 0..SLAVE_FIFO_CAP as u8 {
            assert!(slave.write_slave_byte(b));
        }
        assert!(!slave.write_slave_byte(0xAA));
    }

    #[test]
    fn state_roundtrip_and_layout_pin() {
        let script = [0xC1, 0x80 | 0x05, 0x03, 0x42, 0x91, 0x00];
        let rom = build_rom(&[&script]);

        let mut chip = Upd7759::new(Mode::Standalone);
        assert!(chip.start_phrase(0, &rom));
        chip.step_sample(&rom);
        chip.step_sample(&rom);
        chip.step_sample(&rom);

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Upd7759::new(Mode::Slave);
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, chip);

        for i in 0..10 {
            assert_eq!(chip.step_sample(&rom), restored.step_sample(&rom), "sample {i}");
            assert_eq!(chip.busy(), restored.busy(), "busy {i}");
        }

        let mut probe = StateIo::probe();
        Upd7759::new(Mode::Standalone).state(&mut probe);
        assert_eq!(
            probe.shape(),
            "7759v2{1,1,1,1,1,4,4,1,4,4,2,1,1,4,4,4,1,1,1,1,1,1,1,1,1,1,2,1,}"
        );
    }

    #[test]
    fn leading_zero_headers_act_as_silence_before_first_valid_block() {
        // After the 1-byte dummy preamble (inserted by build_rom), two leading 0x00 bytes act as
        // 1024-clock silence intervals rather than end-of-phrase markers until the first non-zero
        // block header (0x83) is decoded.
        let script = [0x00, 0x00, 0x80 | 0x03, 0x01, 0x53, 0x00];
        let rom = build_rom(&[&script]);

        let mut chip = Upd7759::new(Mode::Standalone);
        assert!(chip.start_phrase(0, &rom));
        assert!(chip.busy());
        assert_eq!(chip.clocks_per_sample(), 1024);

        // Two leading 0x00 headers -> 2 * 1024 = 2048 clocks of silence.
        assert_eq!(chip.step_clocks(1024, &rom), 0);
        assert!(chip.busy());
        assert_eq!(chip.step_clocks(1024, &rom), 0);
        assert!(chip.busy());
        assert_eq!(chip.clocks_per_sample(), 16);

        // Two ADPCM nibbles at 16 clocks each, then 0x00 terminates cleanly.
        assert!(chip.step_clocks(16, &rom) > 0);
        assert!(chip.busy());
        assert!(chip.step_clocks(16, &rom) > 0);
        assert!(!chip.busy());
    }

    #[test]
    fn playback_duration_matches_640khz_sample_rate_divider() {
        // Fixed 256-nibble ADPCM block with header 0x40 | 19 (sample_rate_div = 20 -> 80 clocks/sample).
        // At 640 kHz nominal clock, 80 clocks/sample = 8,000 Hz, so 256 samples take exactly
        // 256 * 80 = 20,480 master clocks (32.0 ms).
        let mut script = Vec::with_capacity(130);
        script.push(0x40 | 19);
        script.extend_from_slice(&[0x3B; 128]); // alternating +3 / -3 nibbles
        script.push(0x00);
        let rom = build_rom(&[&script]);

        let mut chip = Upd7759::new(Mode::Standalone);
        assert!(chip.start_phrase(0, &rom));
        assert_eq!(chip.clocks_per_sample(), 80);
        assert_eq!(640_000 / chip.clocks_per_sample(), 8_000);

        chip.step_clocks(20_400, &rom); // 255 samples -> still busy
        assert!(chip.busy());
        chip.step_clocks(80, &rom); // 256th sample finishes phrase
        assert!(!chip.busy());
    }
}
