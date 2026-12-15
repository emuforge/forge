//! Ricoh RF5C68 and RF5C164 8-channel 8-bit stereo PCM synthesizers.
//!
//! Features:
//! - 8 independent channels with per-channel `ENV` (8-bit volume), `PAN` (4-bit L / 4-bit R),
//!   16-bit `FD` (`5.11` fixed-point frequency step), 16-bit `LS` (loop start address), and
//!   8-bit `ST` (256-byte aligned start address);
//! - Internal 64 KiB wave RAM accessible both through the bank-switched 4 KiB window (`WB` in
//!   control register `$07`) and directly (`read_wave_ram`/`write_wave_ram`/`wave_ram`);
//! - 8-bit sign-magnitude sample decoding (bit 7 = 1 positive, bit 7 = 0 negative) with `0xFF`
//!   loop sentinel jumping immediately to the channel's 16-bit `LS` address;
//! - Active-low channel on/off mask register `$08` (reloading `ST << 8` on OFF-to-ON transition)
//!   and master sound enable (`$07` bit 7);
//! - Optional RF5C164 current-address readback registers (`$10..=$1F`);
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`RF68` v1).
//!
//! Sources (facts only): Ricoh *RF5C68A PCM Sound Source Datasheet* and Sega *Mega-CD Hardware
//! Manual (PCM Sound Source RF5C164)*.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Number of hardware PCM channels.
pub const NUM_CHANNELS: usize = 8;

/// Size of the internal wave RAM in bytes (64 KiB).
pub const WAVE_RAM_SIZE: usize = 65_536;

/// Size of one bank-switched wave RAM window in bytes (4 KiB).
pub const WAVE_BANK_SIZE: usize = 4_096;

/// Sentinel byte in wave RAM triggering an immediate jump to the channel's `LS` loop address.
pub const LOOP_MARKER: u8 = 0xFF;

/// Mask for the 27-bit (`16.11`) fixed-point wave RAM address accumulator.
const ADDR_MASK: u32 = 0x07FF_FFFF;

/// Decodes an 8-bit RF5C68 sign-magnitude sample byte (assuming it is not [`LOOP_MARKER`]).
///
/// Bit 7 = `1` is positive (`+0..=+126`), bit 7 = `0` is negative (`-0..=-127`).
#[inline]
#[must_use]
pub const fn decode_sign_magnitude(byte: u8) -> i32 {
    let mag = (byte & 0x7F) as i32;
    if (byte & 0x80) != 0 { mag } else { -mag }
}

/// State of one of the 8 Ricoh RF5C68 / RF5C164 PCM channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rf5cChannel {
    /// Envelope / volume register (`$00`, `0x00` = silent, `0xFF` = max).
    pub env: u8,
    /// Stereo pan register (`$01`, bits `3..0` = left `0..=15`, bits `7..4` = right `0..=15`).
    pub pan: u8,
    /// 16-bit `5.11` fixed-point frequency step (`$02` low, `$03` high).
    pub fd: u16,
    /// 16-bit wave RAM loop start address (`$04` low, `$05` high).
    pub ls: u16,
    /// 8-bit wave RAM start page (`$06`; start byte address is `(st as u16) << 8`).
    pub st: u8,
    /// Current 27-bit (`16.11`) fixed-point wave RAM address accumulator.
    pub addr: u32,
}

impl Default for Rf5cChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Rf5cChannel {
    /// Creates a freshly reset channel.
    #[must_use]
    pub const fn new() -> Self {
        Self { env: 0, pan: 0, fd: 0, ls: 0, st: 0, addr: 0 }
    }

    /// Returns the current 16-bit integer byte address inside the 64 KiB wave RAM.
    #[must_use]
    pub const fn current_byte_addr(&self) -> u16 {
        ((self.addr >> 11) & 0xFFFF) as u16
    }

    /// Returns the 4-bit left pan gain (`0..=15`, low nibble of `PAN`).
    #[must_use]
    pub const fn pan_left(&self) -> u8 {
        self.pan & 0x0F
    }

    /// Returns the 4-bit right pan gain (`0..=15`, high nibble of `PAN`).
    #[must_use]
    pub const fn pan_right(&self) -> u8 {
        self.pan >> 4
    }
}

/// Ricoh RF5C68 / RF5C164 8-channel 8-bit stereo PCM synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rf5c68 {
    /// Eight independent PCM channels.
    pub channels: [Rf5cChannel; NUM_CHANNELS],
    /// Internal 64 KiB wave RAM (heap-boxed once at construction; zero per-sample allocations).
    wave_ram: Box<[u8; WAVE_RAM_SIZE]>,
    /// Master sound enable (`$07` bit 7; `false` halts playback and outputs silence).
    pub sound_on: bool,
    /// Active channel bank (`CB`, `0..=7`) selected by `$07` when bit 6 (`MOD`) is `1`.
    pub channel_bank: u8,
    /// Active 4 KiB wave RAM bank (`WB`, `0..=15`) selected by `$07` when bit 6 (`MOD`) is `0`.
    pub wave_bank: u8,
    /// Active-low channel on/off register (`$08`): bit `i` = `0` ON, `1` OFF.
    pub channel_disable: u8,
    /// Most recently generated stereo sample `(left, right)`.
    pub last_sample: (i16, i16),
}

impl Default for Rf5c68 {
    fn default() -> Self {
        Self::new()
    }
}

impl Rf5c68 {
    /// Creates a freshly reset RF5C68/RF5C164 with zeroed 64 KiB wave RAM and all channels off.
    #[must_use]
    pub fn new() -> Self {
        Self {
            channels: core::array::from_fn(|_| Rf5cChannel::new()),
            wave_ram: Box::new([0u8; WAVE_RAM_SIZE]),
            sound_on: false,
            channel_bank: 0,
            wave_bank: 0,
            channel_disable: 0xFF,
            last_sample: (0, 0),
        }
    }

    /// Resets all channels, control registers, and clears the 64 KiB internal wave RAM.
    pub fn reset(&mut self) {
        for ch in &mut self.channels {
            *ch = Rf5cChannel::new();
        }
        self.wave_ram.fill(0);
        self.sound_on = false;
        self.channel_bank = 0;
        self.wave_bank = 0;
        self.channel_disable = 0xFF;
        self.last_sample = (0, 0);
    }

    /// Writes a control register (`$00..=$08`).
    ///
    /// - `$00`: `ENV` for selected channel `channel_bank`
    /// - `$01`: `PAN` for selected channel `channel_bank`
    /// - `$02`: `FDL` (frequency step low byte)
    /// - `$03`: `FDH` (frequency step high byte)
    /// - `$04`: `LSL` (loop start low byte)
    /// - `$05`: `LSH` (loop start high byte)
    /// - `$06`: `ST` (start page high byte)
    /// - `$07`: `CTRL` (bit 7 = sound enable, bit 6 = `1` select channel `0..7` / `0` select
    ///   4 KiB wave bank `0..15`)
    /// - `$08`: `CD` (active-low channel mask: `0` = ON, `1` = OFF; OFF->ON reloads `ST << 8`)
    pub fn write_reg(&mut self, addr: u8, val: u8) {
        let cb = usize::from(self.channel_bank & 0x07);
        match addr {
            0x00 => self.channels[cb].env = val,
            0x01 => self.channels[cb].pan = val,
            0x02 => {
                self.channels[cb].fd = (self.channels[cb].fd & 0xFF00) | u16::from(val);
            }
            0x03 => {
                self.channels[cb].fd = (self.channels[cb].fd & 0x00FF) | (u16::from(val) << 8);
            }
            0x04 => {
                self.channels[cb].ls = (self.channels[cb].ls & 0xFF00) | u16::from(val);
            }
            0x05 => {
                self.channels[cb].ls = (self.channels[cb].ls & 0x00FF) | (u16::from(val) << 8);
            }
            0x06 => self.channels[cb].st = val,
            0x07 => {
                self.sound_on = (val & 0x80) != 0;
                if (val & 0x40) != 0 {
                    self.channel_bank = val & 0x07;
                } else {
                    self.wave_bank = val & 0x0F;
                }
            }
            0x08 => {
                let prev = self.channel_disable;
                self.channel_disable = val;
                for (i, ch) in self.channels.iter_mut().enumerate() {
                    let bit = 1u8 << i;
                    let was_off = (prev & bit) != 0;
                    let now_on = (val & bit) == 0;
                    if was_off && now_on {
                        ch.addr = u32::from(ch.st) << 19;
                    }
                }
            }
            _ => {}
        }
    }

    /// Reads a register. Supports RF5C164 channel address readback at `$10..=$1F` (low byte at
    /// `$10 + 2*ch`, high byte at `$11 + 2*ch`) and returns `0xFF` for write-only registers.
    #[must_use]
    pub fn read_reg(&self, addr: u8) -> u8 {
        if (0x10..=0x1F).contains(&addr) {
            let ch = usize::from((addr - 0x10) >> 1);
            let cur = self.channels[ch].current_byte_addr();
            if (addr & 1) == 0 { (cur & 0xFF) as u8 } else { (cur >> 8) as u8 }
        } else {
            0xFF
        }
    }

    /// Reads a byte through the active 4 KiB bank-switched wave RAM window (`offset & 0x0FFF`).
    #[must_use]
    pub fn read_wave_window(&self, offset: u16) -> u8 {
        let addr = (usize::from(self.wave_bank & 0x0F) << 12) | usize::from(offset & 0x0FFF);
        self.wave_ram[addr]
    }

    /// Writes a byte through the active 4 KiB bank-switched wave RAM window (`offset & 0x0FFF`).
    pub fn write_wave_window(&mut self, offset: u16, val: u8) {
        let addr = (usize::from(self.wave_bank & 0x0F) << 12) | usize::from(offset & 0x0FFF);
        self.wave_ram[addr] = val;
    }

    /// Reads a byte directly from the 64 KiB internal wave RAM at `addr`.
    #[must_use]
    pub fn read_wave_ram(&self, addr: u16) -> u8 {
        self.wave_ram[usize::from(addr)]
    }

    /// Writes a byte directly to the 64 KiB internal wave RAM at `addr`.
    pub fn write_wave_ram(&mut self, addr: u16, val: u8) {
        self.wave_ram[usize::from(addr)] = val;
    }

    /// Returns a shared slice of the entire 64 KiB internal wave RAM.
    #[must_use]
    pub fn wave_ram(&self) -> &[u8; WAVE_RAM_SIZE] {
        &self.wave_ram
    }

    /// Returns a mutable slice of the entire 64 KiB internal wave RAM.
    pub fn wave_ram_mut(&mut self) -> &mut [u8; WAVE_RAM_SIZE] {
        &mut self.wave_ram
    }

    /// Returns `true` if channel `ch` (`0..8`) is enabled in register `$08` (active-low bit = 0).
    #[must_use]
    pub fn is_channel_on(&self, ch: usize) -> bool {
        ch < NUM_CHANNELS && (self.channel_disable & (1 << ch)) == 0
    }

    /// Returns the active-high bitmask of enabled channels (`!channel_disable`).
    #[must_use]
    pub const fn active_channel_mask(&self) -> u8 {
        !self.channel_disable
    }

    /// Returns the most recently generated stereo output sample `(left, right)`.
    #[must_use]
    pub const fn output(&self) -> (i16, i16) {
        self.last_sample
    }

    /// Advances all 8 channels by one sample period and returns the stereo `(left, right)` mix.
    pub fn step_sample(&mut self) -> (i16, i16) {
        if !self.sound_on {
            self.last_sample = (0, 0);
            return (0, 0);
        }

        let mut left_mix: i32 = 0;
        let mut right_mix: i32 = 0;

        for (i, ch) in self.channels.iter_mut().enumerate() {
            if (self.channel_disable & (1 << i)) != 0 {
                continue;
            }

            let mut byte = self.wave_ram[((ch.addr >> 11) & 0xFFFF) as usize];
            if byte == LOOP_MARKER {
                ch.addr = u32::from(ch.ls) << 11;
                byte = self.wave_ram[usize::from(ch.ls)];
                if byte == LOOP_MARKER {
                    // Loop target itself is 0xFF (one-shot silence sentinel): emit 0 safely.
                    continue;
                }
            }

            let pcm = decode_sign_magnitude(byte);
            let env = i32::from(ch.env);
            let l_pan = i32::from(ch.pan & 0x0F);
            let r_pan = i32::from(ch.pan >> 4);
            let scaled = pcm * env;
            left_mix += scaled * l_pan;
            right_mix += scaled * r_pan;

            ch.addr = ch.addr.wrapping_add(u32::from(ch.fd)) & ADDR_MASK;
        }

        // 8 channels * 127 * 255 * 15 = 3,886,200; >> 7 = 30,360 fits cleanly in i16.
        let left = (left_mix >> 7).clamp(-32768, 32767) as i16;
        let right = (right_mix >> 7).clamp(-32768, 32767) as i16;
        self.last_sample = (left, right);
        (left, right)
    }

    /// Advances all 8 channels by one sample period and returns a mono downmix `(L + R) / 2`.
    pub fn step_sample_mono(&mut self) -> i16 {
        let (l, r) = self.step_sample();
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }
}

impl Stateful for Rf5c68 {
    /// Section `RF68`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"RF68", 1, |io, _| {
            self.sound_on.state(io);
            self.channel_bank.state(io);
            self.wave_bank.state(io);
            self.channel_disable.state(io);
            self.last_sample.0.state(io);
            self.last_sample.1.state(io);
            for ch in &mut self.channels {
                ch.env.state(io);
                ch.pan.state(io);
                ch.fd.state(io);
                ch.ls.state(io);
                ch.st.state(io);
                ch.addr.state(io);
            }
            io.bytes(&mut *self.wave_ram);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_magnitude_decoding_matches_ricoh_polarity() {
        assert_eq!(decode_sign_magnitude(0x80), 0);
        assert_eq!(decode_sign_magnitude(0x81), 1);
        assert_eq!(decode_sign_magnitude(0xFE), 126);
        assert_eq!(decode_sign_magnitude(0x00), 0);
        assert_eq!(decode_sign_magnitude(0x01), -1);
        assert_eq!(decode_sign_magnitude(0x7F), -127);
    }

    #[test]
    fn bank_switched_4k_window_maps_to_64k_wave_ram() {
        let mut chip = Rf5c68::new();
        for bank in 0..16u8 {
            // $07 bit 6 = 0 selects wave bank WB.
            chip.write_reg(0x07, bank);
            chip.write_wave_window(0x0123, bank.wrapping_mul(11));
            let expected_addr = (u16::from(bank) << 12) | 0x0123;
            assert_eq!(chip.read_wave_ram(expected_addr), bank.wrapping_mul(11));
            assert_eq!(chip.read_wave_window(0x0123), bank.wrapping_mul(11));
        }

        // Direct writes are visible through the matching 4 KiB window.
        chip.write_wave_ram(0x5ABC, 0x99);
        chip.write_reg(0x07, 0x05);
        assert_eq!(chip.read_wave_window(0x0ABC), 0x99);
    }

    #[test]
    fn playback_env_pan_frequency_step_and_0xff_loop_marker() {
        let mut chip = Rf5c68::new();

        // Populate wave RAM at 0x0200: [+100, -100, LOOP_MARKER] with loop start at 0x0200.
        chip.write_wave_ram(0x0200, 0x80 | 100);
        chip.write_wave_ram(0x0201, 100); // negative -100
        chip.write_wave_ram(0x0202, LOOP_MARKER);

        // Select channel 2 ($07: sound_on=1 | channel_select=1 | ch=2 = 0xC2).
        chip.write_reg(0x07, 0xC2);
        chip.write_reg(0x00, 0x80); // ENV = 128
        chip.write_reg(0x01, 0x4F); // PAN: R=4, L=15
        chip.write_reg(0x02, 0x00); // FDL = 0x00
        chip.write_reg(0x03, 0x08); // FDH = 0x08 -> FD = 0x0800 = 1.0 byte/sample in 5.11
        chip.write_reg(0x04, 0x00); // LSL = 0x00
        chip.write_reg(0x05, 0x02); // LSH = 0x02 -> LS = 0x0200
        chip.write_reg(0x06, 0x02); // ST = 0x02 -> start = 0x0200

        // Enable channel 2 only ($08: bit 2 = 0 -> 0xFB).
        chip.write_reg(0x08, 0xFB);
        assert!(chip.is_channel_on(2));
        assert_eq!(chip.active_channel_mask(), 0x04);
        assert_eq!(chip.read_reg(0x14), 0x00);
        assert_eq!(chip.read_reg(0x15), 0x02);

        // Step 0: reads 0x0200 (+100).
        let (l0, r0) = chip.step_sample();
        assert_eq!(l0, ((100 * 128 * 15) >> 7) as i16);
        assert_eq!(r0, ((100 * 128 * 4) >> 7) as i16);

        // Step 1: reads 0x0201 (-100).
        let (l1, r1) = chip.step_sample();
        assert_eq!(l1, ((-100 * 128 * 15) >> 7) as i16);
        assert_eq!(r1, ((-100 * 128 * 4) >> 7) as i16);

        // Step 2: hits 0xFF at 0x0202 -> jumps immediately to LS (0x0200) and plays +100!
        let (l2, r2) = chip.step_sample();
        assert_eq!((l2, r2), (l0, r0));
        assert_eq!(chip.channels[2].current_byte_addr(), 0x0201);

        // Step 3: plays 0x0201 (-100) again.
        assert_eq!(chip.step_sample(), (l1, r1));
    }

    #[test]
    fn oneshot_loop_onto_0xff_and_sound_off_emit_silence() {
        let mut chip = Rf5c68::new();
        chip.write_wave_ram(0x0100, 0x80 | 64);
        chip.write_wave_ram(0x0101, LOOP_MARKER);

        chip.write_reg(0x07, 0xC0); // sound_on=1, ch0
        chip.write_reg(0x00, 0xFF);
        chip.write_reg(0x01, 0xFF);
        chip.write_reg(0x02, 0x00);
        chip.write_reg(0x03, 0x08); // 1.0 byte/sample
        chip.write_reg(0x04, 0x01); // LS = 0x0101 (points to 0xFF sentinel!)
        chip.write_reg(0x05, 0x01);
        chip.write_reg(0x06, 0x01); // ST = 0x0100
        chip.write_reg(0x08, 0xFE); // ch0 ON

        let (l, r) = chip.step_sample();
        assert!(l > 0 && l == r);

        // Next steps hit 0xFF, jump to LS (0xFF), and emit clean silence without hanging.
        for _ in 0..5 {
            assert_eq!(chip.step_sample(), (0, 0));
        }

        // Turning sound_on off ($07 bit 7 = 0) halts all channels immediately.
        chip.write_reg(0x08, 0xFF);
        chip.write_reg(0x08, 0xFE);
        chip.write_reg(0x07, 0x40); // sound_on = 0
        assert_eq!(chip.step_sample(), (0, 0));
        assert_eq!(chip.channels[0].current_byte_addr(), 0x0100);
    }

    #[test]
    fn fractional_step_addr_wrap_all_8_channels_and_cd_no_retrigger() {
        let mut chip = Rf5c68::new();
        chip.write_wave_ram(0xFFFE, 0x80 | 50);
        chip.write_wave_ram(0xFFFF, 0x80 | 100);
        chip.write_wave_ram(0x0000, 50); // -50 after 64 KiB wraparound

        // Channel 0: FD = 0x0400 (0.5 byte/sample), starting at 0xFF00 -> manually set to 0xFFFE.
        chip.write_reg(0x07, 0xC0);
        chip.write_reg(0x00, 0xFF);
        chip.write_reg(0x01, 0xFF);
        chip.write_reg(0x02, 0x00);
        chip.write_reg(0x03, 0x04); // 0.5 byte/sample
        chip.write_reg(0x06, 0xFF);
        chip.write_reg(0x08, 0xFE);
        chip.channels[0].addr = 0xFFFE << 11;

        // Rewriting $08 while ch0 stays ON (0 -> 0) must NOT reset ch0.addr.
        chip.write_reg(0x08, 0xFE);
        assert_eq!(chip.channels[0].current_byte_addr(), 0xFFFE);

        // Two steps at 0xFFFE (+50), two at 0xFFFF (+100), then wraps to 0x0000 (-50).
        let s0 = chip.step_sample();
        let s1 = chip.step_sample();
        assert_eq!(s0, s1);
        assert!(s0.0 > 0);
        let s2 = chip.step_sample();
        let s3 = chip.step_sample();
        assert_eq!(s2, s3);
        assert!(s2.0 > s0.0);
        let s4 = chip.step_sample();
        assert!(s4.0 < 0);
        assert_eq!(chip.channels[0].current_byte_addr(), 0x0000);

        // All 8 channels at max amplitude mix without overflowing i16.
        chip.reset();
        chip.write_wave_ram(0x0000, 0xFE); // +126
        chip.write_wave_ram(0x0001, LOOP_MARKER);
        for ch in 0..8u8 {
            chip.write_reg(0x07, 0xC0 | ch);
            chip.write_reg(0x00, 0xFF);
            chip.write_reg(0x01, 0xFF);
            chip.write_reg(0x02, 0x00);
            chip.write_reg(0x03, 0x08);
            chip.write_reg(0x04, 0x00);
            chip.write_reg(0x05, 0x00);
            chip.write_reg(0x06, 0x00);
        }
        chip.write_reg(0x08, 0x00);
        let (l, r) = chip.step_sample();
        assert_eq!(l, r);
        assert_eq!(l, ((8 * 126 * 255 * 15) >> 7) as i16);
        assert_eq!(chip.step_sample_mono(), l);
    }

    #[test]
    fn state_roundtrip_and_layout_pin() {
        let mut chip = Rf5c68::new();
        for i in 0..64u16 {
            let v = if (i & 1) == 0 { 0x80 | ((i as u8) + 20) } else { (i as u8) + 10 };
            chip.write_wave_ram(0x0400 + i, v);
        }
        chip.write_wave_ram(0x0440, LOOP_MARKER);

        chip.write_reg(0x07, 0xC5); // sound_on=1, ch5
        chip.write_reg(0x00, 0xC0);
        chip.write_reg(0x01, 0xAF);
        chip.write_reg(0x02, 0x33);
        chip.write_reg(0x03, 0x04);
        chip.write_reg(0x04, 0x00);
        chip.write_reg(0x05, 0x04);
        chip.write_reg(0x06, 0x04);
        chip.write_reg(0x08, !(1 << 5));

        for _ in 0..9 {
            chip.step_sample();
        }

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Rf5c68::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, chip);

        for i in 0..20 {
            assert_eq!(chip.step_sample(), restored.step_sample(), "sample {i}");
        }

        let mut probe = StateIo::probe();
        Rf5c68::new().state(&mut probe);
        assert_eq!(
            probe.shape(),
            "RF68v1{1,1,1,1,2,2,1,1,2,2,1,4,1,1,2,2,1,4,1,1,2,2,1,4,1,1,2,2,1,4,1,1,2,2,1,4,1,1,2,2,1,4,1,1,2,2,1,4,1,1,2,2,1,4,65536,}"
        );
        assert_eq!(probe.shape_hash(), 16_689_998_037_211_006_895);
    }

    #[test]
    fn measured_loop_pitch_matches_5_11_fd_rate() {
        // 64-byte single-cycle sign-magnitude sine wave at 0x0100..0x013F with 0xFF loop sentinel at 0x0140.
        // At Mega-CD RF5C164 native rate 12.5 MHz / 384 = 32,552.083 Hz:
        // FD = 0x0800 (1.0 byte/sample) -> 32,552.083 / 64 = 508.63 Hz.
        // FD = 0x06E8 (~0.8633 byte/sample) -> 439.09 Hz.
        let native_hz = 12_500_000.0 / 384.0;
        for fd in [0x0800u16, 0x06E8u16, 0x0400u16] {
            let mut chip = Rf5c68::new();
            for i in 0..64u16 {
                let s = ((f64::from(i) * std::f64::consts::TAU) / 64.0).sin();
                let mag = (s.abs() * 100.0).round() as u8;
                let encoded = if s >= 0.0 { 0x80 | mag } else { mag };
                chip.write_wave_ram(0x0100 + i, encoded);
            }
            chip.write_wave_ram(0x0140, LOOP_MARKER);

            chip.write_reg(0x07, 0xC0); // sound_on=1, ch0
            chip.write_reg(0x00, 0xFF);
            chip.write_reg(0x01, 0xFF);
            chip.write_reg(0x02, (fd & 0xFF) as u8);
            chip.write_reg(0x03, (fd >> 8) as u8);
            chip.write_reg(0x04, 0x00);
            chip.write_reg(0x05, 0x01); // LS = 0x0100
            chip.write_reg(0x06, 0x01); // ST = 0x0100
            chip.write_reg(0x08, 0xFE); // ch0 ON

            let samples: Vec<i16> = (0..4096).map(|_| chip.step_sample().0).collect();
            let mut crossings = Vec::new();
            for i in 65..samples.len() {
                if samples[i - 1] <= 0 && samples[i] > 0 {
                    let frac = f64::from(-samples[i - 1])
                        / f64::from(i32::from(samples[i]) - i32::from(samples[i - 1]));
                    crossings.push((i - 1) as f64 + frac);
                }
            }
            assert!(crossings.len() >= 10);
            let measured = ((crossings.len() - 1) as f64) * native_hz
                / (crossings.last().unwrap() - crossings[0]);
            let expected = native_hz * (f64::from(fd) / 2048.0) / 64.0;
            assert!(
                (measured - expected).abs() / expected < 0.02,
                "RF5C68 FD=0x{fd:04X}: measured {measured:.2} Hz, expected {expected:.2} Hz"
            );
        }
    }
}
