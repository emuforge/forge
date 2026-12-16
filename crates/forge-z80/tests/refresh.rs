//! Wait states a board adds: to each M1 cycle through its refresh (Sega System 1's /M1 clock
//! divider), opcode and prefix fetches and the NOPs of a halted CPU, and to memory reads and
//! writes (a video RAM that holds /WAIT).

use forge_z80::{Bus, Cpu};

/// 64 KB of memory; every refresh adds `m1`, a read or write of $8000 adds `mem`.
struct Machine {
    memory: Vec<u8>,
    m1: u32,
    mem: u32,
    pending: u32,
    refreshes: Vec<u64>,
}

impl Bus for Machine {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        if address == 0x8000 {
            self.pending = self.mem;
        }
        self.memory[usize::from(address)]
    }
    fn write(&mut self, address: u16, value: u8, _at: u64) {
        if address == 0x8000 {
            self.pending = self.mem;
        }
        self.memory[usize::from(address)] = value;
    }
    fn input(&mut self, _port: u16, _at: u64) -> u8 {
        0xFF
    }
    fn output(&mut self, _port: u16, _value: u8, _at: u64) -> u32 {
        0
    }
    fn int(&mut self, _at: u64) -> bool {
        false
    }
    fn refresh(&mut self, at: u64) -> u32 {
        self.refreshes.push(at);
        self.m1
    }
    fn memory_waits(&mut self) -> u32 {
        std::mem::take(&mut self.pending)
    }
    fn has_waits(&self) -> bool {
        self.m1 > 0 || self.mem > 0
    }
}

fn machine(m1: u32, mem: u32) -> Machine {
    // LD A,1 (7) ; LD IX,$1234 (14, two M1 cycles) ; LD ($8000),A (13) ; HALT (4)
    let program = [0x3E, 0x01, 0xDD, 0x21, 0x34, 0x12, 0x32, 0x00, 0x80, 0x76];
    let mut memory = vec![0; 0x1_0000];
    memory[..program.len()].copy_from_slice(&program);
    Machine { memory, m1, mem, pending: 0, refreshes: Vec::new() }
}

fn run(bus: &mut Machine, until: u64, by_step: bool) -> Cpu {
    let mut cpu = Cpu::new();
    if by_step {
        while cpu.cycles() < until {
            cpu.step(bus);
        }
    } else {
        cpu.run(bus, until);
    }
    cpu
}

#[test]
fn each_m1_cycle_takes_the_board_s_waits() {
    for by_step in [false, true] {
        let mut bus = machine(1, 0);
        let cpu = run(&mut bus, 80, by_step);
        // M1 cycles: LD A (0), DD (8), 21 (13), 32 (24), HALT (38), then a NOP every 5 cycles.
        assert_eq!(&bus.refreshes[..7], &[3, 11, 16, 27, 41, 46, 51], "by step {by_step}");
        assert_eq!(cpu.ix, 0x1234);
        assert_eq!((cpu.cycles() - 43) % 5, 0, "by step {by_step}");
    }
}

#[test]
fn a_memory_access_takes_the_device_s_waits() {
    for by_step in [false, true] {
        let mut bus = machine(0, 3);
        let cpu = run(&mut bus, 60, by_step);
        // LD A,1 ; LD IX ; LD ($8000),A end at 34 + 3; HALT runs from 37, NOPs every 4 cycles.
        assert_eq!(bus.memory[0x8000], 1);
        assert_eq!((cpu.cycles() - 41) % 4, 0, "by step {by_step}");
    }
}

#[test]
fn no_waits_keep_the_plain_timing() {
    let mut bus = machine(0, 0);
    let cpu = run(&mut bus, 100, false);
    assert_eq!(cpu.cycles(), 102);
    assert!(bus.refreshes.is_empty());
}
