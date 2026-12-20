//! Instructions checked against the manual's definitions, on 1 MiB of RAM with a board that
//! answers nothing else.

use forge_state::{StateIo, Stateful};

use crate::{Acknowledge, Bus, Cpu, flag, reg, seg};

const SIZE: usize = 1 << 20;

#[derive(Clone, PartialEq)]
struct Ram {
    mem: Vec<u8>,
    /// Memory is declared pure, plain and (below 64 KiB) constant.
    pure: bool,
    vector: u8,
    reads: u64,
    ports: Vec<(u16, u8, u32)>,
}

impl Ram {
    fn new() -> Self {
        Self { mem: vec![0; SIZE], pure: false, vector: 0x20, reads: 0, ports: Vec::new() }
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        self.mem[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.mem[at..at + 4].try_into().expect("four bytes"))
    }
}

impl Bus for Ram {
    fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
        self.reads += 1;
        self.mem[addr as usize % SIZE]
    }

    fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
        self.mem[addr as usize % SIZE] = val;
    }

    fn code_is_constant(&self, addr: u32) -> bool {
        self.pure && addr < 0x1_0000
    }

    fn port_read(&mut self, port: u16, size: u8, _at: u64) -> u32 {
        self.ports.push((port, size, u32::MAX));
        0x1234_5678
    }

    fn port_write(&mut self, port: u16, size: u8, val: u32, _at: u64) {
        self.ports.push((port, size, val));
    }

    fn acknowledge_irq(&mut self, _at: u64) -> Acknowledge {
        Acknowledge { vector: self.vector, still_asserted: false }
    }

    fn read_is_pure(&self, _addr: u32) -> bool {
        self.pure
    }

    fn write_is_plain(&self, _addr: u32) -> bool {
        self.pure
    }
}

const GDT: usize = 0x800;
const IDT: usize = 0x900;
const CODE: u32 = 0x1000;
const STACK: u32 = 0x8000;

/// A descriptor for the tables.
fn descriptor(base: u32, limit: u32, access: u8, flags: u8) -> [u8; 8] {
    let [l0, l1, l2, _] = limit.to_le_bytes();
    let [b0, b1, b2, b3] = base.to_le_bytes();
    [l0, l1, b0, b1, b2, access, flags << 4 | l2, b3]
}

/// An interrupt (`kind` 14) or trap (15) gate to `08:off`.
fn gate(off: u32, kind: u8) -> [u8; 8] {
    let [o0, o1, o2, o3] = off.to_le_bytes();
    [o0, o1, 8, 0, 0, 0x80 | kind, o2, o3]
}

/// A processor in flat 32-bit protected mode at `code`, put there by its own instructions from
/// reset: selector 8 is code, 10h data, 1Bh and 23h the same at level 3, 28h a TSS.
fn flat(code: &[u8]) -> (Cpu, Ram) {
    let mut ram = Ram::new();
    ram.put(0xf_fff0, &[0xea, 0x00, 0x01, 0x00, 0x00]);
    #[rustfmt::skip]
    ram.put(0x100, &[
        0x66, 0x0f, 0x01, 0x16, 0x00, 0x02, // LGDT [200h]
        0x66, 0x0f, 0x01, 0x1e, 0x08, 0x02, // LIDT [208h]
        0x0f, 0x20, 0xc0,                   // MOV EAX, CR0
        0x0c, 0x01,                         // OR AL, 1
        0x0f, 0x22, 0xc0,                   // MOV CR0, EAX
        0x66, 0xea, 0x50, 0x01, 0, 0, 8, 0, // JMP 8:150h
    ]);
    #[rustfmt::skip]
    ram.put(0x150, &[
        0x66, 0xb8, 0x10, 0x00,             // MOV AX, 10h
        0x8e, 0xd8, 0x8e, 0xc0, 0x8e, 0xd0, // MOV DS, AX; MOV ES, AX; MOV SS, AX
        0xbc, 0x00, 0x80, 0x00, 0x00,       // MOV ESP, 8000h
        0x66, 0xb8, 0x28, 0x00,             // MOV AX, 28h
        0x0f, 0x00, 0xd8,                   // LTR AX
        0x31, 0xc0,                         // XOR EAX, EAX
        0xe9, 0x93, 0x0e, 0x00, 0x00,       // JMP 1000h
    ]);
    ram.put(0x200, &[0x2f, 0x00, 0x00, 0x08, 0x00, 0x00]);
    ram.put(0x208, &[0xff, 0x07, 0x00, 0x09, 0x00, 0x00]);
    for (n, d) in [
        descriptor(0, 0, 0, 0),
        descriptor(0, 0xf_ffff, 0x9a, 0xc),
        descriptor(0, 0xf_ffff, 0x92, 0xc),
        descriptor(0, 0xf_ffff, 0xfa, 0xc),
        descriptor(0, 0xf_ffff, 0xf2, 0xc),
        descriptor(0x600, 0x67, 0x89, 0),
    ]
    .iter()
    .enumerate()
    {
        ram.put(GDT + 8 * n, d);
    }
    // The TSS's level 0 stack: 10h:7000h.
    ram.put(0x604, &[0x00, 0x70, 0, 0, 0x10, 0]);
    ram.put(CODE as usize, code);
    let mut cpu = Cpu::new();
    for _ in 0..32 {
        if cpu.linear_ip() == CODE {
            break;
        }
        cpu.step(&mut ram);
    }
    assert_eq!((cpu.linear_ip(), cpu.reg(reg::ESP)), (CODE, STACK), "protected mode was entered");
    cpu.core.taken = 0;
    cpu.set_cycles(0);
    (cpu, ram)
}

/// Runs `code` from its first byte to its last.
fn run(cpu: &mut Cpu, ram: &mut Ram, code: &[u8]) {
    let end = cpu.linear_ip() + code.len() as u32;
    ram.put(cpu.linear_ip() as usize, code);
    for _ in 0..10_000 {
        if cpu.linear_ip() == end {
            return;
        }
        cpu.step(ram);
    }
    panic!("the code did not end");
}

/// The flags and result of an 8-bit operation by the manual's definition: carry, parity,
/// auxiliary carry, zero, sign, overflow.
fn expected(op: u8, a: u8, b: u8, carry: u8) -> (u8, u32) {
    let (a16, b16, c16) = (u16::from(a), u16::from(b), u16::from(carry));
    let (wa, wb, wc) = (i16::from(a as i8), i16::from(b as i8), i16::from(carry));
    let (r, cf, af, signed) = match op {
        0 | 2 => {
            let r = a16 + b16 + c16;
            (r as u8, r > 0xff, (a & 15) + (b & 15) + carry > 15, wa + wb + wc)
        }
        _ => {
            let r = a16.wrapping_sub(b16 + c16);
            (r as u8, a16 < b16 + c16, (a & 15) < (b & 15) + carry, wa - wb - wc)
        }
    };
    let of = i8::try_from(signed).is_err();
    let mut flags = u32::from(cf) | u32::from(af) << 4 | u32::from(of) << 11;
    flags |= u32::from(r.count_ones() % 2 == 0) << 2;
    flags |= u32::from(r == 0) << 6 | u32::from(r >> 7) << 7;
    (r, flags)
}

const ARITHMETIC: u32 = flag::CF | flag::PF | flag::AF | flag::ZF | flag::SF | flag::OF;

#[test]
fn adds_and_subtracts_give_the_manuals_flags_for_every_byte_pair() {
    let (mut cpu, mut ram) = flat(&[]);
    for op in [0u8, 2, 3, 5] {
        // op AL, BL
        ram.put(CODE as usize, &[op << 3, 0xd8]);
        for pair in 0..=0x1_ffffu32 {
            let (a, b, carry) = (pair as u8, (pair >> 8) as u8, (pair >> 16) as u8);
            let carry_in = if op == 2 || op == 3 { carry } else { 0 };
            cpu.set_reg(reg::EAX, u32::from(a));
            cpu.set_reg(reg::EBX, u32::from(b));
            cpu.core.set_eflags(u32::from(carry));
            cpu.core.eip = CODE;
            cpu.step(&mut ram);
            let (r, flags) = expected(op, a, b, carry_in);
            assert_eq!(
                (cpu.reg(reg::EAX), cpu.eflags() & ARITHMETIC),
                (u32::from(r), flags),
                "op {op} {a:02x} {b:02x} carry {carry_in}"
            );
        }
    }
}

#[test]
fn every_condition_reads_its_flags() {
    let (mut cpu, _) = flat(&[]);
    for bits in 0..32u32 {
        let [cf, pf, zf, sf, of] = [0, 1, 2, 3, 4].map(|n| bits >> n & 1 != 0);
        let mut val = 0;
        for (on, bit) in
            [(cf, flag::CF), (pf, flag::PF), (zf, flag::ZF), (sf, flag::SF), (of, flag::OF)]
        {
            val |= if on { bit } else { 0 };
        }
        cpu.core.set_eflags(val);
        assert_eq!(cpu.eflags() & ARITHMETIC, val);
        let want = [of, cf, zf, cf || zf, sf, pf, sf != of, zf || sf != of];
        for (n, want) in want.into_iter().enumerate() {
            assert_eq!(cpu.core.condition(2 * n as u8), want, "condition {n} of {val:x}");
            assert_eq!(cpu.core.condition(2 * n as u8 + 1), !want);
        }
    }
}

#[test]
fn inc_and_dec_keep_the_carry() {
    let (mut cpu, mut ram) = flat(&[]);
    // STC; MOV EAX, -1; INC EAX
    run(&mut cpu, &mut ram, &[0xf9, 0xb8, 0xff, 0xff, 0xff, 0xff, 0x40]);
    assert_eq!(cpu.reg(reg::EAX), 0);
    assert_eq!(cpu.eflags() & (flag::CF | flag::ZF), flag::CF | flag::ZF);
    // CLC; DEC EAX
    run(&mut cpu, &mut ram, &[0xf8, 0x48]);
    assert_eq!(cpu.reg(reg::EAX), u32::MAX);
    assert_eq!(cpu.eflags() & (flag::CF | flag::ZF | flag::SF), flag::SF);
}

#[test]
fn rotates_through_the_carry_turn_one_bit_at_a_time() {
    let (mut cpu, _) = flat(&[]);
    for count in 0..32 {
        for (a, carry) in [(0x1234_5678, 0), (0x8000_0001, 1), (0xffff_0000, 1)] {
            let (mut left, mut c) = (a, carry);
            for _ in 0..count {
                (left, c) = (left << 1 | c, left >> 31);
            }
            cpu.core.set_eflags(carry);
            assert_eq!(cpu.core.shift::<4>(2, a, count), left);
            assert_eq!(cpu.eflags() & 1, c);
            // Turning back gives the first value again.
            assert_eq!(cpu.core.shift::<4>(3, left, count), a);
            assert_eq!(cpu.eflags() & 1, carry);
        }
    }
}

#[test]
fn addresses_are_made_of_base_index_scale_and_displacement() {
    let (mut cpu, mut ram) = flat(&[]);
    cpu.set_reg(reg::EBX, 0x2000);
    cpu.set_reg(reg::ESI, 0x30);
    ram.put(0x20c4, &0x89ab_cdefu32.to_le_bytes());
    // MOV EAX, [EBX+ESI*4+4]; LEA ECX, [EBX+ESI*4+4]
    run(&mut cpu, &mut ram, &[0x8b, 0x44, 0xb3, 0x04, 0x8d, 0x4c, 0xb3, 0x04]);
    assert_eq!((cpu.reg(reg::EAX), cpu.reg(reg::ECX)), (0x89ab_cdef, 0x20c4));
    // MOVSX EDX, BYTE [20C7h]; MOVZX EDX, WORD [20C6h], the first by a 16-bit address.
    run(&mut cpu, &mut ram, &[0x67, 0x0f, 0xbe, 0x16, 0xc7, 0x20]);
    assert_eq!(cpu.reg(reg::EDX), 0xffff_ff89);
    run(&mut cpu, &mut ram, &[0x0f, 0xb7, 0x15, 0xc6, 0x20, 0, 0]);
    assert_eq!(cpu.reg(reg::EDX), 0x89ab);
}

#[test]
fn clocks_are_the_manuals() {
    let cases: [(&[u8], u64); 18] = [
        (&[0x89, 0xd8], 2),                       // MOV EAX, EBX
        (&[0x8b, 0x03], 4),                       // MOV EAX, [EBX]
        (&[0x03, 0x03], 6),                       // ADD EAX, [EBX]
        (&[0x01, 0x03], 7),                       // ADD [EBX], EAX
        (&[0x03, 0x04, 0x33], 7),                 // ADD EAX, [EBX+ESI]
        (&[0x39, 0x03], 5),                       // CMP [EBX], EAX
        (&[0xd1, 0xe0], 3),                       // SHL EAX, 1
        (&[0xd1, 0x13], 10),                      // RCL [EBX], 1
        (&[0x50], 2),                             // PUSH EAX
        (&[0x58], 4),                             // POP EAX
        (&[0x60], 18),                            // PUSHAD
        (&[0x75, 0x00], 8),                       // JNZ taken: 7+m, to a NOP
        (&[0x74, 0x00], 3),                       // JZ not taken
        (&[0xf7, 0xf1], 38),                      // DIV ECX
        (&[0xf7, 0xe1], 9 + 5),                   // MUL ECX of 100h: 6 + 8 bits
        (&[0x0f, 0xbd, 0xc1], 10 + 3 * 23),       // BSR EAX, ECX
        (&[0xf3, 0xaa], 5 + 5 * 0x100),           // REP STOSB
        (&[0xe8, 0x00, 0x00, 0x00, 0x00], 7 + 1), // CALL, to a NOP
    ];
    for (code, clocks) in cases {
        let (mut cpu, mut ram) = flat(code);
        cpu.set_reg(reg::EBX, 0x2000);
        cpu.set_reg(reg::EDI, 0x3000);
        cpu.set_reg(reg::ECX, 0x100);
        cpu.set_reg(reg::EDX, 0);
        cpu.set_reg(reg::EAX, 1);
        cpu.core.set_eflags(0);
        // The NOP after it takes 3 clocks, and its one component counts after a branch.
        ram.put(CODE as usize + code.len(), &[0x90]);
        let end = CODE + code.len() as u32 + 1;
        while cpu.linear_ip() != end {
            cpu.step(&mut ram);
        }
        assert_eq!(cpu.cycles() - 3, clocks, "{code:02x?}");
    }
}

#[test]
fn reset_starts_at_the_top_of_memory_in_real_mode() {
    let cpu = Cpu::new();
    assert_eq!(cpu.linear_ip(), 0xffff_fff0);
    assert_eq!((cpu.selector(seg::CS), cpu.eip()), (0xf000, 0xfff0));
    assert_eq!((cpu.eflags(), cpu.cr0()), (2, 0));
}

#[test]
fn real_mode_interrupts_push_three_words() {
    let mut ram = Ram::new();
    ram.put(0xf_fff0, &[0xea, 0x00, 0x01, 0x20, 0x00]);
    // MOV SP, 2000h; STI; INT 40h; HLT
    ram.put(0x300, &[0xbc, 0x00, 0x20, 0xfb, 0xcd, 0x40, 0xf4]);
    ram.put(0x100, &[0x34, 0x12, 0x00, 0x10]);
    // MOV AX, 5; IRET
    ram.put(0x1_1234, &[0xb8, 0x05, 0x00, 0xcf]);
    let mut cpu = Cpu::new();
    for _ in 0..5 {
        cpu.step(&mut ram);
    }
    assert_eq!((cpu.linear_ip(), cpu.selector(seg::CS)), (0x1_1237, 0x1000));
    assert_eq!(cpu.reg(reg::ESP), 0x1ffa);
    assert_eq!(cpu.eflags() & flag::IF, 0);
    assert_eq!(ram.mem[0x1ffa..0x2000], [0x06, 0x01, 0x20, 0x00, 0x02, 0x02]);
    cpu.step(&mut ram);
    assert_eq!((cpu.linear_ip(), cpu.reg(reg::ESP)), (0x306, 0x2000));
    assert_ne!(cpu.eflags() & flag::IF, 0);
    cpu.step(&mut ram);
    assert!(cpu.halted());
}

#[test]
fn an_interrupt_gate_takes_the_external_vector_and_returns() {
    // STI; NOP; JMP $
    let (mut cpu, mut ram) = flat(&[0xfb, 0x90, 0xeb, 0xfe]);
    ram.put(IDT + 8 * 0x20, &gate(0x2000, 14));
    ram.put(0x2000, &[0x43, 0xcf]); // INC EBX; IRETD
    cpu.set_irq(true);
    cpu.step(&mut ram);
    assert_eq!(cpu.linear_ip(), CODE + 1);
    cpu.step(&mut ram);
    assert_eq!(cpu.linear_ip(), CODE + 2, "the instruction after STI runs first");
    cpu.step(&mut ram);
    assert_eq!(cpu.linear_ip(), 0x2000);
    assert!(!cpu.irq());
    assert_eq!(cpu.eflags() & flag::IF, 0);
    assert_eq!(ram.word(STACK as usize - 12), CODE + 2);
    assert_eq!(ram.word(STACK as usize - 8), 8);
    cpu.step(&mut ram);
    cpu.step(&mut ram);
    assert_eq!((cpu.linear_ip(), cpu.reg(reg::ESP)), (CODE + 2, STACK));
    assert_eq!(cpu.reg(reg::EBX), 1);
    assert_ne!(cpu.eflags() & flag::IF, 0);
}

#[test]
fn a_halted_processor_wakes_for_an_interrupt_and_goes_on_after_it() {
    // STI; HLT; INC ECX; JMP $
    let (mut cpu, mut ram) = flat(&[0xfb, 0xf4, 0x41, 0xeb, 0xfe]);
    ram.put(IDT + 8 * 0x20, &gate(0x2000, 14));
    ram.put(0x2000, &[0x43, 0xcf]);
    cpu.run(&mut ram, 1000);
    assert!(cpu.halted());
    assert_eq!(cpu.cycles(), 1000);
    cpu.set_irq(true);
    cpu.run(&mut ram, 2000);
    assert!(!cpu.halted());
    assert_eq!((cpu.reg(reg::EBX), cpu.reg(reg::ECX)), (1, 1));
}

#[test]
fn a_divide_error_points_at_the_division_and_changes_nothing() {
    // XOR ECX, ECX; DIV ECX
    let (mut cpu, mut ram) = flat(&[0x31, 0xc9, 0xf7, 0xf1]);
    ram.put(IDT, &gate(0x2000, 15));
    cpu.set_reg(reg::EAX, 77);
    cpu.step(&mut ram);
    cpu.step(&mut ram);
    assert_eq!(cpu.linear_ip(), 0x2000);
    assert_eq!(ram.word(STACK as usize - 12), CODE + 2);
    assert_eq!(cpu.reg(reg::EAX), 77);
}

#[test]
fn an_access_beyond_the_limit_is_a_protection_fault_with_its_code() {
    let (mut cpu, mut ram) = flat(&[]);
    ram.put(IDT + 8 * 13, &gate(0x2000, 14));
    // Selector 10h as a 4 KiB segment; MOV AX, 10h; MOV ES, AX; MOV EAX, ES:[FFDh]
    ram.put(GDT + 0x10, &descriptor(0, 0xfff, 0x92, 4));
    run(&mut cpu, &mut ram, &[0x66, 0xb8, 0x10, 0x00, 0x8e, 0xc0]);
    ram.put(CODE as usize + 6, &[0x26, 0xa1, 0xfd, 0x0f, 0, 0]);
    cpu.step(&mut ram);
    assert_eq!(cpu.linear_ip(), 0x2000);
    assert_eq!(ram.word(STACK as usize - 16), 0, "the error code");
    assert_eq!(ram.word(STACK as usize - 12), CODE + 6);
    // The last bytes inside the limit can be read.
    ram.put(0x2000, &[0x26, 0xa1, 0xfc, 0x0f, 0, 0]);
    cpu.step(&mut ram);
    assert_eq!(cpu.linear_ip(), 0x2006);
}

#[test]
fn a_bad_selector_faults_with_its_name() {
    let (mut cpu, mut ram) = flat(&[0x66, 0xb8, 0x38, 0x00, 0x8e, 0xd8]);
    ram.put(IDT + 8 * 13, &gate(0x2000, 14));
    cpu.step(&mut ram);
    cpu.step(&mut ram);
    assert_eq!(cpu.linear_ip(), 0x2000);
    assert_eq!(ram.word(STACK as usize - 16), 0x38);
    assert_eq!(cpu.selector(seg::DS), 0x10);
}

#[test]
fn a_fault_with_no_handler_ends_in_shutdown() {
    let (mut cpu, mut ram) = flat(&[0x0f, 0xff]);
    ram.put(0x208, &[0, 0]);
    cpu.core.idt.limit = 0;
    cpu.run(&mut ram, 500);
    assert!(cpu.shut_down());
    assert!(cpu.cycles() >= 500);
}

#[test]
fn an_interrupt_from_level_3_uses_the_level_0_stack_and_returns_out() {
    // PUSH 23h; PUSH 6000h; PUSHFD; PUSH 1Bh; PUSH 3000h; IRETD
    #[rustfmt::skip]
    let (mut cpu, mut ram) = flat(&[
        0x6a, 0x23, 0x68, 0x00, 0x60, 0, 0, 0x9c, 0x6a, 0x1b, 0x68, 0x00, 0x30, 0, 0, 0xcf,
    ]);
    ram.put(0x3000, &[0xeb, 0xfe]);
    ram.put(IDT + 8 * 0x20, &gate(0x2000, 14));
    ram.put(0x2000, &[0xcf]);
    for _ in 0..6 {
        cpu.step(&mut ram);
    }
    assert_eq!((cpu.linear_ip(), cpu.reg(reg::ESP)), (0x3000, 0x6000));
    assert_eq!((cpu.selector(seg::CS), cpu.selector(seg::SS)), (0x1b, 0x23));
    assert_eq!(cpu.selector(seg::DS), 0, "level 3 may not keep level 0 data");
    cpu.core.sys |= flag::IF;
    cpu.set_irq(true);
    cpu.step(&mut ram);
    assert_eq!((cpu.linear_ip(), cpu.reg(reg::ESP)), (0x2000, 0x7000 - 20));
    assert_eq!((cpu.selector(seg::CS), cpu.selector(seg::SS)), (8, 0x10));
    assert_eq!((ram.word(0x7000 - 4), ram.word(0x7000 - 8)), (0x23, 0x6000));
    cpu.step(&mut ram);
    assert_eq!((cpu.linear_ip(), cpu.reg(reg::ESP)), (0x3000, 0x6000));
    assert_eq!(cpu.selector(seg::CS), 0x1b);
}

#[test]
fn a_call_gate_copies_the_parameters_to_the_inner_stack() {
    #[rustfmt::skip]
    let (mut cpu, mut ram) = flat(&[
        0x6a, 0x23, 0x68, 0x00, 0x60, 0, 0, 0x9c, 0x6a, 0x1b, 0x68, 0x00, 0x30, 0, 0, 0xcf,
    ]);
    // Selector 38h: a 386 call gate of level 3 to 8:2000h with two parameters.
    ram.put(0x200, &[0x3f]);
    cpu.core.gdt.limit = 0x3f;
    ram.put(GDT + 0x38, &[0x00, 0x20, 8, 0, 2, 0xec, 0, 0]);
    // PUSH 11h; PUSH 22h; CALL 38h:0 / RETF 8
    ram.put(0x3000, &[0x6a, 0x11, 0x6a, 0x22, 0x9a, 0, 0, 0, 0, 0x38, 0]);
    ram.put(0x2000, &[0xca, 0x08, 0x00]);
    for _ in 0..9 {
        cpu.step(&mut ram);
    }
    assert_eq!((cpu.linear_ip(), cpu.reg(reg::ESP)), (0x2000, 0x7000 - 24));
    let frame: Vec<u32> = (0..6).map(|n| ram.word(0x7000 - 24 + 4 * n)).collect();
    assert_eq!(frame, [0x300b, 0x1b, 0x22, 0x11, 0x6000 - 8, 0x23]);
    cpu.step(&mut ram);
    assert_eq!((cpu.linear_ip(), cpu.reg(reg::ESP)), (0x300b, 0x6000));
}

#[test]
fn far_pointers_load_a_segment_and_a_register() {
    let (mut cpu, mut ram) = flat(&[]);
    ram.put(0x2000, &[0x78, 0x56, 0x34, 0x12, 0x10, 0x00]);
    run(&mut cpu, &mut ram, &[0x0f, 0xb4, 0x1d, 0x00, 0x20, 0, 0]); // LFS EBX, [2000h]
    assert_eq!((cpu.reg(reg::EBX), cpu.selector(seg::FS)), (0x1234_5678, 0x10));
}

#[test]
fn enter_builds_the_frame_that_leave_takes_down() {
    let (mut cpu, mut ram) = flat(&[]);
    cpu.set_reg(reg::EBP, 0x5000);
    ram.put(0x4ffc, &0xaaaa_5555u32.to_le_bytes());
    run(&mut cpu, &mut ram, &[0xc8, 0x10, 0x00, 0x02]); // ENTER 16, 2
    assert_eq!(cpu.reg(reg::EBP), STACK - 4);
    assert_eq!(cpu.reg(reg::ESP), STACK - 12 - 16);
    assert_eq!(ram.word(STACK as usize - 4), 0x5000);
    assert_eq!(ram.word(STACK as usize - 8), 0xaaaa_5555);
    assert_eq!(ram.word(STACK as usize - 12), STACK - 4);
    run(&mut cpu, &mut ram, &[0xc9]);
    assert_eq!((cpu.reg(reg::EBP), cpu.reg(reg::ESP)), (0x5000, STACK));
}

#[test]
fn a_repeated_move_cut_by_runs_is_the_same_as_one_run() {
    let code = [0xf3, 0xa5, 0xeb, 0xfe]; // REP MOVSD; JMP $
    let make = || {
        let (mut cpu, mut ram) = flat(&code);
        for n in 0..0x100 {
            ram.mem[0x4000 + n] = n as u8 ^ 0x5a;
        }
        cpu.set_reg(reg::ESI, 0x4000);
        cpu.set_reg(reg::EDI, 0x5000);
        cpu.set_reg(reg::ECX, 0x40);
        (cpu, ram)
    };
    let (mut whole, mut ram) = make();
    whole.run(&mut ram, 5 + 4 * 0x40);
    assert_eq!((whole.linear_ip(), whole.cycles()), (CODE + 2, 5 + 4 * 0x40));
    let (mut cut, mut cut_ram) = make();
    let mut until = 0;
    while cut.linear_ip() == CODE {
        until += 7;
        cut.run(&mut cut_ram, until);
    }
    assert_eq!(cut.cycles(), whole.cycles());
    assert_eq!(cut.reg(reg::EDI), 0x5100);
    assert!(ram.mem == cut_ram.mem);
    assert_eq!(ram.mem[0x4000..0x4100], ram.mem[0x5000..0x5100]);
}

#[test]
fn compares_stop_at_the_first_match_or_difference() {
    let (mut cpu, mut ram) = flat(&[]);
    ram.put(0x4000, b"abcdefgh");
    ram.put(0x5000, b"abcdxfgh");
    cpu.set_reg(reg::ESI, 0x4000);
    cpu.set_reg(reg::EDI, 0x5000);
    cpu.set_reg(reg::ECX, 8);
    run(&mut cpu, &mut ram, &[0xf3, 0xa6]); // REPE CMPSB
    assert_eq!((cpu.reg(reg::ECX), cpu.reg(reg::ESI)), (3, 0x4005));
    cpu.set_reg(reg::EDI, 0x5000);
    cpu.set_reg(reg::ECX, 8);
    cpu.set_reg(reg::EAX, u32::from(b'x'));
    run(&mut cpu, &mut ram, &[0xf2, 0xae]); // REPNE SCASB
    assert_eq!((cpu.reg(reg::ECX), cpu.reg(reg::EDI)), (3, 0x5005));
}

#[test]
fn port_instructions_reach_the_bus_with_their_size() {
    let (mut cpu, mut ram) = flat(&[]);
    cpu.set_reg(reg::EDX, 0x3f8);
    // IN AL, 60h; OUT DX, AX; IN EAX, DX
    run(&mut cpu, &mut ram, &[0xe4, 0x60, 0x66, 0xef, 0xed]);
    assert_eq!(ram.ports, [(0x60, 1, u32::MAX), (0x3f8, 2, 0x78), (0x3f8, 4, u32::MAX)]);
    assert_eq!(cpu.reg(reg::EAX), 0x1234_5678);
}

#[test]
fn opcodes_of_later_processors_are_undefined() {
    // BSWAP EAX, CPUID, a locked register operation
    for code in [&[0x0f, 0xc8][..], &[0x0f, 0xa2], &[0xf0, 0x01, 0xd8]] {
        let (mut cpu, mut ram) = flat(code);
        ram.put(IDT + 8 * 6, &gate(0x2000, 14));
        cpu.step(&mut ram);
        assert_eq!(cpu.linear_ip(), 0x2000, "{code:02x?}");
    }
}

#[test]
fn the_single_step_trap_comes_after_each_instruction() {
    let (mut cpu, mut ram) = flat(&[0x90, 0x90]);
    ram.put(IDT + 8, &gate(0x2000, 14));
    ram.put(0x2000, &[0xcf]);
    cpu.core.set_eflags(flag::TF);
    cpu.step(&mut ram);
    assert_eq!((cpu.linear_ip(), ram.word(STACK as usize - 12)), (0x2000, CODE + 1));
    cpu.step(&mut ram);
    assert_eq!(cpu.linear_ip(), CODE + 1);
}

/// Runs the same code with and without the wait-loop skip and compares them after every run.
fn both(
    code: &[u8],
    prepare: impl Fn(&mut Cpu, &mut Ram),
    poke: impl Fn(u64, &mut Cpu, &mut Ram),
) -> f64 {
    let make = |skip: bool| {
        let (mut cpu, mut ram) = flat(code);
        ram.pure = true;
        cpu.set_idle_skip(skip);
        prepare(&mut cpu, &mut ram);
        ram.reads = 0;
        (cpu, ram)
    };
    let (mut a, mut a_ram) = make(true);
    let (mut b, mut b_ram) = make(false);
    for n in 1..60u64 {
        let until = n * 1009;
        a.run(&mut a_ram, until);
        b.run(&mut b_ram, until);
        assert_eq!(a.core, b.core, "run {n}");
        assert!(a_ram.mem == b_ram.mem, "run {n}");
        poke(n, &mut a, &mut a_ram);
        poke(n, &mut b, &mut b_ram);
    }
    a_ram.reads as f64 / b_ram.reads as f64
}

#[test]
fn a_poll_is_passed_and_left_when_an_interrupt_changes_memory() {
    // STI; CMP [3000h], 0; JE -9; INC EDX; MOV [3000h], 0; JMP to the CMP
    #[rustfmt::skip]
    let code = [
        0xfb,
        0x83, 0x3d, 0x00, 0x30, 0, 0, 0x00, 0x74, 0xf7,
        0x42, 0xc7, 0x05, 0x00, 0x30, 0, 0, 0, 0, 0, 0, 0xeb, 0xea,
    ];
    let share = both(
        &code,
        |_, ram| {
            ram.put(IDT + 8 * 0x20, &gate(0x2000, 14));
            ram.put(0x2000, &[0xff, 0x05, 0x00, 0x30, 0, 0, 0xcf]); // INC [3000h]; IRETD
        },
        |n, cpu, _| {
            if n % 3 == 0 {
                cpu.set_irq(true);
            }
        },
    );
    assert!(share < 0.2, "the wait was passed ({share})");
}

#[test]
fn a_loop_that_counts_is_stepped() {
    // MOV ECX, 5000; DEC ECX; JNZ -3; INC [3000h]; JMP $
    let code = [0xb9, 0x88, 0x13, 0, 0, 0x49, 0x75, 0xfd, 0xff, 0x05, 0x00, 0x30, 0, 0, 0xeb, 0xfe];
    both(&code, |_, _| {}, |_, _, _| {});
}

#[test]
fn a_savestate_goes_on_as_the_processor_did() {
    // A program with flags, a stack and a repeated store in progress.
    let code = [0x83, 0xe8, 0x07, 0x50, 0xb9, 0x00, 0x02, 0, 0, 0xf3, 0xaa, 0x59, 0xeb, 0xf2];
    let (mut cpu, mut ram) = flat(&code);
    cpu.set_reg(reg::EDI, 0x9000);
    cpu.run(&mut ram, 700);
    let mut io = StateIo::save_into(Vec::new());
    cpu.state(&mut io);
    let mut io = StateIo::load(io.into_bytes());
    let mut other = Cpu::new();
    other.state(&mut io);
    assert_eq!(io.failed(), None);
    let mut other_ram = ram.clone();
    cpu.run(&mut ram, 20_000);
    other.run(&mut other_ram, 20_000);
    assert!(ram.mem == other_ram.mem);
    assert_eq!((cpu.linear_ip(), cpu.cycles()), (other.linear_ip(), other.cycles()));
    assert_eq!(cpu.eflags(), other.eflags());
    for n in 0..8 {
        assert_eq!(cpu.reg(n), other.reg(n));
    }
}

#[test]
fn the_saved_layout_is_version_1() {
    let mut io = StateIo::save_into(Vec::new());
    Cpu::new().state(&mut io);
    let bytes = io.into_bytes();
    let sections = forge_state::check(&bytes).expect("a whole state");
    assert_eq!(sections, [*b"I386"]);
    assert_eq!(bytes.len(), LAYOUT);
}

const LAYOUT: usize = 16 + 32 + 4 + 4 + 8 * 12 + 2 * 6 + 12 + 32 + 8 + 9 + 8;
