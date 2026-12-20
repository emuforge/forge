use forge_state::{StateIo, Stateful};

use crate::{Via6522, flag};

#[test]
fn an_input_pin_reads_its_level_and_an_output_pin_its_register() {
    let mut v = Via6522::new();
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
fn timer_1_ends_once_or_for_ever() {
    let mut v = Via6522::new();
    v.write(14, 0x80 | flag::T1);
    v.write(4, 10);
    v.write(5, 0);
    assert_eq!(v.cycles_to_irq(), 12);
    v.run(11);
    assert!(!v.irq());
    v.run(1);
    assert!(v.irq());
    assert_eq!(v.read(13), 0x80 | flag::T1);
    v.read(4);
    assert!(!v.irq());
    v.run(200_000);
    assert!(!v.irq(), "one shot");
    v.write(11, 0x40);
    v.write(5, 0);
    for _ in 0..3 {
        v.run(12);
        assert!(v.irq());
        v.read(4);
    }
    v.run(11);
    assert!(!v.irq());
}

#[test]
fn timer_1_can_drive_pb7() {
    let mut v = Via6522::new();
    v.write(11, 0xC0);
    v.write(4, 2);
    v.write(5, 0);
    assert_eq!(v.port_b() & 0x80, 0);
    v.run(4);
    assert_eq!(v.port_b() & 0x80, 0x80);
    v.run(4);
    assert_eq!(v.port_b() & 0x80, 0);
}

#[test]
fn timer_2_counts_cycles_or_pulses_on_pb6() {
    let mut v = Via6522::new();
    v.write(8, 3);
    v.write(9, 0);
    v.run(4);
    assert_eq!(v.read(13) & flag::T2, 0);
    v.run(1);
    assert_eq!(v.read(13) & flag::T2, flag::T2);
    v.write(11, 0x20);
    v.write(9, 0);
    v.run(1000);
    assert_eq!(v.read(8), 3);
    v.set_port_b(0xBF);
    v.set_port_b(0xFF);
    v.set_port_b(0xBF);
    assert_eq!(v.read(8), 1);
}

#[test]
fn a_handshake_lowers_ca2_until_ca1_answers() {
    let mut v = Via6522::new();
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
    v.run(1);
    assert!(v.ca2(), "a pulse of one cycle");
}

#[test]
fn a_latched_port_keeps_what_the_edge_found() {
    let mut v = Via6522::new();
    v.write(11, 1);
    v.set_port_a(0x11);
    v.set_ca1(false);
    v.set_port_a(0x22);
    assert_eq!(v.read(1), 0x11);
    assert_eq!(v.read(1), 0x22);
}

#[test]
fn an_independent_ca2_keeps_its_flag_when_the_port_is_read() {
    let mut v = Via6522::new();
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
    let mut v = Via6522::new();
    v.write(11, 0x18);
    v.write(10, 0xA5);
    let mut got = 0u8;
    let mut clock = v.cb1();
    for _ in 0..40 {
        v.run(1);
        if v.cb1() && !clock {
            got = got << 1 | u8::from(v.cb2());
        }
        clock = v.cb1();
    }
    assert_eq!(got, 0xA5);
    assert_eq!(v.read(13) & flag::SR, flag::SR);
}

#[test]
fn bits_are_shifted_in_by_an_outside_clock() {
    let mut v = Via6522::new();
    v.write(11, 0x0C);
    v.read(10);
    for bit in [true, false, true, true, false, false, true, false] {
        v.set_cb1(false);
        v.set_cb2(bit);
        v.set_cb1(true);
    }
    assert_eq!(v.read(13) & flag::SR, flag::SR);
    assert_eq!(v.read(10), 0xB2);
}

#[test]
fn many_cycles_at_once_are_the_same_as_one_at_a_time() {
    let mut a = Via6522::new();
    for (r, v) in [(11, 0x54), (4, 7), (5, 0), (8, 5), (9, 0), (10, 0x3C)] {
        a.write(r, v);
    }
    let mut b = a.clone();
    a.run(1234);
    for _ in 0..1234 {
        b.run(1);
    }
    assert_eq!(a, b);
}

#[test]
fn the_saved_layout_is_the_first_one() {
    let mut v = Via6522::new();
    v.write(11, 0x41);
    let mut io = StateIo::save();
    v.state(&mut io);
    let mut back = Via6522::new();
    back.state(&mut StateIo::load(io.into_bytes()));
    assert_eq!(v, back);
    let mut probe = StateIo::probe();
    v.state(&mut probe);
    assert_eq!(
        probe.shape(),
        "6522v1{1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,2,2,1,2,1,1,1,1,1,2,1,1,}"
    );
}
