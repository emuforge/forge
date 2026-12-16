//! `/BUSREQ`: a device that a write starts (a DMA) holds the bus, and the CPU waits.

use forge_z80::{Bus, Cpu};

/// 64 KB of memory; a write to $7000 asks for the bus for `hold` cycles.
struct Machine {
    memory: Vec<u8>,
    hold: u64,
    pending: u64,
    asked: Vec<u64>,
}

impl Bus for Machine {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.memory[usize::from(address)]
    }
    fn write(&mut self, address: u16, value: u8, _at: u64) {
        if address == 0x7000 {
            self.pending = self.hold;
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
    fn bus_request(&mut self, at: u64) -> u64 {
        if self.pending > 0 {
            self.asked.push(at);
        }
        std::mem::take(&mut self.pending)
    }
}

fn machine(hold: u64) -> Machine {
    // LD A,1 (7) ; LD ($7000),A (13) ; NOP (4) ; HALT
    let program = [0x3E, 0x01, 0x32, 0x00, 0x70, 0x00, 0x76];
    let mut memory = vec![0; 0x1_0000];
    memory[..program.len()].copy_from_slice(&program);
    Machine { memory, hold, pending: 0, asked: Vec::new() }
}

#[test]
fn a_held_bus_delays_the_next_instruction() {
    for run in [false, true] {
        let mut bus = machine(100);
        let mut cpu = Cpu::new();
        if run {
            cpu.run(&mut bus, 30);
        } else {
            while cpu.cycles() < 30 {
                cpu.step(&mut bus);
            }
        }
        // The write ends at cycle 20; the bus is held for 100 cycles from there, and the NOP
        // runs after it.
        assert_eq!(bus.asked, vec![20], "run: {run}");
        assert_eq!(cpu.cycles(), 124, "run: {run}");
        assert_eq!(cpu.pc, 6, "run: {run}");
    }
}

#[test]
fn a_bus_never_held_costs_nothing() {
    let mut bus = machine(0);
    let mut cpu = Cpu::new();
    cpu.run(&mut bus, 24);
    assert_eq!(cpu.cycles(), 24);
    assert_eq!(cpu.pc, 6);
}
