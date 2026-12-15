//! Unit and integration tests for `forge-namco-wsg` covering 3-voice PROM (`Wsg3`), 8-voice PROM
//! (`Namco15xx`), 8-voice RAM/stereo (`Cus30`), noise mode, resampling, and `NWSG` v1 savestates.

use forge_namco_wsg::{NAMCO_WSG_8VOICE_CLOCK_HZ, NAMCO_WSG_CLOCK_HZ, NamcoWsg, Variant};
use forge_state::{StateIo, Stateful};

/// Builds a synthetic 256-byte unpacked PROM (8 waveforms x 32 4-bit samples).
/// Waveform 0 = square (0xF / 0x0), Waveform 1 = ramp (0..15..0).
fn test_unpacked_prom() -> [u8; 256] {
    let mut prom = [8u8; 256];
    for i in 0..32 {
        prom[i] = if i < 16 { 0x0F } else { 0x00 };
        prom[32 + i] = if i < 16 { i as u8 } else { (31 - i) as u8 };
    }
    prom
}

#[test]
fn three_voice_wsg_generates_audio_and_honors_enable_latch() {
    let prom = test_unpacked_prom();
    let mut wsg = NamcoWsg::new(&prom);
    assert_eq!(wsg.variant(), Variant::Wsg3);
    assert_eq!(wsg.variant().voice_count(), 3);
    assert_eq!(wsg.variant().native_clock_hz(), NAMCO_WSG_CLOCK_HZ);
    assert!(!wsg.variant().is_stereo());

    // Configure voice 0: wave 0, freq = 0x04000, vol = 15.
    wsg.write_reg(0x05, 0x00); // wave 0
    wsg.write_reg(0x13, 0x04); // freq bits 15..12 -> 0x04000
    wsg.write_reg(0x15, 0x0F); // vol 15

    // Configure voice 1: wave 1, freq = 0x02000, vol = 10.
    wsg.write_reg(0x0A, 0x01); // wave 1
    wsg.write_reg(0x18, 0x02); // freq bits 15..12 -> 0x02000
    wsg.write_reg(0x1A, 0x0A); // vol 10

    let mut mono = [0i16; 128];
    wsg.render_mono(44_100, &mut mono);
    let min = mono.iter().copied().min().unwrap();
    let max = mono.iter().copied().max().unwrap();
    assert!(max > 4_000 && min < -4_000, "expected oscillating 3-voice wave, got [{min}, {max}]");

    // Master mute zeroes output immediately.
    wsg.set_enabled(false);
    wsg.render_mono(44_100, &mut mono);
    assert!(mono.iter().all(|&s| s == 0));
}

#[test]
fn namco_15xx_eight_voice_prom_and_mono_stereo_render() {
    let prom = test_unpacked_prom();
    let mut wsg = NamcoWsg::new_15xx(&prom);
    assert_eq!(wsg.variant(), Variant::Namco15xx);
    assert_eq!(wsg.variant().voice_count(), 8);
    assert_eq!(wsg.variant().native_clock_hz(), NAMCO_WSG_8VOICE_CLOCK_HZ);

    // Enable voices 0 and 7 with square wave (wave 0) at distinct frequencies.
    // Voice 0: base = 0
    wsg.write_reg(0x03, 0x0F); // vol 15
    wsg.write_reg(0x04, 0x00); // freq lo
    wsg.write_reg(0x05, 0x80); // freq mid -> 0x08000
    wsg.write_reg(0x06, 0x00); // wave 0, freq hi 0

    // Voice 7: base = 56 (0x38)
    wsg.write_reg(0x3B, 0x0C); // vol 12
    wsg.write_reg(0x3C, 0x00); // freq lo
    wsg.write_reg(0x3D, 0x40); // freq mid -> 0x04000
    wsg.write_reg(0x3E, 0x10); // wave 1, freq hi 0

    let mut stereo = [(0i16, 0i16); 64];
    wsg.render_stereo(44_100, &mut stereo);
    let mut peak = 0i32;
    for &(l, r) in &stereo {
        assert_eq!(l, r, "15XX is dual-mono in stereo mode");
        peak = peak.max(i32::from(l).abs());
    }
    assert!(peak > 2_000, "expected audible 15XX output, got peak={peak}");
}

#[test]
fn cus30_ram_waves_stereo_panning_and_noise_mode() {
    let mut wsg = NamcoWsg::new_cus30();
    assert_eq!(wsg.variant(), Variant::Cus30);
    assert!(wsg.variant().is_stereo());

    // Write packed waveform 2 directly into CUS30 RAM (bytes 0x20..0x30):
    // First 8 bytes (samples 0..15) = 0xFF (+7), next 8 bytes (samples 16..31) = 0x00 (-8).
    for i in 0..8u16 {
        wsg.write_cus30(0x20 + i, 0xFF);
        wsg.write_cus30(0x28 + i, 0x00);
    }
    assert_eq!(wsg.read_cus30(0x20), 0xFF);
    assert_eq!(wsg.read_cus30(0x28), 0x00);

    // Voice 0 hard left (vol_l = 15, vol_r = 0), wave 2, freq = 0x08000.
    wsg.write_cus30(0x100, 0x0F); // left vol = 15
    wsg.write_cus30(0x101, 0x20); // wave 2, freq hi = 0
    wsg.write_cus30(0x102, 0x80); // freq mid = 0x80
    wsg.write_cus30(0x103, 0x00); // freq lo = 0x00
    wsg.write_cus30(0x104, 0x00); // right vol = 0

    let mut peak_l = 0i32;
    let mut peak_r = 0i32;
    for _ in 0..32 {
        let (l, r) = wsg.tick_stereo();
        peak_l = peak_l.max(l.abs());
        peak_r = peak_r.max(r.abs());
    }
    assert!(peak_l > 50 && peak_r == 0, "expected hard-left CUS30, got L={peak_l} R={peak_r}");

    // Mute voice 0, enable voice 3 hard right with noise mode (bit 7 set on reg +0).
    wsg.write_cus30(0x100, 0x00);
    let base3 = 0x100 + 3 * 8;
    wsg.write_cus30(base3, 0x80); // left vol = 0, noise = 1
    wsg.write_cus30(base3 + 1, 0x01); // freq hi = 1
    wsg.write_cus30(base3 + 2, 0x00);
    wsg.write_cus30(base3 + 3, 0x00);
    wsg.write_cus30(base3 + 4, 0x0E); // right vol = 14

    let mut saw_pos = false;
    let mut saw_neg = false;
    for _ in 0..64 {
        let (l, r) = wsg.tick_stereo();
        assert_eq!(l, 0);
        if r > 0 {
            saw_pos = true;
        } else if r < 0 {
            saw_neg = true;
        }
    }
    assert!(saw_pos && saw_neg, "expected bipolar CUS30 noise on right channel");
}

#[test]
fn state_roundtrip_all_variants_and_layout_hash() {
    let prom = test_unpacked_prom();
    for mut wsg in [NamcoWsg::new_3voice(&prom), NamcoWsg::new_15xx(&prom), {
        let mut c = NamcoWsg::new_cus30();
        c.load_unpacked_prom_into_cus30(&prom);
        c
    }] {
        wsg.write_reg(0x00, 0x0A);
        wsg.write_reg(0x03, 0x0F);
        wsg.write_reg(0x05, 0x01);
        wsg.write_reg(0x13, 0x05);
        wsg.write_reg(0x15, 0x0C);
        let mut warm = [(0i16, 0i16); 16];
        wsg.render_stereo(44_100, &mut warm);

        let mut save = StateIo::save();
        wsg.state(&mut save);
        let bytes = save.into_bytes();

        let mut restored = NamcoWsg::default();
        let mut load = StateIo::load(bytes.clone());
        restored.state(&mut load);
        assert_eq!(load.failed(), None);
        assert_eq!(wsg, restored);

        let mut a = [(0i16, 0i16); 32];
        let mut b = [(0i16, 0i16); 32];
        wsg.render_stereo(44_100, &mut a);
        restored.render_stereo(44_100, &mut b);
        assert_eq!(a, b);

        // Damaged variant byte is rejected.
        let mut bad = bytes;
        bad[16] = 99;
        let mut bad_io = StateIo::load(bad);
        restored.state(&mut bad_io);
        assert!(bad_io.failed().is_some());
    }

    let mut probe = StateIo::probe();
    NamcoWsg::default().state(&mut probe);
    assert_eq!(probe.shape_hash(), 16_561_113_869_762_529_621, "{}", probe.shape());
}
