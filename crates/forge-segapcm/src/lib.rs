//! SegaPCM (Sega custom IC 315-5218) 16-channel 8-bit stereo PCM synthesizer.
//!
//! Features:
//! - 16 independent channels configured via a 256-byte dual-block register RAM (`0x00..=0x7F`
//!   low parameter block and `0x80..=0xFF` high address/control block, 8 bytes per channel);
//! - Configurable external ROM bank shift and mask (`BankConfig`) supporting System 16 / Space
//!   Harrier (`BANK_256`), OutRun / X-Board (`BANK_512`), Y-Board (`BANK_12M`), and 1 MiB
//!   (`BANK_1M`) board wirings;
//! - 8-bit unsigned-to-signed PCM (`sample - 128`) with 24-bit (`16.8`) fixed-point phase
//!   accumulator and 8-bit frequency delta;
//! - Hardware end-page check, 16-bit loop address reload, and loop-disable flag;
//! - Independent 7-bit left and right channel volumes (`0..=127`);
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`SPCM` v1).
//!
//! Sources (facts only): Sega *315-5218* hardware register map and arcade PCB schematics
//! (System 16, OutRun, X-Board, Y-Board).

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Number of hardware PCM channels.
pub const NUM_CHANNELS: usize = 16;

/// Size of the internal channel register RAM in bytes.
pub const RAM_SIZE: usize = 256;

/// Channel control bit 0 (`0x01`): when set, the channel is disabled/stopped.
pub const FLAG_DISABLE: u8 = 0x01;

/// Channel control bit 1 (`0x02`): when set, looping is disabled and the channel stops at end.
pub const FLAG_NO_LOOP: u8 = 0x02;

/// External sample ROM banking wiring (`(flags & bank_mask) << bank_shift`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankConfig {
    /// Left shift applied to `(flags & bank_mask)` to form the upper ROM address bits.
    pub bank_shift: u8,
    /// Bitmask of bank-select bits inside channel control register `0x86 + ch * 8`.
    pub bank_mask: u8,
}

impl BankConfig {
    /// Unbanked flat 64 KiB sample ROM.
    pub const UNBANKED: Self = Self { bank_shift: 0, bank_mask: 0x00 };

    /// 256 KiB wiring (8 x 32 KiB banks; Space Harrier, Hang-On, System 16).
    pub const BANK_256: Self = Self { bank_shift: 11, bank_mask: 0x70 };

    /// 512 KiB wiring (8 x 64 KiB banks; OutRun, Super Hang-On, X-Board).
    pub const BANK_512: Self = Self { bank_shift: 12, bank_mask: 0x70 };

    /// 1 MiB wiring (16 x 64 KiB banks).
    pub const BANK_1M: Self = Self { bank_shift: 12, bank_mask: 0xF0 };

    /// Y-Board / 12M wiring (`bank_shift = 13`, `bank_mask = 0x70`).
    pub const BANK_12M: Self = Self { bank_shift: 13, bank_mask: 0x70 };

    /// Creates a custom banking configuration.
    #[must_use]
    pub const fn new(bank_shift: u8, bank_mask: u8) -> Self {
        Self { bank_shift, bank_mask }
    }

    /// Computes the within-bank address mask (`0x7FFF` for 32 KiB banks, `0xFFFF` for 64 KiB+).
    #[must_use]
    pub const fn addr_mask(&self) -> u32 {
        if self.bank_mask == 0 {
            return 0xFFFF;
        }
        let lsb = self.bank_mask.trailing_zeros();
        let bit = lsb + (self.bank_shift as u32);
        if bit >= 16 { 0xFFFF } else { (1u32 << bit) - 1 }
    }

    /// Computes the full external ROM byte address for a channel control byte `flags` and
    /// 16-bit within-bank byte offset `byte_addr`.
    #[must_use]
    pub const fn rom_address(&self, flags: u8, byte_addr: u16) -> u32 {
        let bank = ((flags & self.bank_mask) as u32) << self.bank_shift;
        bank | ((byte_addr as u32) & self.addr_mask())
    }
}

impl Default for BankConfig {
    fn default() -> Self {
        Self::BANK_512
    }
}

/// SegaPCM (315-5218) 16-channel 8-bit stereo PCM synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegaPcm {
    /// 256-byte channel register RAM (`0x00..=0x7F` low blocks, `0x80..=0xFF` high blocks).
    pub ram: [u8; RAM_SIZE],
    /// Internal 8-bit fractional phase accumulator for each of the 16 channels.
    pub low_frac: [u8; NUM_CHANNELS],
    /// External sample ROM banking configuration.
    pub bank_config: BankConfig,
    /// Most recently generated stereo output sample `(left, right)`.
    pub last_sample: (i16, i16),
}

impl Default for SegaPcm {
    fn default() -> Self {
        Self::new(BankConfig::BANK_512)
    }
}

impl SegaPcm {
    /// Creates a freshly reset SegaPCM with all 16 channels disabled (`0xFF` register RAM).
    #[must_use]
    pub const fn new(bank_config: BankConfig) -> Self {
        Self {
            ram: [0xFF; RAM_SIZE],
            low_frac: [0; NUM_CHANNELS],
            bank_config,
            last_sample: (0, 0),
        }
    }

    /// Resets register RAM (all channels disabled), fractional accumulators, and output while
    /// preserving `bank_config`.
    pub fn reset(&mut self) {
        self.ram = [0xFF; RAM_SIZE];
        self.low_frac = [0; NUM_CHANNELS];
        self.last_sample = (0, 0);
    }

    /// Updates the external ROM bank shift and mask configuration.
    pub fn set_bank_config(&mut self, config: BankConfig) {
        self.bank_config = config;
    }

    /// Returns the active [`BankConfig`].
    #[must_use]
    pub const fn bank_config(&self) -> BankConfig {
        self.bank_config
    }

    /// Reads a byte from the 256-byte internal register RAM.
    #[must_use]
    pub fn read_ram(&self, addr: u8) -> u8 {
        self.ram[usize::from(addr)]
    }

    /// Writes a byte to the 256-byte internal register RAM.
    ///
    /// Writing a channel's current address bytes (`0x84 + ch*8`, `0x85 + ch*8`) clears its
    /// fractional sub-byte accumulator so playback starts cleanly aligned.
    pub fn write_ram(&mut self, addr: u8, val: u8) {
        self.ram[usize::from(addr)] = val;
        if addr >= 0x80 {
            let slot = addr & 0x07;
            if slot == 4 || slot == 5 {
                let ch = usize::from((addr - 0x80) >> 3);
                self.low_frac[ch] = 0;
            }
        }
    }

    /// Returns a shared reference to the 256-byte register RAM.
    #[must_use]
    pub const fn ram(&self) -> &[u8; RAM_SIZE] {
        &self.ram
    }

    /// Returns a mutable reference to the 256-byte register RAM.
    pub fn ram_mut(&mut self) -> &mut [u8; RAM_SIZE] {
        &mut self.ram
    }

    /// Returns `true` if channel `ch` (`0..16`) is currently enabled (bit 0 of control byte = 0).
    #[must_use]
    pub fn is_channel_active(&self, ch: usize) -> bool {
        ch < NUM_CHANNELS && (self.ram[0x80 + ch * 8 + 6] & FLAG_DISABLE) == 0
    }

    /// Returns a 16-bit bitmask of active channels (bit `ch` = 1 if channel `ch` is playing).
    #[must_use]
    pub fn active_channel_mask(&self) -> u16 {
        let mut mask = 0u16;
        for ch in 0..NUM_CHANNELS {
            if (self.ram[0x80 + ch * 8 + 6] & FLAG_DISABLE) == 0 {
                mask |= 1 << ch;
            }
        }
        mask
    }

    /// Returns the most recently generated stereo output sample `(left, right)`.
    #[must_use]
    pub const fn output(&self) -> (i16, i16) {
        self.last_sample
    }

    /// Advances all 16 channels by one sample period using `rom` and returns `(left, right)`.
    pub fn step_sample(&mut self, rom: &[u8]) -> (i16, i16) {
        let mut left_mix: i32 = 0;
        let mut right_mix: i32 = 0;

        for ch in 0..NUM_CHANNELS {
            let low = ch * 8;
            let high = 0x80 + ch * 8;
            let flags = self.ram[high + 6];
            if (flags & FLAG_DISABLE) != 0 {
                continue;
            }

            let mut addr = (u32::from(self.ram[high + 5]) << 16)
                | (u32::from(self.ram[high + 4]) << 8)
                | u32::from(self.low_frac[ch]);
            let end_page = u32::from(self.ram[low + 6]);

            // Check if already past end page before fetching.
            if (addr >> 16) > end_page {
                if (flags & FLAG_NO_LOOP) != 0 {
                    self.ram[high + 6] = flags | FLAG_DISABLE;
                    continue;
                }
                let loop_addr =
                    (u32::from(self.ram[low + 5]) << 16) | (u32::from(self.ram[low + 4]) << 8);
                if (loop_addr >> 16) > end_page {
                    self.ram[high + 6] = flags | FLAG_DISABLE;
                    continue;
                }
                addr = loop_addr | (addr & 0xFF);
            }

            let byte_addr = ((addr >> 8) & 0xFFFF) as u16;
            let rom_addr = self.bank_config.rom_address(flags, byte_addr) as usize;
            let raw = if rom.is_empty() {
                0x80
            } else if rom_addr < rom.len() {
                rom[rom_addr]
            } else {
                rom[rom_addr % rom.len()]
            };

            let pcm = i32::from(raw) - 128;
            let lvol = i32::from(self.ram[low + 2] & 0x7F);
            let rvol = i32::from(self.ram[low + 3] & 0x7F);
            left_mix += pcm * lvol;
            right_mix += pcm * rvol;

            // Advance 16.8 phase accumulator by 8-bit frequency delta.
            let delta = u32::from(self.ram[low + 7]);
            addr = addr.wrapping_add(delta);

            if (addr >> 16) > end_page {
                if (flags & FLAG_NO_LOOP) != 0 {
                    self.ram[high + 6] = flags | FLAG_DISABLE;
                    self.low_frac[ch] = 0;
                    continue;
                }
                let loop_addr =
                    (u32::from(self.ram[low + 5]) << 16) | (u32::from(self.ram[low + 4]) << 8);
                if (loop_addr >> 16) > end_page {
                    self.ram[high + 6] = flags | FLAG_DISABLE;
                    self.low_frac[ch] = 0;
                    continue;
                }
                addr = loop_addr | (addr & 0xFF);
            }

            self.low_frac[ch] = (addr & 0xFF) as u8;
            self.ram[high + 4] = ((addr >> 8) & 0xFF) as u8;
            self.ram[high + 5] = ((addr >> 16) & 0xFF) as u8;
        }

        // 16 channels * (-128..=127) * (0..=127) fits in i16 after >> 3 without clipping.
        let left = (left_mix >> 3).clamp(-32768, 32767) as i16;
        let right = (right_mix >> 3).clamp(-32768, 32767) as i16;
        self.last_sample = (left, right);
        (left, right)
    }

    /// Advances all 16 channels by one sample period and returns a mono downmix `(L + R) / 2`.
    pub fn step_sample_mono(&mut self, rom: &[u8]) -> i16 {
        let (l, r) = self.step_sample(rom);
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }
}

impl Stateful for SegaPcm {
    /// Section `SPCM`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"SPCM", 1, |io, _| {
            io.bytes(&mut self.ram);
            io.bytes(&mut self.low_frac);
            self.bank_config.bank_shift.state(io);
            self.bank_config.bank_mask.state(io);
            self.last_sample.0.state(io);
            self.last_sample.1.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ChannelCfg {
        start: u16,
        loop_addr: u16,
        end_page: u8,
        delta: u8,
        lvol: u8,
        rvol: u8,
        flags: u8,
    }

    fn configure_channel(pcm: &mut SegaPcm, ch: u8, cfg: ChannelCfg) {
        let low = ch * 8;
        let high = 0x80 + ch * 8;
        pcm.write_ram(low + 2, cfg.lvol);
        pcm.write_ram(low + 3, cfg.rvol);
        pcm.write_ram(low + 4, (cfg.loop_addr & 0xFF) as u8);
        pcm.write_ram(low + 5, (cfg.loop_addr >> 8) as u8);
        pcm.write_ram(low + 6, cfg.end_page);
        pcm.write_ram(low + 7, cfg.delta);
        pcm.write_ram(high + 4, (cfg.start & 0xFF) as u8);
        pcm.write_ram(high + 5, (cfg.start >> 8) as u8);
        pcm.write_ram(high + 6, cfg.flags);
    }

    #[test]
    fn bank_configs_compute_expected_rom_addresses() {
        // BANK_256: 32 KiB banks (A15..A17 from flags bits 6..4, offset masked to 0x7FFF).
        assert_eq!(BankConfig::BANK_256.addr_mask(), 0x7FFF);
        assert_eq!(BankConfig::BANK_256.rom_address(0x00, 0x1234), 0x01234);
        assert_eq!(BankConfig::BANK_256.rom_address(0x10, 0x1234), 0x09234);
        assert_eq!(BankConfig::BANK_256.rom_address(0x20, 0x9234), 0x11234);

        // BANK_512: 64 KiB banks (A16..A18 from flags bits 6..4, full 16-bit offset).
        assert_eq!(BankConfig::BANK_512.addr_mask(), 0xFFFF);
        assert_eq!(BankConfig::BANK_512.rom_address(0x30, 0xABCD), 0x3ABCD);

        // BANK_1M: 16 x 64 KiB banks (flags bits 7..4).
        assert_eq!(BankConfig::BANK_1M.rom_address(0xF0, 0x0042), 0xF0042);

        // BANK_12M: Y-Board stride 128 KiB.
        assert_eq!(BankConfig::BANK_12M.rom_address(0x10, 0x0100), 0x20100);
    }

    #[test]
    fn stereo_volumes_unsigned_to_signed_conversion_and_one_shot_stop() {
        let mut rom = vec![0x80u8; 0x200];
        // Fill bytes 0x00FE..=0x00FF with positive +100 (0x80 + 100 = 0xE4).
        rom[0x00FE] = 0x80 + 100;
        rom[0x00FF] = 0x80 + 100;

        let mut pcm = SegaPcm::new(BankConfig::UNBANKED);
        assert_eq!(pcm.active_channel_mask(), 0);

        // Channel 0: start=0x00FE, end_page=0x00, delta=0x80 (0.5 byte/step), L=127, R=32, no-loop.
        configure_channel(
            &mut pcm,
            0,
            ChannelCfg {
                start: 0x00FE,
                loop_addr: 0x0000,
                end_page: 0x00,
                delta: 0x80,
                lvol: 127,
                rvol: 32,
                flags: FLAG_NO_LOOP,
            },
        );
        assert!(pcm.is_channel_active(0));
        assert_eq!(pcm.active_channel_mask(), 0x0001);

        // 4 steps at delta=0x80 advance 2 full bytes (0xFE, 0xFE.5, 0xFF, 0xFF.5 -> 0x0100).
        for step in 0..4 {
            assert!(pcm.is_channel_active(0), "active on step {step}");
            let (l, r) = pcm.step_sample(&rom);
            assert_eq!(l, ((100 * 127) >> 3) as i16);
            assert_eq!(r, ((100 * 32) >> 3) as i16);
        }

        // Channel 0 must now be stopped with FLAG_DISABLE set in RAM.
        assert!(!pcm.is_channel_active(0));
        assert_ne!(pcm.read_ram(0x86) & FLAG_DISABLE, 0);
        assert_eq!(pcm.step_sample(&rom), (0, 0));
    }

    #[test]
    fn loop_reloads_loop_address_and_multi_bank_playback_works() {
        let mut rom = vec![0x80u8; 0x20000]; // 128 KiB (2 banks of 64 KiB)
        // Bank 1 (0x10000): loop region 0x00FE..=0x00FF with alternating -64 and +64.
        rom[0x100FE] = 0x80 - 64;
        rom[0x100FF] = 0x80 + 64;

        let mut pcm = SegaPcm::new(BankConfig::BANK_512);
        // Channel 3 in bank 1 (flags = 0x10), looping enabled (bit 1 = 0), delta = 0xFF (~1/step).
        configure_channel(
            &mut pcm,
            3,
            ChannelCfg {
                start: 0x00FE,
                loop_addr: 0x00FE,
                end_page: 0x00,
                delta: 0xFF,
                lvol: 64,
                rvol: 64,
                flags: 0x10,
            },
        );

        let mut saw_neg = false;
        let mut saw_pos = false;
        for _ in 0..20 {
            let (l, r) = pcm.step_sample(&rom);
            assert_eq!(l, r);
            if l < 0 {
                saw_neg = true;
            }
            if l > 0 {
                saw_pos = true;
            }
            assert!(pcm.is_channel_active(3));
        }
        assert!(saw_neg && saw_pos);
    }

    #[test]
    fn all_16_channels_mix_without_overflow() {
        let rom = vec![0xFFu8; 0x100]; // +127 everywhere
        let mut pcm = SegaPcm::new(BankConfig::UNBANKED);
        for ch in 0..16u8 {
            configure_channel(
                &mut pcm,
                ch,
                ChannelCfg {
                    start: 0x0000,
                    loop_addr: 0x0000,
                    end_page: 0x00,
                    delta: 0x10,
                    lvol: 0x7F,
                    rvol: 0x7F,
                    flags: 0x00,
                },
            );
        }
        assert_eq!(pcm.active_channel_mask(), 0xFFFF);
        let (l, r) = pcm.step_sample(&rom);
        assert_eq!(l, ((16 * 127 * 127) >> 3) as i16);
        assert_eq!(l, r);
        assert_eq!(pcm.step_sample_mono(&rom), l);
    }

    #[test]
    fn end_page_ff_empty_rom_and_invalid_loop_edge_cases() {
        // Full-page end (end_page = 0xFF) stops cleanly when crossing 0xFFFF -> 0x10000.
        let mut rom = vec![0x80u8; 0x10000];
        rom[0xFFFF] = 0x80 + 40;
        let mut pcm = SegaPcm::new(BankConfig::UNBANKED);
        configure_channel(
            &mut pcm,
            0,
            ChannelCfg {
                start: 0xFFFF,
                loop_addr: 0x0000,
                end_page: 0xFF,
                delta: 0xFF,
                lvol: 64,
                rvol: 64,
                flags: FLAG_NO_LOOP,
            },
        );
        let (l, r) = pcm.step_sample(&rom);
        assert_eq!(l, ((40 * 64) >> 3) as i16);
        assert_eq!(l, r);
        assert!(pcm.is_channel_active(0));
        // Second step crosses 0xFFFF.FF + 0xFF -> 0x10000.FE and stops channel.
        pcm.step_sample(&rom);
        assert!(!pcm.is_channel_active(0));

        // Empty ROM returns silence without panicking.
        configure_channel(
            &mut pcm,
            1,
            ChannelCfg {
                start: 0x0000,
                loop_addr: 0x0000,
                end_page: 0x00,
                delta: 0x80,
                lvol: 127,
                rvol: 127,
                flags: 0x00,
            },
        );
        assert_eq!(pcm.step_sample(&[]), (0, 0));

        // Loop address past end_page stops channel safely rather than hanging.
        configure_channel(
            &mut pcm,
            2,
            ChannelCfg {
                start: 0x0100,
                loop_addr: 0x0500,
                end_page: 0x00,
                delta: 0x80,
                lvol: 127,
                rvol: 127,
                flags: 0x00,
            },
        );
        pcm.step_sample(&rom);
        assert!(!pcm.is_channel_active(2));
    }

    #[test]
    fn state_roundtrip_and_layout_pin() {
        let mut rom = vec![0x80u8; 0x400];
        for (i, slot) in rom.iter_mut().enumerate() {
            *slot = ((i.wrapping_mul(17)) & 0xFF) as u8;
        }

        let mut pcm = SegaPcm::new(BankConfig::BANK_256);
        configure_channel(
            &mut pcm,
            0,
            ChannelCfg {
                start: 0x0010,
                loop_addr: 0x0010,
                end_page: 0x01,
                delta: 0x55,
                lvol: 100,
                rvol: 50,
                flags: 0x00,
            },
        );
        configure_channel(
            &mut pcm,
            7,
            ChannelCfg {
                start: 0x0020,
                loop_addr: 0x0020,
                end_page: 0x02,
                delta: 0xC3,
                lvol: 40,
                rvol: 120,
                flags: 0x00,
            },
        );
        for _ in 0..7 {
            pcm.step_sample(&rom);
        }

        let mut io = StateIo::save();
        pcm.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = SegaPcm::new(BankConfig::BANK_12M);
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, pcm);

        for i in 0..20 {
            assert_eq!(pcm.step_sample(&rom), restored.step_sample(&rom), "sample {i}");
        }

        let mut probe = StateIo::probe();
        SegaPcm::default().state(&mut probe);
        assert_eq!(probe.shape(), "SPCMv1{256,16,1,1,2,2,}");
        assert_eq!(probe.shape_hash(), 13_876_655_459_823_274_275);
    }

    #[test]
    fn measured_loop_pitch_matches_16_8_delta_rate() {
        // 256-byte page (0x0000..=0x00FF) containing 4 full sine cycles (64 bytes/cycle).
        // At 31,250 Hz native rate and delta = 0x80 (0.5 byte/sample):
        // f_out = 31,250 * 0.5 / 64 = 244.14 Hz.
        // At delta = 0xE6 (230/256 byte/sample): f_out = 31,250 * (230/256) / 64 = 438.69 Hz.
        let mut rom = vec![0x80u8; 0x100];
        for (i, slot) in rom.iter_mut().enumerate() {
            let s = ((i as f64) * std::f64::consts::TAU / 64.0).sin();
            *slot = (128.0 + s * 100.0).round() as u8;
        }
        let native_hz = 31_250.0;
        for delta in [0x80u8, 0xE6u8] {
            let mut pcm = SegaPcm::new(BankConfig::UNBANKED);
            configure_channel(
                &mut pcm,
                0,
                ChannelCfg {
                    start: 0x0000,
                    loop_addr: 0x0000,
                    end_page: 0x00,
                    delta,
                    lvol: 127,
                    rvol: 127,
                    flags: 0x00,
                },
            );
            let samples: Vec<i16> = (0..4096).map(|_| pcm.step_sample(&rom).0).collect();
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
            let expected = native_hz * (f64::from(delta) / 256.0) / 64.0;
            assert!(
                (measured - expected).abs() / expected < 0.01,
                "SegaPCM delta=0x{delta:02X}: measured {measured:.2} Hz, expected {expected:.2} Hz"
            );
        }
    }
}
