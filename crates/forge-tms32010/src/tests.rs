use super::*;

#[derive(Default)]
struct Pins {
    ports: [u16; 8],
    bio: bool,
    int: bool,
}

impl Bus for Pins {
    fn input(&mut self, port: u8) -> u16 {
        self.ports[usize::from(port)]
    }
    fn output(&mut self, port: u8, v: u16) {
        self.ports[usize::from(port)] = v;
    }
    fn bio(&mut self) -> bool {
        self.bio
    }
    fn interrupt(&mut self) -> bool {
        self.int
    }
}

fn run(program: &[u16], steps: usize) -> (Tms32010, Pins) {
    let (mut c, mut pins) = (Tms32010::new(program, RAM_32010), Pins::default());
    for _ in 0..steps {
        c.step(&mut pins);
    }
    (c, pins)
}

#[test]
fn a_sum_stays_at_the_limit_only_in_overflow_mode() {
    // LACK 1; SACL 0; ZALH 0 (1 << 16)... 0x7FFF in the upper half, twice.
    let program = [0x7E7F, 0x5000, 0x2800, 0x5001, 0x6501, 0x6001];
    let (c, _) = run(&program, 6);
    assert_eq!((c.acc as u32, c.ov), (0xFE00_0000, true));
    let mut limited = vec![0x7F8B];
    limited.extend(program);
    let (c, _) = run(&limited, 7);
    assert_eq!((c.acc, c.ov), (i32::MAX, true));
}

#[test]
fn a_product_is_signed_and_its_constant_has_thirteen_bits() {
    // LACK 3; SACL 0; LT 0; MPYK -2; PAC
    let (c, _) = run(&[0x7E03, 0x5000, 0x6A00, 0x9FFE, 0x7F8E], 5);
    assert_eq!(c.acc, -6);
}

#[test]
fn an_auxiliary_register_counts_in_nine_bits() {
    // LARK AR0,0; LARP 0; MAR *-
    let (c, _) = run(&[0x7000, 0x6880, 0x6898], 3);
    assert_eq!(c.ar[0], 0x1FF);
    // BANZ looks before it counts.
    let (c, _) = run(&[0x7001, 0x6880, 0xF400, 0x0010], 3);
    assert_eq!((c.pc, c.ar[0]), (0x10, 0));
}

#[test]
fn sixteen_conditional_subtractions_divide() {
    // 100 / 7: LACK 7; SACL 0; LACK 100; 16 times SUBC 0
    let mut program = vec![0x7E07, 0x5000, 0x7E64];
    program.extend([0x6400; 16]);
    let (c, _) = run(&program, 19);
    assert_eq!((c.acc & 0xFFFF, c.acc >> 16), (14, 2));
}

#[test]
fn an_interrupt_waits_for_the_instruction_after_eint() {
    let mut c = Tms32010::new(&[0x7F82, 0x7E01, 0x7F80, 0x7F8D], RAM_32010);
    let mut pins = Pins { int: true, ..Pins::default() };
    c.step(&mut pins);
    c.step(&mut pins);
    assert_eq!((c.pc, c.acc), (2, 1));
    c.step(&mut pins);
    assert_eq!((c.pc, c.stack[0], c.intm), (2, 2, true));
}

#[test]
fn a_table_is_read_through_the_accumulator() {
    let (c, _) = run(&[0x7E03, 0x6705, 0x2005, 0x1234], 3);
    assert_eq!(c.acc, 0x1234);
    assert_eq!(c.cycles, 1 + 3 + 1);
}

#[test]
fn a_tms32010_has_144_words_and_a_tms320c15_has_256() {
    // LDPK 1; LACK 9; SACL $10; LAC $10: word 144
    let program = [0x6E01, 0x7E09, 0x5010, 0x2010];
    assert_eq!(run(&program, 4).0.acc, 0);
    let mut c = Tms32010::new(&program, RAM_320C15);
    for _ in 0..4 {
        c.step(&mut Pins::default());
    }
    assert_eq!(c.acc, 9);
}

#[test]
fn ports_and_the_bio_pin_reach_the_outside() {
    // IN 0,PA1; OUT 0,PA2; BIOZ 0
    let mut c = Tms32010::new(&[0x4100, 0x4A00, 0xF600, 0x0000], RAM_32010);
    let mut pins = Pins { bio: true, ..Pins::default() };
    pins.ports[1] = 0xBEEF;
    for _ in 0..3 {
        c.step(&mut pins);
    }
    assert_eq!((pins.ports[2], c.pc, c.cycles), (0xBEEF, 0, 6));
}

#[test]
fn a_savestate_goes_on_like_the_original() {
    let program = [0x7E07, 0x5000, 0x6A00, 0x8005, 0x7F8F, 0xF900, 0x0002];
    let (mut a, _) = run(&program, 9);
    let mut io = StateIo::save();
    a.state(&mut io);
    let bytes = io.into_bytes();
    let mut b = Tms32010::new(&program, RAM_32010);
    let mut io = StateIo::load(bytes);
    b.state(&mut io);
    for _ in 0..9 {
        a.step(&mut Pins::default());
        b.step(&mut Pins::default());
    }
    assert_eq!((a.acc, a.pc, a.cycles), (b.acc, b.pc, b.cycles));
}
