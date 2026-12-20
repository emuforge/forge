use forge_state::{StateIo, Stateful};

use crate::{Via, flag};

#[test]
fn timer_1_runs_again_by_itself_every_n_plus_2_cycles() {
    let mut via = Via::new();
    via.write(14, 0xC0);
    via.write(11, 0xC0);
    via.write(4, 8);
    via.write(5, 0);
    let mut at = Vec::new();
    for cycle in 1..=40 {
        via.tick(1);
        if via.irq() {
            at.push(cycle);
            via.read(4);
        }
    }
    assert_eq!(at, [10, 20, 30, 40]);
}

#[test]
fn many_cycles_at_once_are_the_same_as_one_by_one() {
    for mode in [0x00, 0x40, 0xC0] {
        for n in [1, 9, 10, 11, 57, 400, 70_000] {
            let mut one = Via::new();
            one.write(11, mode | 0x18);
            one.write(4, 8);
            one.write(8, 50);
            one.write(5, 0);
            one.write(9, 0);
            one.write(10, 0xA5);
            let mut many = one.clone();
            for _ in 0..n {
                one.tick(1);
            }
            many.tick(n);
            assert_eq!(one, many, "{mode:02X} {n}");
        }
    }
}

#[test]
fn timer_2_counts_how_often_pb6_falls() {
    let mut via = Via::new();
    via.write(14, 0xA0);
    via.write(11, 0x20);
    via.write(8, 3);
    via.write(9, 0);
    for n in 1..=3 {
        via.tick(100);
        assert!(!via.irq());
        via.set_port_b(0xBF);
        assert_eq!(via.irq(), n == 3);
        via.set_port_b(0xFF);
    }
}

#[test]
fn ca1_sets_its_flag_at_the_chosen_edge_and_a_read_of_port_a_clears_it() {
    let mut via = Via::new();
    via.write(14, 0x82);
    via.write(12, 0x01);
    via.set_ca1(false);
    assert!(!via.irq());
    via.set_ca1(true);
    assert!(via.irq());
    via.read(1);
    assert!(!via.irq());
}

#[test]
fn a_write_to_port_a_gives_ca2_a_pulse_of_a_cycle() {
    let mut via = Via::new();
    via.write(12, 0x0A);
    assert!(via.ca2());
    via.write(1, 0x55);
    assert!(!via.ca2());
    via.tick(1);
    assert!(via.ca2());
}

#[test]
fn eight_bits_shifted_with_the_bus_clock_take_a_cycle_and_two_for_each() {
    let mut via = Via::new();
    via.write(14, 0x84);
    via.write(11, 0x18);
    via.write(10, 0xF0);
    via.tick(16);
    assert!(!via.irq());
    via.tick(1);
    assert!(via.irq());
    assert_eq!(via.read(10), 0xF0);
}

#[test]
fn an_input_pin_reads_its_level_and_an_output_pin_its_register() {
    let mut v = Via::new();
    v.set_port_a(0x5A);
    v.set_port_b(0x0C);
    assert_eq!((v.read(1), v.read(0)), (0x5A, 0x0C));
    v.write(2, 0x03);
    v.write(0, 0x02);
    assert_eq!(v.port_b(), 0xFE);
    assert_eq!(v.read(0), 0x0E);
    v.write(3, 0xFF);
    v.write(1, 0x81);
    assert_eq!((v.port_a(), v.read(15)), (0x81, 0x81));
    v.reset();
    assert_eq!((v.port_a(), v.port_b()), (0xFF, 0xFF));
}

#[test]
fn timer_1_can_drive_pb7() {
    let mut v = Via::new();
    v.write(11, 0xC0);
    v.write(4, 2);
    v.write(5, 0);
    assert_eq!(v.port_b() & 0x80, 0);
    v.tick(4);
    assert_eq!(v.port_b() & 0x80, 0x80);
    v.tick(4);
    assert_eq!(v.port_b() & 0x80, 0);
}

#[test]
fn a_handshake_lowers_ca2_until_ca1_answers() {
    let mut v = Via::new();
    v.write(12, 0x08);
    assert!(v.ca2());
    v.write(1, 0x12);
    assert!(!v.ca2());
    v.set_ca1(false);
    assert!(v.ca2());
    assert_eq!(v.read(13) & flag::CA1, flag::CA1);
    v.read(1);
    assert_eq!(v.read(13) & flag::CA1, 0);
    v.write(12, 0x0A);
    v.write(1, 0);
    assert!(!v.ca2());
    v.tick(1);
    assert!(v.ca2(), "a pulse of one cycle");
}

#[test]
fn a_latched_port_keeps_what_the_edge_found() {
    let mut v = Via::new();
    v.write(11, 1);
    v.set_port_a(0x11);
    v.set_ca1(false);
    v.set_port_a(0x22);
    assert_eq!(v.read(1), 0x11);
    assert_eq!(v.read(1), 0x22);
}

#[test]
fn an_independent_ca2_keeps_its_flag_when_the_port_is_read() {
    let mut v = Via::new();
    for (pcr, kept) in [(0x00, 0), (0x02, flag::CA2)] {
        v.write(12, pcr);
        v.set_ca2(true);
        v.set_ca2(false);
        v.read(1);
        assert_eq!(v.read(13) & flag::CA2, kept);
        v.write(13, 0x7F);
    }
}

#[test]
fn eight_bits_are_shifted_out_highest_first() {
    let mut v = Via::new();
    v.write(11, 0x18);
    v.write(10, 0xA5);
    let mut got = 0u8;
    let mut clock = v.cb1();
    for _ in 0..40 {
        v.tick(1);
        if v.cb1() && !clock {
            got = got << 1 | u8::from(v.cb2());
        }
        clock = v.cb1();
    }
    assert_eq!(got, 0xA5);
    assert_eq!(v.read(13) & flag::SHIFT, flag::SHIFT);
}

#[test]
fn bits_are_shifted_in_by_an_outside_clock() {
    let mut v = Via::new();
    v.write(11, 0x0C);
    v.read(10);
    for bit in [true, false, true, true, false, false, true, false] {
        v.set_cb1(false);
        v.set_cb2(bit);
        v.set_cb1(true);
    }
    assert_eq!(v.read(13) & flag::SHIFT, flag::SHIFT);
    assert_eq!(v.read(10), 0xB2);
}

#[test]
fn a_timer_shows_its_count_in_the_cycle_after_the_write_and_ffff_before_it_runs_again() {
    let mut v = Via::new();
    v.write(11, 0x40);
    for (r, x) in [(4, 2), (5, 0), (8, 2), (9, 0)] {
        v.write(r, x);
    }
    let mut seen = Vec::new();
    for _ in 0..6 {
        v.tick(1);
        seen.push((v.read(5), v.read(4), v.read(9), v.read(8)));
    }
    let (f, z) = (0xFF, 0);
    let want =
        [(z, 2, z, 2), (z, 1, z, 1), (z, 0, z, 0), (f, f, f, f), (z, 2, f, 0xFE), (z, 1, f, 0xFD)];
    assert_eq!(seen, want);
}

#[test]
fn an_outside_clock_is_told_every_eight_pulses() {
    let mut v = Via::new();
    v.write(11, 0x0C);
    v.write(14, 0x80 | flag::SHIFT);
    for n in 1..=24 {
        v.set_cb1(false);
        v.set_cb1(true);
        assert_eq!(v.irq(), n % 8 == 0);
        v.write(13, flag::SHIFT);
    }
}

#[test]
fn the_cycles_to_an_interrupt_are_those_until_it_comes() {
    let mut x = 0x2545_F491_u32;
    let mut random = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x >> 8
    };
    for _ in 0..4_000 {
        let mut v = Via::new();
        v.write(14, 0x80 | random() as u8 & 0x64);
        for _ in 0..8 {
            let r = [4, 5, 6, 7, 8, 9, 10, 11][random() as usize % 8];
            v.write(r, if matches!(r, 5 | 7 | 9) { 0 } else { random() as u8 });
            v.tick(random() % 40);
            v.write(13, 0x7F);
        }
        let n = v.cycles_to_irq();
        if n == u32::MAX {
            v.tick(100_000);
            assert!(!v.irq());
        } else {
            v.tick(n - 1);
            assert!(!v.irq(), "{n} {v:?}");
            v.tick(1);
            assert!(v.irq(), "{n} {v:?}");
        }
    }
}

#[test]
fn the_saved_layout_is_the_first_one() {
    let mut v = Via::new();
    v.write(11, 0x41);
    let mut io = StateIo::save();
    v.state(&mut io);
    let mut back = Via::new();
    back.state(&mut StateIo::load(io.into_bytes()));
    assert_eq!(v, back);
    let mut probe = StateIo::probe();
    v.state(&mut probe);
    assert_eq!(
        probe.shape(),
        "6522v1{1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,2,1,2,1,1,2,1,1,1,1,1,4,1,1,1,1,1,1,}"
    );
}
