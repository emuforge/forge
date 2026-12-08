use forge_state::StateIo;

use crate::{AUDIO_DIVIDER, Pokey};

#[test]
fn timer_irq_fires_and_clears_via_irqen() {
    let mut pokey = Pokey::new();
    pokey.write(0x08, 0x40); // AUDCTL: Ch0 at 1.79 MHz
    pokey.write(0x00, 9); // AUDF0 = 9 (fires every 10 cycles)
    pokey.write(0x09, 0); // STIMER reload
    pokey.write(0x0E, 0x01); // IRQEN bit 0
    assert!(!pokey.irq());

    pokey.tick(9);
    assert!(!pokey.irq());
    pokey.tick(1);
    assert!(pokey.irq());
    assert_eq!(pokey.read(0x0E) & 0x01, 0x00);

    // Clearing bit 0 in IRQEN acknowledges the IRQ.
    pokey.write(0x0E, 0x00);
    assert!(!pokey.irq());
    assert_eq!(pokey.read(0x0E) & 0x01, 0x01);
}

#[test]
fn pot_scan_latches_targets_and_clears_allpot() {
    let mut pokey = Pokey::new();
    pokey.set_pot(0, 40);
    pokey.set_pot(1, 180);
    pokey.write(0x0F, 0x07); // SKCTL: fast pot scan + normal mode
    pokey.write(0x0B, 0); // POTGO
    assert_eq!(pokey.read(0x08), 0xFF);

    pokey.tick(50);
    assert_eq!(pokey.read(0x00), 40);
    assert_eq!(pokey.read(0x08) & 0x01, 0);
    assert_ne!(pokey.read(0x08) & 0x02, 0);

    pokey.tick(200);
    assert_eq!(pokey.read(0x01), 180);
    assert_eq!(pokey.read(0x08), 0x00);
}

#[test]
fn audio_output_and_savestate_roundtrip() {
    let mut pokey = Pokey::new();
    pokey.write(0x00, 12); // AUDF0
    pokey.write(0x01, 0xAF); // Pure tone, max volume
    pokey.write(0x09, 0); // STIMER
    pokey.tick(AUDIO_DIVIDER * 64);
    assert_eq!(pokey.audio().len(), 64);
    assert!(pokey.audio().iter().any(|&s| s > 0));

    let mut save = StateIo::save();
    forge_state::Stateful::state(&mut pokey, &mut save);
    let bytes = save.into_bytes();

    let mut loaded = Pokey::new();
    let mut load = StateIo::load(bytes);
    forge_state::Stateful::state(&mut loaded, &mut load);
    assert!(load.failed().is_none(), "{:?}", load.failed());

    pokey.clear_audio();
    loaded.clear_audio();
    pokey.tick(AUDIO_DIVIDER * 32);
    loaded.tick(AUDIO_DIVIDER * 32);
    assert_eq!(pokey.audio(), loaded.audio());
    assert_eq!(pokey.read(0x0A), loaded.read(0x0A));
}
