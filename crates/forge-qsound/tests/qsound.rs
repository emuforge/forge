//! Unit and integration tests for `forge-qsound`.

use forge_qsound::{PAN_CURVE, PAN_TABLE_BASE, QSoundHle};
use forge_state::{StateIo, Stateful};

fn host_write_reg(q: &mut QSoundHle, reg: u8, val: u16) {
    q.write(0, (val >> 8) as u8);
    q.write(1, val as u8);
    q.write(2, reg);
}

fn boot_ready(q: &mut QSoundHle, rom: &[u8]) {
    for _ in 0..6 {
        q.step_sample(rom);
    }
    assert_eq!(q.read_status(), 0x80);
    assert!(q.is_ready());
}

#[test]
fn boot_handshake_and_ready_flag_transitions() {
    let rom = vec![0u8; 0x1000];
    let mut qs = QSoundHle::new();
    assert_eq!(qs.read_status(), 0x00);
    assert!(!qs.is_ready());

    // Init completes in 4 native samples; 5th sample executes step_normal and asserts 0x80.
    for _ in 0..4 {
        qs.step_sample(&rom);
        assert_eq!(qs.read_status(), 0x00);
    }
    qs.step_sample(&rom);
    assert_eq!(qs.read_status(), 0x80);

    // Writing a command clears ready until the next sample tick.
    host_write_reg(&mut qs, 0x06, 0x1000);
    assert_eq!(qs.read_status(), 0x00);
    qs.step_sample(&rom);
    assert_eq!(qs.read_status(), 0x80);
}

#[test]
fn pcm_voices_bank_quirk_looping_and_constant_power_pan() {
    let mut rom = vec![0u8; 0x20000];
    // Bank 1, addr 0x0100..0x0180: alternating +0x60 / -0x60 square wave.
    for (i, slot) in rom[0x10100..0x10180].iter_mut().enumerate() {
        *slot = if (i & 4) == 0 { 0x60 } else { 0xA0 };
    }

    let mut qs = QSoundHle::new();
    boot_ready(&mut qs, &rom);

    // Voice 0 bank is written via register (15 << 3) | 0 = 0x78.
    host_write_reg(&mut qs, 0x78, 0x8001); // voice 0 bank 1
    host_write_reg(&mut qs, 0x01, 0x0100); // start addr
    host_write_reg(&mut qs, 0x02, 0x1000); // rate 1.0x
    host_write_reg(&mut qs, 0x04, 0x0040); // loop_len = 64
    host_write_reg(&mut qs, 0x05, 0x0140); // end_addr = 0x0140
    host_write_reg(&mut qs, 0x06, 0x2000); // volume

    // Hard left pan (0x110).
    host_write_reg(&mut qs, 0x80, PAN_TABLE_BASE);
    let mut peak_l = 0i32;
    let mut peak_r = 0i32;
    for _ in 0..80 {
        let (l, r) = qs.step_sample(&rom);
        peak_l = peak_l.max(i32::from(l).abs());
        peak_r = peak_r.max(i32::from(r).abs());
    }
    assert!(peak_l > 500 && peak_r == 0, "expected hard-left, got L={peak_l} R={peak_r}");

    // Center pan (0x120): left and right match identically.
    host_write_reg(&mut qs, 0x80, PAN_TABLE_BASE + 16);
    for _ in 0..32 {
        let (l, r) = qs.step_sample(&rom);
        assert_eq!(l, r);
    }

    // Hard right pan (0x130): left silent, right active.
    host_write_reg(&mut qs, 0x80, PAN_TABLE_BASE + 32);
    let mut peak_l = 0i32;
    let mut peak_r = 0i32;
    for _ in 0..80 {
        let (l, r) = qs.step_sample(&rom);
        peak_l = peak_l.max(i32::from(l).abs());
        peak_r = peak_r.max(i32::from(r).abs());
    }
    assert!(peak_l == 0 && peak_r > 500, "expected hard-right, got L={peak_l} R={peak_r}");

    // Verify constant-power property: PAN_CURVE[16]^2 + PAN_CURVE[16]^2 ~= 16384^2.
    let center = i64::from(PAN_CURVE[16]);
    let unity = i64::from(PAN_CURVE[32]);
    let ratio = (2 * center * center) as f64 / (unity * unity) as f64;
    assert!((ratio - 1.0).abs() < 0.002, "constant-power center ratio={ratio}");
}

#[test]
fn adpcm_channels_decode_pan_and_stop_at_end_addr() {
    let mut rom = vec![0u8; 0x10000];
    // Fill 16 bytes of non-zero nibbles at 0x0200..0x0210.
    for (i, slot) in rom[0x0200..0x0210].iter_mut().enumerate() {
        *slot = if (i & 1) == 0 { 0x77 } else { 0x99 };
    }

    let mut qs = QSoundHle::new();
    boot_ready(&mut qs, &rom);

    // Configure ADPCM channel 1 (regs 0xCE..=0xD1, trigger flag 0xD7, pan 0x91).
    host_write_reg(&mut qs, 0xCE, 0x0200); // start_addr
    host_write_reg(&mut qs, 0xCF, 0x0210); // end_addr
    host_write_reg(&mut qs, 0xD0, 0x8000); // bank 0
    host_write_reg(&mut qs, 0xD1, 0x4000); // volume
    host_write_reg(&mut qs, 0x91, PAN_TABLE_BASE); // hard left
    host_write_reg(&mut qs, 0xD7, 0x0001); // trigger

    let mut active_l = 0i32;
    let mut active_r = 0i32;
    for _ in 0..96 {
        let (l, r) = qs.step_sample(&rom);
        active_l = active_l.max(i32::from(l).abs());
        active_r = active_r.max(i32::from(r).abs());
    }
    assert!(
        active_l > 50 && active_r == 0,
        "expected ADPCM on left, got L={active_l} R={active_r}"
    );

    // Advance past end_addr (16 bytes * 6 samples/byte = 96 samples) and verify channel stops.
    for _ in 0..24 {
        qs.step_sample(&rom);
    }
    let (l, r) = qs.step_sample(&rom);
    assert_eq!((l, r), (0, 0));
}

#[test]
fn echo_delay_line_produces_delayed_tail_and_mode2_switch_works() {
    let mut rom = vec![0x50u8; 0x1000];
    let mut qs = QSoundHle::new();
    boot_ready(&mut qs, &rom);

    // Short delay of 16 samples in Mode 1 (base 0x554 -> end_pos = 0x564), strong feedback.
    host_write_reg(&mut qs, 0xD9, 0x0564);
    host_write_reg(&mut qs, 0x93, 0x4000); // feedback
    host_write_reg(&mut qs, 0x78, 0x8000); // voice 0 bank 0
    host_write_reg(&mut qs, 0x01, 0x0000);
    host_write_reg(&mut qs, 0x02, 0x1000);
    host_write_reg(&mut qs, 0x04, 0x0100);
    host_write_reg(&mut qs, 0x05, 0x0100);
    host_write_reg(&mut qs, 0x06, 0x3000); // voice 0 volume
    host_write_reg(&mut qs, 0xBA, 0x7FFF); // voice 0 echo send

    // Feed 16 samples into the echo line.
    for _ in 0..16 {
        qs.step_sample(&rom);
    }
    // Mute voice 0 completely; echo tail should still emerge on both channels.
    host_write_reg(&mut qs, 0x06, 0x0000);
    let mut tail_peak = 0i32;
    let mut buf = [(0i16, 0i16); 32];
    qs.render_stereo(&rom, &mut buf);
    for (l, r) in buf {
        assert_eq!(l, r);
        tail_peak = tail_peak.max(i32::from(l).abs());
    }
    assert!(tail_peak > 100, "expected audible echo tail after voice mute, got {tail_peak}");

    // Switch to Mode 2 via register 0xE3 = STATE_INIT2 (0x61A).
    host_write_reg(&mut qs, 0xE3, 0x061A);
    for _ in 0..16 {
        qs.step_sample(&rom);
    }
    assert!(qs.is_ready());

    // Empty ROM must never panic and yields silence.
    rom.clear();
    let (l, r) = qs.step_sample(&rom);
    assert_eq!((l, r), qs.output());
}

#[test]
fn state_roundtrip_and_layout_hash() {
    let mut rom = vec![0u8; 0x10000];
    for (i, slot) in rom[0x0100..0x0200].iter_mut().enumerate() {
        *slot = ((i * 19) & 0xFF) as u8;
    }

    let mut qs = QSoundHle::new();
    boot_ready(&mut qs, &rom);
    host_write_reg(&mut qs, 0x78, 0x8000);
    host_write_reg(&mut qs, 0x01, 0x0100);
    host_write_reg(&mut qs, 0x02, 0x1234);
    host_write_reg(&mut qs, 0x04, 0x0080);
    host_write_reg(&mut qs, 0x05, 0x0180);
    host_write_reg(&mut qs, 0x06, 0x2800);
    host_write_reg(&mut qs, 0xBA, 0x3000);
    host_write_reg(&mut qs, 0x80, PAN_TABLE_BASE + 8);
    host_write_reg(&mut qs, 0x93, 0x2000);

    for _ in 0..40 {
        qs.step_sample(&rom);
    }

    let mut save = StateIo::save();
    qs.state(&mut save);
    let bytes = save.into_bytes();

    let mut restored = QSoundHle::new();
    let mut load = StateIo::load(bytes.clone());
    restored.state(&mut load);
    assert_eq!(load.failed(), None);
    assert_eq!(qs, restored);

    for i in 0..64 {
        assert_eq!(qs.step_sample(&rom), restored.step_sample(&rom), "sample {i}");
    }

    // Truncated stream fails cleanly.
    let mut short = StateIo::load(bytes[..bytes.len() - 5].to_vec());
    restored.state(&mut short);
    assert!(short.failed().is_some());

    // Layout hash pin.
    let mut probe = StateIo::probe();
    QSoundHle::new().state(&mut probe);
    assert_eq!(probe.shape_hash(), 8_492_317_367_580_131_476, "{}", probe.shape());
}

#[test]
fn pcm_voice_measured_pitch_matches_qsound_rate_formula() {
    use forge_qsound::QSOUND_SAMPLE_RATE;

    // 64-byte single-cycle sine wave in bank 0 at 0x0100..0x0140.
    let mut rom = vec![0u8; 0x1000];
    for i in 0..64 {
        let s = ((i as f64) * std::f64::consts::TAU / 64.0).sin();
        rom[0x0100 + i] = ((s * 100.0).round() as i8) as u8;
    }

    // At rate = 0x1000 (1.0 byte/sample), 64-byte loop -> QSOUND_SAMPLE_RATE / 64 = 375.60 Hz.
    // At rate = 0x12BC (~1.1709 bytes/sample), 64-byte loop -> ~439.8 Hz.
    for &(rate, expected_hz) in &[
        (0x1000u16, QSOUND_SAMPLE_RATE / 64.0),
        (0x12BCu16, QSOUND_SAMPLE_RATE * (0x12BC as f64 / 4096.0) / 64.0),
        (0x0800u16, QSOUND_SAMPLE_RATE * 0.5 / 64.0),
    ] {
        let mut qs = QSoundHle::new();
        boot_ready(&mut qs, &rom);
        host_write_reg(&mut qs, 0x78, 0x8000); // voice 0 bank 0
        host_write_reg(&mut qs, 0x01, 0x0100);
        host_write_reg(&mut qs, 0x02, rate);
        host_write_reg(&mut qs, 0x04, 0x0040); // loop_len = 64
        host_write_reg(&mut qs, 0x05, 0x0140);
        host_write_reg(&mut qs, 0x06, 0x3000);
        host_write_reg(&mut qs, 0x80, PAN_TABLE_BASE + 16);

        let samples: Vec<i16> = (0..4096).map(|_| qs.step_sample(&rom).0).collect();
        let mut crossings = Vec::new();
        for i in 65..samples.len() {
            if samples[i - 1] <= 0 && samples[i] > 0 {
                let frac = f64::from(-samples[i - 1])
                    / f64::from(i32::from(samples[i]) - i32::from(samples[i - 1]));
                crossings.push((i - 1) as f64 + frac);
            }
        }
        assert!(crossings.len() >= 10, "too few crossings for rate 0x{rate:04X}");
        let measured = ((crossings.len() - 1) as f64) * QSOUND_SAMPLE_RATE
            / (crossings.last().unwrap() - crossings[0]);
        assert!(
            (measured - expected_hz).abs() / expected_hz < 0.01,
            "QSound rate 0x{rate:04X}: measured {measured:.2} Hz, expected {expected_hz:.2} Hz"
        );
    }
}
