//! The instructions, each against what the MCS-48 manual says it does.

use forge_mcs48::{Bus, Cpu, Model, asm::assemble, psw};

struct Machine {
    rom: Vec<u8>,
    external: [u8; 256],
    int: bool,
    p2_pins: u8,
}

impl Bus for Machine {
    fn program(&mut self, address: u16, _at: u64) -> u8 {
        self.rom[usize::from(address)]
    }
    fn read_external(&mut self, address: u8, _at: u64) -> u8 {
        self.external[usize::from(address)]
    }
    fn write_external(&mut self, address: u8, value: u8, _at: u64) {
        self.external[usize::from(address)] = value;
    }
    fn input(&mut self, port: u8, latch: u8, _at: u64) -> u8 {
        if port == 2 { latch & self.p2_pins } else { latch }
    }
    fn int(&mut self, _at: u64) -> bool {
        self.int
    }
}

/// Runs a program until it reaches the label `end`.
fn run(source: &str) -> (Cpu, Machine) {
    let image = assemble(source).unwrap_or_else(|e| panic!("{e:?}"));
    let end = image.labels["end"] as u16;
    let mut rom = image.bytes;
    rom.resize(0x1000, 0);
    let mut machine = Machine { rom, external: [0; 256], int: false, p2_pins: 0xFF };
    let mut cpu = Cpu::new(Model::I8048);
    for _ in 0..100_000 {
        if cpu.pc == end {
            return (cpu, machine);
        }
        cpu.step(&mut machine);
    }
    panic!("never reached end");
}

#[test]
fn add_sets_carry_and_auxiliary_carry() {
    let (cpu, _) = run("mov a,#$8F\nadd a,#$81\nend: jmp end");
    assert_eq!(cpu.a, 0x10);
    assert_eq!(cpu.psw & (psw::CY | psw::AC), psw::CY | psw::AC);
    let (cpu, _) = run("clr c\ncpl c\nmov a,#1\naddc a,#1\nend: jmp end");
    assert_eq!(cpu.a, 3);
}

#[test]
fn decimal_adjust() {
    // 38 + 45 = 83 in BCD; 99 + 1 = 00 with carry.
    let (cpu, _) = run("mov a,#$38\nadd a,#$45\nda a\nend: jmp end");
    assert_eq!((cpu.a, cpu.psw & psw::CY), (0x83, 0));
    let (cpu, _) = run("mov a,#$99\nadd a,#1\nda a\nend: jmp end");
    assert_eq!((cpu.a, cpu.psw & psw::CY), (0x00, psw::CY));
}

#[test]
fn call_and_return_keep_the_upper_psw_only_with_retr() {
    let (cpu, _) = run("
        clr c
        call sub
        jmp end
sub:    cpl c
        ret
end:    nop");
    assert_eq!(cpu.psw & psw::CY, psw::CY, "RET keeps the carry the routine set");
    assert_eq!(cpu.sp(), 0);
    let (cpu, _) = run("
        clr c
        call sub
        jmp end
sub:    cpl c
        retr
end:    nop");
    assert_eq!(cpu.psw & psw::CY, 0, "RETR gives back the carry of the call");
}

#[test]
fn registers_banks_and_indirect() {
    let (cpu, _) = run("
        mov r0,#$30
        mov @r0,#$5A
        sel rb1
        mov r0,#7
        xch a,r0
        sel rb0
        mov a,@r0
        xchd a,@r0
end:    jmp end");
    assert_eq!(cpu.ram[0x30], 0x5A);
    assert_eq!(cpu.ram[24], 0);
    assert_eq!(cpu.a, 0x5A);
}

#[test]
fn djnz_loops_and_takes_two_cycles() {
    let (cpu, _) = run("mov r2,#5\nloop: djnz r2,loop\nend: jmp end");
    assert_eq!(cpu.cycles(), 2 + 5 * 2);
}

#[test]
fn movp_and_jmpp_read_the_current_page() {
    let (cpu, _) = run("
        org 0
        jmp go
        org $100
go:     mov a,#low(value)
        movp a,@a
        jmpp @a
value:  db low(table)
table:  db low(end)
        org $1F0
end:    nop");
    assert_eq!(cpu.pc, 0x1F0);
    let (cpu, _) = run("org 0\nmov a,#2\nmovp3 a,@a\nend: jmp end\norg $302\ndb $77");
    assert_eq!(cpu.a, 0x77);
}

#[test]
fn movx_and_ports() {
    let (cpu, machine) = run(
        "mov r1,#$A3\nmov a,#9\nmovx @r1,a\nclr a\nmovx a,@r1\nanl p2,#$F0\nin a,p2\nend: jmp end",
    );
    assert_eq!(machine.external[0xA3], 9);
    assert_eq!(cpu.p2, 0xF0);
    assert_eq!(cpu.a, 0xF0);
}

#[test]
fn the_timer_counts_one_in_32_cycles_and_sets_its_flag() {
    let (cpu, _) = run("
        mov a,#$FF
        mov t,a
        strt t
wait:   jtf done
        jmp wait
done:   stop tcnt
end:    jmp end");
    assert_eq!(cpu.t, 0);
    assert!(!cpu.tf, "JTF clears it");
}

#[test]
fn interrupts_go_to_3_and_7_and_retr_ends_them() {
    let image = assemble(
        "
        org 0
        jmp start
        org 3
        jmp external
        org 7
        jmp timer
start:  en i
        mov a,#$FE
        mov t,a
        en tcnti
        strt t
spin:   jmp spin
external: inc r6
        retr
timer:  inc r7
        retr",
    )
    .unwrap();
    let mut rom = image.bytes;
    rom.resize(0x1000, 0);
    let mut machine = Machine { rom, external: [0; 256], int: false, p2_pins: 0xFF };
    let mut cpu = Cpu::new(Model::I8048);
    cpu.run(&mut machine, 200);
    assert_eq!(cpu.ram[7], 1, "one timer overflow");
    assert_eq!(cpu.ram[6], 0);
    machine.int = true;
    cpu.run(&mut machine, 210);
    assert!(cpu.ram[6] >= 1);
    assert_eq!(cpu.sp(), if cpu.in_interrupt { 1 } else { 0 });
}

#[test]
fn a_jump_in_an_interrupt_stays_in_bank_0() {
    let image = assemble(
        "
        org 0
        sel mb1
        jmp $10
        org 3
        jmp $20
        org $20
        inc r5
        retr
        org $810
        en i
spin:   jmp spin & $7FF",
    )
    .unwrap();
    let mut rom = image.bytes;
    rom.resize(0x1000, 0);
    let mut machine = Machine { rom, external: [0; 256], int: true, p2_pins: 0xFF };
    let mut cpu = Cpu::new(Model::I8048);
    cpu.run(&mut machine, 20);
    assert!(cpu.ram[5] > 0, "the interrupt's JMP went to $020, not $820");
}

#[test]
fn a_conditional_jump_stays_in_the_page_of_its_second_byte() {
    // As Tac/Scan's sound program runs at 0xDB8: JC not taken, then JNZ taken to 0xDD7.
    let mut rom = vec![0; 0x1000];
    rom[..5].copy_from_slice(&[0x23, 0x01, 0xF5, 0xA4, 0xB8]);
    let code = [0xA0, 0x91, 0xAA, 0x18, 0xF0, 0xF6, 0xC1, 0x91, 0x4A, 0x96, 0xD7];
    rom[0xDB8..0xDB8 + 6].copy_from_slice(&code[..6]);
    rom[0xDBD..0xDBF].copy_from_slice(&code[5..7]);
    rom[0xDC1..0xDC5].copy_from_slice(&code[7..]);
    rom[0xDD7..0xDD9].copy_from_slice(&[0xA4, 0xD7]);
    let mut machine = Machine { rom, external: [0; 256], int: false, p2_pins: 0xFF };
    let mut cpu = Cpu::new(Model::I8048);
    cpu.run(&mut machine, 200);
    assert_eq!(cpu.pc, 0xDD7);
}
