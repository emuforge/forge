//! Clean-room Konami custom arcade sound chip library (`MPL-2.0`, `#![forbid(unsafe_code)]`).
//!
//! Covers all 5 major Konami custom audio ASICs with native-rate synthesis, zero per-sample heap
//! allocations, and `forge-state` savestate serialization:
//! - [`k007232::K007232`]: Dual-channel 7-bit PCM sample player (Haunted Castle, Ajax, Aliens);
//! - [`k053260::K053260`]: 4-channel PCM + 4-bit KADPCM synth with dual-CPU comm latches and ROM
//!   readback (TMNT 2, The Simpsons, Sunset Riders, X-Men, Vendetta, Parodius);
//! - [`k054539::K054539`]: 8-channel 8-bit/16-bit/4-bit DPCM stereo wavetable synth with 16 KiB
//!   reverb RAM, gain/pan tables, and periodic 480 Hz timer IRQ (Mystical Warriors, Violent Storm,
//!   Metamorphic Force, Xexex, Lethal Enforcers);
//! - [`k051649::K051649`]: 5-channel 32-byte wavetable SCC synthesizer (Gradius, Haunted Castle,
//!   City Bomber, MSX);
//! - [`k005289::K005289`]: Dual-channel 12-bit programmable timer wavetable generator (Nemesis,
//!   Bubble System, TwinBee).
//!
//! Sources (facts only): Public Konami arcade hardware documentation, MSX SCC hardware
//! specification, and K053260 silicon decap notes.

#![forbid(unsafe_code)]

pub mod k005289;
pub mod k007232;
pub mod k051649;
pub mod k053260;
pub mod k054539;

pub use k005289::K005289;
pub use k007232::K007232;
pub use k051649::K051649;
pub use k053260::K053260;
pub use k054539::K054539;

/// External sample ROM / wavetable PROM memory interface shared across Konami sample chips.
///
/// Implemented automatically for `[u8]`, `[u8; N]`, `Vec<u8>`, and references, or implement
/// directly for banked arcade sample ROM buses.
pub trait SampleMemory {
    /// Reads one byte from external sample memory at address `addr`.
    fn read_byte(&self, addr: u32) -> u8;
}

impl SampleMemory for [u8] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        if self.is_empty() {
            return 0;
        }
        let a = addr as usize;
        self[if a < self.len() { a } else { a % self.len() }]
    }
}

impl<const N: usize> SampleMemory for [u8; N] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl SampleMemory for Vec<u8> {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl<T: SampleMemory + ?Sized> SampleMemory for &T {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        (**self).read_byte(addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f64::consts::TAU;
    use forge_state::{StateIo, Stateful};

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

    // -------------------------------------------------------------------------
    // 1. K007232 quantitative tests
    // -------------------------------------------------------------------------

    #[test]
    fn k007232_exact_pitch_hz_loop_and_oneshot_stop() {
        // 32-sample 7-bit unsigned sine wave (centered at 64, bit 7 = 0) + 0x80 end marker.
        let wave_len = 32usize;
        let mut rom: Vec<u8> = (0..wave_len)
            .map(|i| {
                let s = (64.0 + 55.0 * (TAU * (i as f64) / (wave_len as f64)).sin()).round();
                (s as u8) & 0x7F
            })
            .collect();
        rom.push(0x80); // End-of-sample marker

        // Test two exact divider values:
        // freq = 0xFC0 -> 4096 - 4032 = 64 -> f_sample = 3,579,545 / (4 * 64) = 13,982.6 Hz
        //                 f_pitch = f_sample / 32 = 436.96 Hz
        // freq = 0xFE0 -> 4096 - 4064 = 32 -> f_sample = 27,965.2 Hz -> f_pitch = 873.91 Hz
        for freq in [0x0FC0u16, 0x0FE0u16] {
            let mut chip = K007232::new();
            chip.write(0x00, (freq & 0xFF) as u8, Some(&rom));
            chip.write(0x01, ((freq >> 8) & 0x0F) as u8, Some(&rom));
            chip.write(0x02, 0, Some(&rom));
            chip.write(0x03, 0, Some(&rom));
            chip.write(0x04, 0, Some(&rom));
            chip.write(0x0C, 0xFF, Some(&rom));
            chip.write(0x0D, 0x01, Some(&rom)); // Enable Ch 0 loop
            chip.write(0x05, 0x00, Some(&rom)); // Key-on Ch 0

            let samples: Vec<i16> = (0..4096).map(|_| chip.step_sample(&rom)).collect();
            let measured = measure_zero_crossing_hz(&samples, chip.sample_rate());
            let expected =
                f64::from(chip.clock_hz()) / (4.0 * f64::from(4096 - freq) * (wave_len as f64));
            assert!(
                (measured - expected).abs() < 2.0,
                "K007232 freq={freq:#06X}: expected {expected:.2} Hz, got {measured:.2} Hz"
            );
            assert!(chip.is_playing(0));
        }

        // One-shot stop test: disable loop, play through 32 samples -> hits 0x80 and stops.
        let mut chip = K007232::new();
        chip.write(0x00, 0xE0, Some(&rom));
        chip.write(0x01, 0x0F, Some(&rom)); // 1 sample per native step
        chip.write(0x0D, 0x00, Some(&rom)); // No loop
        chip.write(0x05, 0x00, Some(&rom));
        assert!(chip.is_playing(0));
        for _ in 0..40 {
            let _ = chip.step_sample(&rom);
        }
        assert!(!chip.is_playing(0), "K007232 failed to stop at 0x80 end marker");
        assert_eq!(chip.step_sample_stereo(&rom), (0, 0));
    }

    #[test]
    fn k007232_bank_switch_stereo_volume_and_savestate() {
        let mut rom = vec![0x80u8; 0x40000];
        // Bank 0: quiet positive (+16 -> 80), Bank 1 (offset 0x20000): loud positive (+50 -> 114).
        rom[0..16].fill(64 + 16);
        rom[0x20000..0x20010].fill(64 + 50);

        let mut chip = K007232::new();
        chip.set_bank(0x20000, 0);
        chip.set_volume(0, 15, 0); // Full left only
        chip.write(0x00, 0xC0, Some(&rom));
        chip.write(0x01, 0x0F, Some(&rom));
        chip.write(0x0D, 0x01, Some(&rom));
        chip.write(0x05, 0x00, Some(&rom));

        let (l, r) = chip.step_sample_stereo(&rom);
        assert!(l > 5000 && r == 0, "expected bank 1 left-only output, got ({l}, {r})");

        // Savestate roundtrip.
        let mut io = StateIo::save();
        chip.state(&mut io);
        let mut restored = K007232::new();
        let mut r_io = StateIo::load(io.into_bytes());
        restored.state(&mut r_io);
        assert!(r_io.failed().is_none());
        for _ in 0..128 {
            assert_eq!(chip.step_sample_stereo(&rom), restored.step_sample_stereo(&rom));
        }
    }

    // -------------------------------------------------------------------------
    // 2. K053260 quantitative tests
    // -------------------------------------------------------------------------

    #[test]
    fn k053260_exact_pitch_hz_pcm_and_kadpcm_decoding() {
        // Exact KADPCM nibble sequence test: +1, +2, +4, +8, +16, +32, -32, -16 -> 1,3,7,15,31,63,31,15.
        let mut acc = 0i8;
        let nibbles = [1u8, 2, 3, 4, 5, 6, 10, 11];
        let expected_acc = [1i8, 3, 7, 15, 31, 63, 31, 15];
        for (&nib, &exp) in nibbles.iter().zip(&expected_acc) {
            let s = k053260::decode_kadpcm_nibble(nib, &mut acc);
            assert_eq!(acc, exp);
            assert_eq!(s, i16::from(exp) << 8);
        }

        // Build 32-sample signed 8-bit PCM sine wave and measure exact playback pitch Hz.
        let wave_len = 32usize;
        let rom: Vec<u8> = (0..wave_len)
            .map(|i| (110.0 * (TAU * (i as f64) / (wave_len as f64)).sin()).round() as i8 as u8)
            .collect();

        let pitch = 0x0F00u16; // 4096 - 3840 = 256 -> 13,982.6 Hz / 32 = 436.96 Hz
        let mut chip = K053260::new();
        chip.write(0x08, (pitch & 0xFF) as u8, Some(&rom));
        chip.write(0x09, ((pitch >> 8) & 0x0F) as u8, Some(&rom));
        chip.write(0x0A, (wave_len - 1) as u8, Some(&rom)); // Looped period is length + 1 bytes
        chip.write(0x0B, 0, Some(&rom));
        chip.write(0x0C, 0, Some(&rom));
        chip.write(0x0D, 0, Some(&rom));
        chip.write(0x0E, 0, Some(&rom));
        chip.write(0x0F, 0x7F, Some(&rom)); // Max volume
        chip.write(0x2A, 0x01, Some(&rom)); // Ch 0 loop, PCM mode
        chip.write(0x2C, 4, Some(&rom)); // Ch 0 center pan
        chip.write(0x2F, 0x02, Some(&rom)); // Sound output enable
        chip.write(0x28, 0x01, Some(&rom)); // Key-on Ch 0

        let samples: Vec<i16> = (0..4096).map(|_| chip.step_sample(&rom)).collect();
        let measured = measure_zero_crossing_hz(&samples, chip.sample_rate());
        let expected = f64::from(chip.clock_hz()) / (f64::from(4096 - pitch) * (wave_len as f64));
        assert!(
            (measured - expected).abs() < 2.0,
            "K053260 PCM pitch mismatch: expected {expected:.2} Hz, got {measured:.2} Hz"
        );

        // Now verify KADPCM playback on Ch 1: repeating triangle wave encoded as 4-bit KADPCM
        // (+16 x4 -> +64, -16 x8 -> -64, +16 x4 -> 0; 16 nibbles = 8 bytes).
        let kadpcm_rom: Vec<u8> = vec![
            0x55, 0x55, // +16, +16, +16, +16 (4 nibbles)
            0xBB, 0xBB, 0xBB, 0xBB, // -16 x8 (8 nibbles)
            0x55, 0x55, // +16 x4 (4 nibbles)
        ];
        let mut chip_adpcm = K053260::new();
        let p2 = 0x0F80u16; // 27,965.2 Hz sample rate / 16 nibbles = 1,747.82 Hz
        chip_adpcm.write(0x10, (p2 & 0xFF) as u8, Some(&kadpcm_rom));
        chip_adpcm.write(0x11, ((p2 >> 8) & 0x0F) as u8, Some(&kadpcm_rom));
        chip_adpcm.write(0x12, (kadpcm_rom.len() - 1) as u8, Some(&kadpcm_rom));
        chip_adpcm.write(0x13, 0, Some(&kadpcm_rom));
        chip_adpcm.write(0x17, 0x7F, Some(&kadpcm_rom));
        chip_adpcm.write(0x2A, 0x22, Some(&kadpcm_rom)); // Ch 1 loop (bit 1) + KADPCM (bit 5)
        chip_adpcm.write(0x2C, 4 << 3, Some(&kadpcm_rom));
        chip_adpcm.write(0x2F, 0x02, Some(&kadpcm_rom));
        chip_adpcm.write(0x28, 0x02, Some(&kadpcm_rom)); // Key-on Ch 1

        let adpcm_samples: Vec<i16> =
            (0..4096).map(|_| chip_adpcm.step_sample(&kadpcm_rom)).collect();
        let measured_adpcm = measure_zero_crossing_hz(&adpcm_samples, chip_adpcm.sample_rate());
        let expected_adpcm = f64::from(chip_adpcm.clock_hz())
            / (f64::from(4096 - p2) * ((kadpcm_rom.len() * 2) as f64));
        assert!(
            (measured_adpcm - expected_adpcm).abs() < 5.0,
            "K053260 KADPCM pitch mismatch: expected {expected_adpcm:.2} Hz, got {measured_adpcm:.2} Hz"
        );
    }

    #[test]
    fn k053260_comm_latches_rom_readback_and_savestate() {
        let rom = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let mut chip = K053260::new();

        // Dual-CPU 2-byte communication latches.
        chip.main_write(0, 0xAB);
        chip.main_write(1, 0xCD);
        assert_eq!(chip.read(0x00, Some(&rom)), 0xAB);
        assert_eq!(chip.read(0x01, Some(&rom)), 0xCD);
        chip.write(0x02, 0x5E, Some(&rom));
        chip.write(0x03, 0xF0, Some(&rom));
        assert_eq!(chip.main_read(0), 0x5E);
        assert_eq!(chip.main_read(1), 0xF0);

        // ROM readback via 0x2E when 0x2F bit 0 is set.
        chip.write(0x0C, 0x02, Some(&rom)); // Ch 0 start addr = 2
        chip.write(0x0D, 0x00, Some(&rom));
        chip.write(0x0E, 0x00, Some(&rom));
        chip.write(0x2F, 0x03, Some(&rom)); // Enable ROM read + sound
        assert_eq!(chip.read(0x2E, Some(&rom)), 0x33);
        assert_eq!(chip.read(0x2E, Some(&rom)), 0x44);
        assert_eq!(chip.read(0x2E, Some(&rom)), 0x55);

        // Register 0x29 voice status, one-shot start+1 pre-increment, and pan 0 mute.
        let one_shot_rom = [0x00u8, 0x40, 0x40, 0x40, 0x40];
        let mut status_chip = K053260::new();
        status_chip.write(0x08, 0x80, Some(&one_shot_rom));
        status_chip.write(0x09, 0x0F, Some(&one_shot_rom)); // 1 byte per native sample
        status_chip.write(0x0A, 0x04, Some(&one_shot_rom)); // length = 4 bytes (indices 1..=4)
        status_chip.write(0x0B, 0x00, Some(&one_shot_rom));
        status_chip.write(0x0C, 0x00, Some(&one_shot_rom)); // start = 0 -> first read is index 1
        status_chip.write(0x0F, 0x7F, Some(&one_shot_rom));
        status_chip.write(0x2C, 0x00, Some(&one_shot_rom)); // pan 0 = muted
        status_chip.write(0x2F, 0x02, Some(&one_shot_rom));
        status_chip.write(0x28, 0x01, Some(&one_shot_rom));
        assert_eq!(status_chip.read(0x29, Some(&one_shot_rom)), 0x01);
        assert_eq!(status_chip.read(0x28, Some(&one_shot_rom)), 0x00);
        assert_eq!(status_chip.step_sample_stereo(&one_shot_rom), (0, 0));
        status_chip.write(0x2C, 0x04, Some(&one_shot_rom)); // center pan
        let (l, r) = status_chip.step_sample_stereo(&one_shot_rom);
        assert!(l > 0 && r > 0, "expected pre-incremented non-zero PCM sample, got ({l}, {r})");
        for _ in 0..8 {
            let _ = status_chip.step_sample_stereo(&one_shot_rom);
        }
        assert_eq!(status_chip.read(0x29, Some(&one_shot_rom)), 0x00);

        // Savestate roundtrip.
        chip.write(0x08, 0xC0, Some(&rom));
        chip.write(0x09, 0x0F, Some(&rom));
        chip.write(0x0A, 0x04, Some(&rom));
        chip.write(0x0F, 0x70, Some(&rom));
        chip.write(0x2A, 0x01, Some(&rom));
        chip.write(0x28, 0x01, Some(&rom));
        for _ in 0..37 {
            let _ = chip.step_sample_stereo(&rom);
        }

        let mut io = StateIo::save();
        chip.state(&mut io);
        let mut restored = K053260::new();
        let mut r_io = StateIo::load(io.into_bytes());
        restored.state(&mut r_io);
        assert!(r_io.failed().is_none());
        assert_eq!(restored.main_read(0), 0x5E);
        assert_eq!(restored.main_read(1), 0xF0);
        for _ in 0..128 {
            assert_eq!(chip.step_sample_stereo(&rom), restored.step_sample_stereo(&rom));
        }
    }

    // -------------------------------------------------------------------------
    // 3. K054539 quantitative tests
    // -------------------------------------------------------------------------

    #[test]
    fn k054539_exact_pitch_hz_formats_gain_pan_and_loop() {
        // Verify logarithmic gain table: -6.0 dB (0.501x) at step 12, -12.0 dB (0.251x) at step 24.
        let gains = k054539::gain_table();
        assert_eq!(gains[0], 65536);
        let ratio_6db = f64::from(gains[12]) / f64::from(gains[0]);
        let ratio_12db = f64::from(gains[24]) / f64::from(gains[0]);
        assert!((ratio_6db - 10.0_f64.powf(-12.0 / 40.0)).abs() < 1e-4);
        assert!((ratio_12db - 10.0_f64.powf(-24.0 / 40.0)).abs() < 1e-4);

        // Verify 16-bit LE PCM playback pitch at 48 kHz native rate.
        // 64-sample sine wave + 0x8000 sentinel -> at delta=0x01_0000 (1.0x), f = 48,000 / 64 = 750 Hz.
        let wave_len = 64usize;
        let mut rom16 = Vec::with_capacity((wave_len + 1) * 2);
        for i in 0..wave_len {
            let s = (26_000.0 * (TAU * (i as f64) / (wave_len as f64)).sin()).round() as i16;
            rom16.extend_from_slice(&s.to_le_bytes());
        }
        rom16.extend_from_slice(&i16::MIN.to_le_bytes()); // 0x8000 end marker

        for (delta, mult) in [(0x01_0000u32, 1.0f64), (0x00_8000u32, 0.5), (0x01_8000u32, 1.5)] {
            let mut chip = K054539::new();
            chip.write(0x000, (delta & 0xFF) as u8, Some(&rom16));
            chip.write(0x001, ((delta >> 8) & 0xFF) as u8, Some(&rom16));
            chip.write(0x002, ((delta >> 16) & 0xFF) as u8, Some(&rom16));
            chip.write(0x003, 0x00, Some(&rom16)); // 0 dB volume
            chip.write(0x005, 0x08, Some(&rom16)); // Center pan
            chip.write(0x200, 0x05, Some(&rom16)); // 16-bit PCM (bit 2) + loop (bit 0)
            chip.write(0x22F, 0x01, Some(&rom16)); // Master enable
            chip.write(0x214, 0x01, Some(&rom16)); // Key-on Ch 0

            let samples: Vec<i16> = (0..4096).map(|_| chip.step_sample(&rom16)).collect();
            let measured = measure_zero_crossing_hz(&samples, chip.sample_rate());
            let expected = (k054539::NATIVE_SAMPLE_RATE / (wave_len as f64)) * mult;
            assert!(
                (measured - expected).abs() < 1.5,
                "K054539 delta={delta:#08X}: expected {expected:.2} Hz, got {measured:.2} Hz"
            );
        }

        // Verify 4-bit DPCM nibble decode (index 7 = +64, index 10 = -32) & stereo pan left/right.
        let mut acc = 0i32;
        assert_eq!(k054539::decode_dpcm_nibble(7, &mut acc), 64 << 8);
        assert_eq!(k054539::decode_dpcm_nibble(10, &mut acc), 32 << 8);
        assert_eq!(k054539::pan_gains(1), (256, 0));
        assert_eq!(k054539::pan_gains(15), (0, 256));

        // Verify 4-bit DPCM looping playback pitch on Ch 2 (16-nibble triangle wave = 8 bytes + 0x88).
        let dpcm_rom: Vec<u8> = vec![
            0x55, 0x55, // +16 x4 -> +64
            0xBB, 0xBB, 0xBB, 0xBB, // -16 x8 -> -64
            0x55, 0x55, // +16 x4 -> 0
            0x88, // DPCM end-of-sample marker
        ];
        let mut chip_d = K054539::new();
        let ch2_base = 2 * 0x20;
        // delta = 0x00_8000 (0.5 samples/tick) -> 24,000 samples/s / 16 samples = 1,500 Hz.
        chip_d.write(ch2_base, 0x00, Some(&dpcm_rom));
        chip_d.write(ch2_base + 1, 0x80, Some(&dpcm_rom));
        chip_d.write(ch2_base + 2, 0x00, Some(&dpcm_rom));
        chip_d.write(ch2_base + 3, 0x00, Some(&dpcm_rom));
        chip_d.write(ch2_base + 5, 0x08, Some(&dpcm_rom));
        chip_d.write(0x200 + 4, 0x09, Some(&dpcm_rom)); // DPCM4 (0x08) + Loop (0x01)
        chip_d.write(0x22F, 0x01, Some(&dpcm_rom));
        chip_d.write(0x214, 0x04, Some(&dpcm_rom)); // Key-on Ch 2
        let dpcm_samples: Vec<i16> = (0..4096).map(|_| chip_d.step_sample(&dpcm_rom)).collect();
        let dpcm_hz = measure_zero_crossing_hz(&dpcm_samples, chip_d.sample_rate());
        assert!((dpcm_hz - 1500.0).abs() < 4.0, "K054539 DPCM4 pitch mismatch: {dpcm_hz:.2} Hz");
    }

    #[test]
    fn k054539_reverb_delay_line_timer_irq_and_savestate() {
        // Impulse at sample 0 (+30000), followed by 0x8000 end marker (one-shot).
        let mut rom = Vec::new();
        rom.extend_from_slice(&30_000i16.to_le_bytes());
        rom.extend_from_slice(&i16::MIN.to_le_bytes());

        let mut chip = K054539::new();
        chip.set_reverb_params(64, 128); // 64-sample delay, 50% feedback
        chip.set_timer_period(50); // Fire IRQ every 50 samples
        chip.write(0x000, 0x00, Some(&rom));
        chip.write(0x001, 0x00, Some(&rom));
        chip.write(0x002, 0x01, Some(&rom)); // delta = 1.0x
        chip.write(0x003, 0xC0, Some(&rom)); // Mute dry signal to isolate pure reverb echo
        chip.write(0x004, 0x00, Some(&rom)); // Full reverb send
        chip.write(0x200, 0x04, Some(&rom)); // 16-bit one-shot
        chip.write(0x201, 0x01, Some(&rom)); // Enable reverb send on Ch 0
        chip.write(0x22F, 0x31, Some(&rom)); // Master enable + Timer IRQ (0x10) + Reverb (0x20)
        chip.write(0x214, 0x01, Some(&rom)); // Key-on Ch 0

        let mut irq_ticks = Vec::new();
        let mut out = Vec::new();
        for tick in 1..=200 {
            let (l, _) = chip.step_sample_stereo_with_irq(&rom, || {
                irq_ticks.push(tick);
            });
            out.push(l);
        }

        // Timer fired at exact 50-sample intervals.
        assert_eq!(irq_ticks, vec![50, 100, 150, 200]);
        assert!(chip.irq_pending());
        chip.ack_irq();
        assert!(!chip.irq_pending());

        // Dry signal was muted, so output before delay=64 is 0; first echo appears at index 64,
        // and decayed second echo appears at index 128 (~half amplitude of first echo).
        assert!(out[..64].iter().all(|&s| s == 0), "unexpected pre-delay output");
        assert!(out[64] > 1000, "first reverb echo missing at tap 64: {}", out[64]);
        assert!(
            out[128] > 400 && out[128] < out[64],
            "second decayed reverb echo mismatch at tap 128: {} vs {}",
            out[128],
            out[64]
        );

        // Savestate roundtrip preserves reverb RAM & timer phase identically.
        let mut io = StateIo::save();
        chip.state(&mut io);
        let mut restored = K054539::new();
        let mut r_io = StateIo::load(io.into_bytes());
        restored.state(&mut r_io);
        assert!(r_io.failed().is_none());
        for _ in 0..150 {
            assert_eq!(chip.step_sample_stereo(&rom), restored.step_sample_stereo(&rom));
            assert_eq!(chip.irq_pending(), restored.irq_pending());
        }
    }

    // -------------------------------------------------------------------------
    // 4. K051649 (SCC) quantitative tests
    // -------------------------------------------------------------------------

    #[test]
    fn k051649_scc_exact_pitch_hz_shared_wave_and_savestate() {
        let mut scc = K051649::new();
        // Write 32-byte sine waveform into Ch 0 (0x00..=0x1F) and Ch 3/4 shared (0x60..=0x7F).
        for i in 0u8..32 {
            let s = (120.0 * (TAU * f64::from(i) / 32.0).sin()).round() as i8 as u8;
            scc.write(i, s);
            scc.write(0x60 + i, s);
        }

        // Test concert A4 (fnum=253 -> 440.40 Hz) and octave up (fnum=126 -> 880.79 Hz).
        for fnum in [253u16, 126u16] {
            scc.write(0x80, (fnum & 0xFF) as u8);
            scc.write(0x81, ((fnum >> 8) & 0x0F) as u8);
            scc.write(0x8A, 15); // Ch 0 max volume
            scc.write(0x8F, 0x01); // Enable Ch 0 only

            let samples: Vec<i16> = (0..4096).map(|_| scc.step_sample()).collect();
            let measured = measure_zero_crossing_hz(&samples, scc.sample_rate());
            let expected = f64::from(scc.clock_hz()) / (32.0 * f64::from(fnum + 1));
            assert!(
                (measured - expected).abs() < 2.0,
                "K051649 fnum={fnum}: expected {expected:.2} Hz, got {measured:.2} Hz"
            );
        }

        // Verify 0x90..=0x9F mirrors 0x80..=0x8F.
        scc.write(0x90, 253);
        scc.write(0x91, 0);
        assert_eq!(scc.read(0x80), 253);
        assert_eq!(scc.read(0x90), 253);

        // Hardware quirk: fnum <= 8 produces silence.
        scc.write(0x80, 5);
        scc.write(0x81, 0);
        assert_eq!(scc.step_sample(), 0);

        // Verify Ch 4 (index 4) plays the shared Ch 3/4 waveform written to 0x60..=0x7F.
        scc.write(0x88, 253);
        scc.write(0x89, 0);
        scc.write(0x8E, 15);
        scc.write(0x8F, 0x10); // Enable Ch 4 only
        let ch4_samples: Vec<i16> = (0..4096).map(|_| scc.step_sample()).collect();
        let ch4_hz = measure_zero_crossing_hz(&ch4_samples, scc.sample_rate());
        let expected_a4 = f64::from(scc.clock_hz()) / (32.0 * 254.0);
        assert!((ch4_hz - expected_a4).abs() < 2.0);

        // Savestate roundtrip.
        let mut io = StateIo::save();
        scc.state(&mut io);
        let mut restored = K051649::new();
        let mut r_io = StateIo::load(io.into_bytes());
        restored.state(&mut r_io);
        assert!(r_io.failed().is_none());
        for _ in 0..256 {
            assert_eq!(scc.step_sample(), restored.step_sample());
        }
    }

    // -------------------------------------------------------------------------
    // 5. K005289 quantitative tests
    // -------------------------------------------------------------------------

    #[test]
    fn k005289_exact_pitch_hz_latch_trigger_and_savestate() {
        // Build a 256-byte 4-bit PROM (8 banks x 32 samples):
        // Bank 0: 4-bit sine wave (centered at 8), Bank 3: 4-bit square wave (15 / 1).
        let mut prom = vec![8u8; 256];
        for i in 0..32 {
            let s = (8.0 + 7.0 * (TAU * (i as f64) / 32.0).sin()).round().clamp(0.0, 15.0) as u8;
            prom[i] = s;
            prom[3 * 32 + i] = if i < 16 { 15 } else { 1 };
        }

        let mut chip = K005289::new();
        // Verify deferred LD1 latch does not take effect until TG1 strobe.
        chip.ld1(3842); // 4096 - 3842 = 254 -> 3,579,545 / (32 * 254) = 440.40 Hz
        assert_eq!(chip.active_freq(0), 0);
        chip.tg1();
        assert_eq!(chip.active_freq(0), 3842);

        // AY-3-8910 port A byte: bank 0 (bits 7..5 = 0), volume 15 (bits 3..0 = 15).
        chip.write_control_port(0, 0x0F);

        let samples: Vec<i16> = (0..4096).map(|_| chip.step_sample(&prom)).collect();
        let measured = measure_zero_crossing_hz(&samples, chip.sample_rate());
        let expected = f64::from(chip.clock_hz()) / (32.0 * f64::from(4096 - 3842));
        assert!(
            (measured - expected).abs() < 1.5,
            "K005289 Ch 0 expected {expected:.2} Hz, got {measured:.2} Hz"
        );

        // Channel 1 on PROM bank 3 (square wave) at octave up (freq = 3969 -> 4096 - 3969 = 127 -> 880.79 Hz).
        chip.set_volume(0, 0);
        chip.ld2(3969);
        chip.tg2();
        chip.write_control_port(1, (3 << 5) | 15);
        let samples2: Vec<i16> = (0..4096).map(|_| chip.step_sample(&prom)).collect();
        let measured2 = measure_zero_crossing_hz(&samples2, chip.sample_rate());
        let expected2 = f64::from(chip.clock_hz()) / (32.0 * f64::from(4096 - 3969));
        assert!(
            (measured2 - expected2).abs() < 2.0,
            "K005289 Ch 1 expected {expected2:.2} Hz, got {measured2:.2} Hz"
        );

        // Savestate roundtrip.
        let mut io = StateIo::save();
        chip.state(&mut io);
        let mut restored = K005289::new();
        let mut r_io = StateIo::load(io.into_bytes());
        restored.state(&mut r_io);
        assert!(r_io.failed().is_none());
        for _ in 0..256 {
            assert_eq!(chip.step_sample(&prom), restored.step_sample(&prom));
        }
    }
}
