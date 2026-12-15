//! Runs classic public-domain CP/M Intel 8080 CPU diagnostic ROMs (`TST8080.COM`, `8080PRE.COM`,
//! `CPUTEST.COM`, `8080EXM.COM`, `8080EXER.COM`) when `CHIP_TESTS` points to a folder containing
//! them. Without `CHIP_TESTS`, the test prints a note and passes.
//!
//! ```sh
//! CHIP_TESTS=/path/to/8080-cpu-tests cargo test --release -p forge-i8080 --test cpm_diag -- --nocapture
//! ```

use std::path::Path;

use forge_i8080::{Bus, Cpu};

struct CpmMachine {
    mem: [u8; 65536],
    output: String,
    done: bool,
}

impl CpmMachine {
    fn new(rom: &[u8]) -> Self {
        let mut mem = [0u8; 65536];
        // 0x0000: OUT 0 (warm boot / exit)
        mem[0x0000] = 0xD3;
        mem[0x0001] = 0x00;
        // 0x0005: OUT 1 (BDOS call); RET
        mem[0x0005] = 0xD3;
        mem[0x0006] = 0x01;
        mem[0x0007] = 0xC9;
        // Load .COM image at 0x0100.
        mem[0x0100..0x0100 + rom.len()].copy_from_slice(rom);
        Self { mem, output: String::new(), done: false }
    }
}

impl Bus for CpmMachine {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.mem[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8, _at: u64) {
        self.mem[usize::from(address)] = value;
    }

    fn output(&mut self, port: u8, _value: u8, _at: u64) {
        if port == 0 {
            self.done = true;
        }
    }
}

fn run_cpm_rom(path: &Path, max_cycles: u64) -> String {
    let rom = std::fs::read(path).expect("failed to read .COM diagnostic ROM");
    let mut machine = CpmMachine::new(&rom);
    let mut cpu = Cpu::new();
    cpu.pc = 0x0100;

    while !machine.done && cpu.cycles() < max_cycles {
        // Intercept BDOS print calls at 0x0005 before the OUT 1 instruction executes.
        if cpu.pc == 0x0005 {
            match cpu.c() {
                2 => machine.output.push(cpu.e() as char),
                9 => {
                    let mut addr = cpu.de;
                    loop {
                        let ch = machine.mem[usize::from(addr)];
                        if ch == b'$' {
                            break;
                        }
                        machine.output.push(ch as char);
                        addr = addr.wrapping_add(1);
                    }
                }
                _ => {}
            }
        }
        cpu.step(&mut machine);
        assert!(!cpu.halted, "{} halted unexpectedly at PC={:#06x}", path.display(), cpu.pc);
    }

    assert!(
        machine.done,
        "{} did not finish within {max_cycles} cycles; partial output:\n{}",
        path.display(),
        machine.output
    );
    machine.output
}

#[test]
fn cpm_8080_diagnostics() {
    let Ok(dir) = std::env::var("CHIP_TESTS") else {
        eprintln!("CHIP_TESTS not set; skipping external CP/M 8080 diagnostic ROMs");
        return;
    };
    let root = Path::new(&dir);

    let suite: &[(&str, &str, u64)] = &[
        ("TST8080.COM", "CPU IS OPERATIONAL", 10_000_000),
        ("8080PRE.COM", "8080 Preliminary tests complete", 10_000_000),
        ("CPUTEST.COM", "CPU TESTS OK", 500_000_000),
        ("8080EXM.COM", "Tests complete", 50_000_000_000),
    ];

    let mut ran = 0usize;
    for &(file, expected, limit) in suite {
        let path = root.join(file);
        if !path.is_file() {
            continue;
        }
        ran += 1;
        let out = run_cpm_rom(&path, limit);
        eprintln!("=== {file} ===\n{out}");
        assert!(out.contains(expected), "{file} did not report '{expected}':\n{out}");
        assert!(!out.contains("ERROR"), "{file} reported ERROR:\n{out}");
        assert!(!out.contains("FAILED"), "{file} reported FAILED:\n{out}");
    }

    assert!(ran > 0, "no known 8080 diagnostic .COM files found in {}", root.display());
}
