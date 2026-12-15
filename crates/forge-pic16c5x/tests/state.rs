//! Savestate roundtrip and corruption tests for `forge-pic16c5x`.

use forge_pic16c5x::{Bus, Cpu, Variant, option, reg, status};
use forge_state::{StateIo, Stateful};

struct SimpleBus {
    rom: [u16; 2048],
    port_a: u8,
    port_b: u8,
    port_c: u8,
}

impl Default for SimpleBus {
    fn default() -> Self {
        Self { rom: [0; 2048], port_a: 0x0A, port_b: 0x55, port_c: 0x33 }
    }
}

impl Bus for SimpleBus {
    fn read_rom(&mut self, addr: u16) -> u16 {
        self.rom[usize::from(addr)]
    }

    fn read_port_a(&mut self) -> u8 {
        self.port_a
    }

    fn read_port_b(&mut self) -> u8 {
        self.port_b
    }

    fn read_port_c(&mut self) -> u8 {
        self.port_c
    }
}

fn save_cpu(cpu: &mut Cpu) -> Vec<u8> {
    let mut io = StateIo::save();
    cpu.state(&mut io);
    assert_eq!(io.failed(), None);
    io.into_bytes()
}

fn load_cpu(bytes: Vec<u8>) -> (Cpu, Option<String>) {
    let mut cpu = Cpu::new(Variant::Pic16c54);
    let mut io = StateIo::load(bytes);
    cpu.state(&mut io);
    (cpu, io.failed().map(str::to_owned))
}

#[test]
fn savestate_roundtrip_and_execution_equivalence_all_variants() {
    for variant in [
        Variant::Pic16c54,
        Variant::Pic16c55,
        Variant::Pic16c56,
        Variant::Pic16c57,
        Variant::Pic16c58,
    ] {
        let mut bus = SimpleBus::default();
        // Small program exercising W, RAM, stack, TMR0, prescaler, and ports.
        bus.rom[usize::from(variant.reset_vector())] = 0xA00; // GOTO 0x000
        bus.rom[0x000] = 0xC02; // MOVLW 0x02 (T0CS=0, PSA=0, PS=010 -> 1:8)
        bus.rom[0x001] = 0x002; // OPTION
        bus.rom[0x002] = 0xC00; // MOVLW 0x00
        bus.rom[0x003] = 0x006; // TRIS 6
        bus.rom[0x004] = 0x910; // CALL 0x10
        bus.rom[0x005] = 0x028; // MOVWF 0x08
        bus.rom[0x006] = 0x288; // INCF 0x08, F
        bus.rom[0x007] = 0x026; // MOVWF PORTB
        bus.rom[0x008] = 0xA04; // GOTO 0x004
        bus.rom[0x010] = 0x85A; // RETLW 0x5A

        let mut original = Cpu::new(variant);
        original.set_wdt_enabled(true);
        original.set_wdt_period(500);
        original.write_ram(0x14, 0xAB);
        if variant.has_banked_ram() {
            original.write_ram(0x74, 0xCD);
        }
        original.run(&mut bus, 17);

        let bytes = save_cpu(&mut original);
        let (mut restored, err) = load_cpu(bytes);
        assert_eq!(err, None);
        assert_eq!(original, restored);

        // Continue both CPUs identically and verify exact equivalence.
        original.run(&mut bus, 64);
        restored.run(&mut bus, 64);
        assert_eq!(original, restored);
    }
}

#[test]
fn savestate_layout_shape_is_pinned() {
    let mut probe_a = StateIo::probe();
    Cpu::new(Variant::Pic16c54).state(&mut probe_a);
    let mut probe_b = StateIo::probe();
    Cpu::new(Variant::Pic16c57).state(&mut probe_b);
    assert_eq!(probe_a.shape(), probe_b.shape());
    assert_eq!(probe_a.shape_hash(), probe_b.shape_hash());
    assert_eq!(probe_a.shape(), "P165v1{1,1,2,1,1,1,1,1,1,1,1,1,1,2,2,1,1,73,1,1,1,4,4,8,}");
}

#[test]
fn savestate_rejects_corrupted_invariants() {
    let mut base = Cpu::new(Variant::Pic16c54);
    let valid = save_cpu(&mut base);
    // Section header is 16 bytes (tag 4 + version 4 + len 8).
    let header = 16usize;

    // 1. Unknown variant id (offset 0)
    let mut bad = valid.clone();
    bad[header] = 99;
    assert!(load_cpu(bad).1.unwrap().contains("variant"));

    // 2. PC exceeds 9-bit ROM mask for PIC16C54 (offset 2..4)
    let mut bad = valid.clone();
    bad[header + 2] = 0x00;
    bad[header + 3] = 0x02; // 0x0200 > 0x01FF
    assert!(load_cpu(bad).1.unwrap().contains("program counter"));

    // 3. Invalid FSR fixed bits for PIC16C54 (offset 5: must have 0xE0 set)
    let mut bad = valid.clone();
    bad[header + 5] = 0x00;
    assert!(load_cpu(bad).1.unwrap().contains("FSR"));

    // 4. Invalid OPTION upper bits (offset 7: must be <= 0x3F)
    let mut bad = valid.clone();
    bad[header + 7] = 0xC0;
    assert!(load_cpu(bad).1.unwrap().contains("OPTION"));

    // 5. Invalid PORTA upper bits (offset 11: must be <= 0x0F)
    let mut bad = valid.clone();
    bad[header + 11] = 0xF0;
    assert!(load_cpu(bad).1.unwrap().contains("PORTA"));

    // 6. Stack entry exceeds ROM width (offset 14..16)
    let mut bad = valid.clone();
    bad[header + 14] = 0x00;
    bad[header + 15] = 0x04;
    assert!(load_cpu(bad).1.unwrap().contains("stack"));

    // 7. TMR0 inhibit > 2 (offset 14+4+2+73 = 93)
    let mut bad = valid.clone();
    bad[header + 93] = 3;
    assert!(load_cpu(bad).1.unwrap().contains("inhibit"));

    // 8. WDT period == 0 (offset 96..100)
    let mut bad = valid.clone();
    bad[header + 96..header + 100].copy_from_slice(&0u32.to_le_bytes());
    assert!(load_cpu(bad).1.unwrap().contains("WDT period"));

    // 9. Truncated stream fails safely
    let (_, err) = load_cpu(valid[..valid.len() - 4].to_vec());
    assert!(err.is_some());

    // Sanity check unused imports kept meaningful via direct field assertion
    assert_eq!(base.status, status::NOT_TO | status::NOT_PD);
    assert_eq!(base.option, option::MASK);
    assert_eq!(reg::INDF, 0x00);
}
