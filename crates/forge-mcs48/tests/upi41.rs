//! A UPI-41 and its master, against what the UPI-41A manual says they do.

use forge_mcs48::{Bus, Cpu, Model, sts};
use forge_state::{StateIo, Stateful};

struct Rom(Vec<u8>);

impl Bus for Rom {
    fn program(&mut self, address: u16, _at: u64) -> u8 {
        self.0.get(usize::from(address)).copied().unwrap_or(0)
    }
}

/// Waits for a byte, adds 1 to data and 16 to a command, and answers; sets the user's bits to 9.
const ECHO: [u8; 22] = [
    0x23, 0x90, 0x90, // MOV A,#$90; MOV STS,A
    0xD6, 0x03, // wait: JNIBF wait
    0x22, // IN A,DBB
    0x76, 0x0E, // JF1 command
    0x03, 0x01, // ADD A,#1
    0x86, 0x0A, // full: JOBF full
    0x04, 0x12, // JMP answer
    0x03, 0x10, // command: ADD A,#16
    0x04, 0x0A, // JMP full
    0x02, // answer: OUT DBB,A
    0x04, 0x03, // JMP wait
    0x00,
];

#[test]
fn a_byte_goes_in_and_the_answer_comes_out_with_the_flags_between() {
    let mut rom = Rom(ECHO.to_vec());
    let mut cpu = Cpu::new(Model::I8741);
    cpu.run(&mut rom, 20);
    assert_eq!(cpu.master_read(true), 0x90);
    cpu.master_write(false, 0x41);
    assert_eq!(cpu.master_read(true), 0x90 | sts::IBF);
    cpu.run(&mut rom, 60);
    assert_eq!(cpu.master_read(true), 0x90 | sts::OBF);
    // A second answer waits until the first is read.
    cpu.master_write(true, 0x41);
    cpu.run(&mut rom, 120);
    assert_eq!(cpu.master_read(true), 0x90 | sts::OBF | sts::F1);
    assert_eq!(cpu.master_read(false), 0x42);
    cpu.run(&mut rom, 160);
    assert_eq!(cpu.master_read(false), 0x51);
    assert_eq!(cpu.master_read(true), 0x90 | sts::F1);
}

#[test]
fn a_write_of_the_masters_interrupts_once() {
    // JMP $10; at 3: IN A,DBB; INC R7; RETR; at $10: EN I; loop.
    let mut rom = vec![0; 0x20];
    rom[..2].copy_from_slice(&[0x04, 0x10]);
    rom[3..6].copy_from_slice(&[0x22, 0x1F, 0x93]);
    rom[0x10..0x13].copy_from_slice(&[0x05, 0x04, 0x11]);
    let mut rom = Rom(rom);
    let mut cpu = Cpu::new(Model::I8742);
    cpu.run(&mut rom, 20);
    for n in 1..4 {
        cpu.master_write(false, n);
        cpu.run(&mut rom, 20 + 40 * u64::from(n));
        assert_eq!((cpu.register(7), cpu.upi.input, cpu.upi.ibf), (n, n, false));
    }
}

#[test]
fn the_flags_show_on_port_2_once_they_are_asked_for() {
    let mut rom = Rom(vec![0xF5, 0x02]);
    let mut cpu = Cpu::new(Model::I8741);
    assert_eq!(cpu.port_2(), 0xFF);
    cpu.step(&mut rom);
    assert_eq!(cpu.port_2(), 0xEF);
    cpu.step(&mut rom);
    cpu.master_write(false, 0);
    assert_eq!(cpu.port_2(), 0xDF);
}

#[test]
fn a_saved_upi_goes_on_the_same() {
    let mut rom = Rom(ECHO.to_vec());
    let mut a = Cpu::new(Model::I8741);
    a.run(&mut rom, 20);
    a.master_write(true, 7);
    let mut io = StateIo::save();
    a.state(&mut io);
    let mut b = Cpu::new(Model::I8741);
    let mut io = StateIo::load(io.into_bytes());
    b.state(&mut io);
    assert_eq!(io.failed(), None);
    for c in [&mut a, &mut b] {
        c.run(&mut rom, 80);
        assert_eq!(c.master_read(false), 0x17);
    }
}
