use forge_state::StateIo;

use crate::Riot;

#[test]
fn timer_write_decrements_after_one_cycle_and_underflows_to_div_one() {
    let mut riot = Riot::new();
    // Write 2 to TIM64T ($16).
    riot.write_reg(0x16, 2);
    assert_eq!(riot.timer_value(), 2);
    assert_eq!(riot.interrupt_flags() & 0x80, 0);

    // Cycle 1: decrements 2 -> 1.
    riot.tick_one();
    assert_eq!(riot.timer_value(), 1);
    assert_eq!(riot.interrupt_flags() & 0x80, 0);

    // Next 63 cycles stay at 1.
    for _ in 0..63 {
        riot.tick_one();
        assert_eq!(riot.timer_value(), 1);
    }
    // Cycle 65: decrements 1 -> 0.
    riot.tick_one();
    assert_eq!(riot.timer_value(), 0);
    assert_eq!(riot.interrupt_flags() & 0x80, 0);

    // Next 63 cycles stay at 0.
    for _ in 0..63 {
        riot.tick_one();
        assert_eq!(riot.timer_value(), 0);
    }
    // Cycle 129: underflows 0 -> $FF and sets flag.
    riot.tick_one();
    assert_eq!(riot.timer_value(), 0xFF);
    assert_eq!(riot.interrupt_flags() & 0x80, 0x80);

    // Reading INTIM on the exact underflow cycle keeps the flag set.
    assert_eq!(riot.read_reg(0x04), 0xFF);
    assert_eq!(riot.interrupt_flags() & 0x80, 0x80);

    // Next cycle decrements at /1 ($FF -> $FE), and reading INTIM clears the flag.
    riot.tick_one();
    assert_eq!(riot.read_reg(0x04), 0xFE);
    assert_eq!(riot.interrupt_flags() & 0x80, 0);

    // Continues counting down at /1.
    riot.tick_one();
    assert_eq!(riot.read_reg(0x04), 0xFD);
}

#[test]
fn write_zero_underflows_on_first_cycle() {
    let mut riot = Riot::new();
    riot.write_reg(0x17, 0); // T1024T
    assert_eq!(riot.timer_value(), 0);
    riot.tick_one();
    assert_eq!(riot.timer_value(), 0xFF);
    assert_eq!(riot.interrupt_flags() & 0x80, 0x80);
}

#[test]
fn batch_tick_matches_single_cycle_tick_for_all_prescalers() {
    for reg in 0x14u16..=0x17 {
        for initial in [0u8, 1, 2, 5, 255] {
            for step in [0u32, 1, 2, 3, 7, 8, 9, 63, 64, 65, 76, 129, 500, 1024, 1025, 4096] {
                let mut single = Riot::new();
                let mut batch = Riot::new();
                single.write_reg(reg, initial);
                batch.write_reg(reg, initial);

                for _ in 0..step {
                    single.tick_one();
                }
                batch.tick(step);
                assert_eq!(
                    single, batch,
                    "mismatch for reg={reg:#x} initial={initial} step={step}"
                );

                // Also verify stepping again after a mid-interval batch tick.
                for _ in 0..73 {
                    single.tick_one();
                }
                batch.tick(73);
                assert_eq!(
                    single, batch,
                    "second-step mismatch for reg={reg:#x} initial={initial} step={step}"
                );
            }
        }
    }
}

#[test]
fn ports_and_pa7_edge_interrupt() {
    let mut riot = Riot::new();
    riot.set_port_a_in(0xFF);
    // Falling edge, IRQ enabled (A0=0, A1=1 -> 0x06).
    riot.write_reg(0x06, 0);
    assert!(!riot.irq());
    riot.set_port_a_in(0x7F);
    assert!(riot.irq());
    assert_eq!(riot.read_reg(0x05), 0x40);
    // Reading INSTAT clears PA7 flag.
    assert!(!riot.irq());
    assert_eq!(riot.read_reg(0x05), 0x00);

    // DDR masking on Port B.
    riot.set_port_b_in(0xAA);
    riot.write_reg(0x03, 0x0F); // lower 4 bits output
    riot.write_reg(0x02, 0x05);
    assert_eq!(riot.read_reg(0x02), 0xA5);
}

#[test]
fn savestate_roundtrip_and_validation() {
    let mut riot = Riot::new();
    riot.write_ram(0x12, 0xAB);
    riot.write_reg(0x16, 42);
    riot.tick(100);

    let mut save = StateIo::save();
    forge_state::Stateful::state(&mut riot, &mut save);
    let bytes = save.into_bytes();

    let mut loaded = Riot::new();
    let mut load = StateIo::load(bytes);
    forge_state::Stateful::state(&mut loaded, &mut load);
    assert!(load.failed().is_none(), "{:?}", load.failed());
    assert_eq!(riot, loaded);
}

#[test]
fn the_timer_flag_rises_after_exactly_the_clocks_to_the_underflow() {
    for (address, value) in [(0x14, 5), (0x15, 0), (0x1D, 37), (0x16, 200), (0x17, 1)] {
        let mut riot = Riot::new();
        riot.write_reg(address, value);
        for _ in 0..3 {
            let clocks = riot.clocks_to_underflow();
            riot.tick(clocks - 1);
            assert_eq!(riot.interrupt_flags() & 0x80, 0);
            riot.tick(1);
            assert_eq!(riot.interrupt_flags() & 0x80, 0x80);
            // Reading the timer after that clock clears the flag.
            riot.tick(1);
            riot.read_reg(0x04);
        }
    }
}
