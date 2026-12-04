//! Runs Patrik Rak's z80test 1.2a (<https://github.com/raxoft/z80test>, MIT; its notice is in
//! `tests/data/z80test/LICENSE.txt`): six programs that run each instruction over many inputs and
//! compare a CRC of the registers and flags with the one recorded on a Zilog Z80 in a 48K
//! Spectrum. Their `.tap` files are those of the release `z80test-1.2a.zip` (SHA-256 7df0443d…
//! 4cacbaf), as they are.
//!
//! They are Spectrum programs, and this runs them with no Spectrum ROM: a small machine of our
//! own gives them the two ROM routines that they call. `RST $10`, which prints the character in
//! A, is `OUT ($FF),A` and `RET` here, and the machine keeps what is written to that port. CHAN-OPEN
//! at $1601 is a `RET`. The program is called at $8000 with a return address where a `HALT`
//! waits, and the CPU halts when it is done. Port $FE reads $BF, as on the Spectrum the results
//! were recorded on (z80test's `main.asm` checks this before its I/O tests); any other port reads
//! $FF (guess: what an empty bus gives; the programs read no other).
//!
//! On a Zilog Z80, each program passes 156 tests and skips the 4 that check the `SCF` and `CCF`
//! of NEC's and ST's Z80s, which it runs only when the Zilog ones failed (z80test's `main.asm` and
//! `tests.asm`). To see what they print:
//!
//! ```sh
//! cargo test --release -p forge-z80 --test z80test -- --nocapture
//! ```

use forge_z80::{Bus, Cpu};

/// Where the program returns to: a `HALT`.
const DONE: u16 = 0x0100;

struct Spectrum {
    memory: Vec<u8>,
    printed: String,
    /// The last character was 23 (AT TAB), whose two bytes after it are not text.
    skip: u8,
}

impl Bus for Spectrum {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.memory[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8, _at: u64) {
        // The ROM cannot be written.
        if address >= 0x4000 {
            self.memory[usize::from(address)] = value;
        }
    }

    fn input(&mut self, port: u16, _at: u64) -> u8 {
        if port & 0xFF == 0xFE { 0xBF } else { 0xFF }
    }

    fn output(&mut self, port: u16, value: u8, _at: u64) -> u32 {
        if port & 0xFF == 0xFF {
            if self.skip > 0 {
                self.skip -= 1;
                if self.skip == 0 {
                    self.printed.push(' ');
                }
            } else {
                match value {
                    13 => self.printed.push('\n'),
                    23 => self.skip = 2,
                    127 => self.printed.push_str("(c)"),
                    32..=126 => self.printed.push(char::from(value)),
                    _ => {}
                }
            }
        }
        0
    }

    fn int(&mut self, _at: u64) -> bool {
        false
    }
}

/// The code block of a `.tap` file, and the address it loads at.
fn code_block(tap: &[u8]) -> (u16, &[u8]) {
    let mut blocks = Vec::new();
    let mut rest = tap;
    while rest.len() >= 2 {
        let length = usize::from(u16::from_le_bytes([rest[0], rest[1]]));
        blocks.push(&rest[2..2 + length]);
        rest = &rest[2 + length..];
    }
    // A header is flag 0, then type 3 for code, a name of 10 bytes, the length and the address.
    let header = blocks
        .iter()
        .position(|block| block[0] == 0 && block[1] == 3)
        .expect("a .tap with a code block");
    let start = u16::from_le_bytes([blocks[header][14], blocks[header][15]]);
    let data = blocks[header + 1];
    (start, &data[1..data.len() - 1])
}

/// Runs one program, and returns what it printed.
fn run(name: &str) -> String {
    let path = format!("{}/tests/data/z80test/{name}.tap", env!("CARGO_MANIFEST_DIR"));
    let tap = std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let (start, code) = code_block(&tap);
    let mut spectrum = Spectrum { memory: vec![0; 0x1_0000], printed: String::new(), skip: 0 };
    let base = usize::from(start);
    spectrum.memory[base..base + code.len()].copy_from_slice(code);
    // RST $10: OUT ($FF),A and RET. CHAN-OPEN: RET. The return address: HALT.
    spectrum.memory[0x0010..0x0013].copy_from_slice(&[0xD3, 0xFF, 0xC9]);
    spectrum.memory[0x1601] = 0xC9;
    spectrum.memory[usize::from(DONE)] = 0x76;

    let mut cpu = Cpu::new();
    cpu.sp = 0x7FFE;
    spectrum.memory[0x7FFE..0x8000].copy_from_slice(&DONE.to_le_bytes());
    cpu.pc = start;
    // Each chunk is a few seconds of the Spectrum's time; a run takes some thousands.
    while !(cpu.halted && cpu.pc == DONE + 1) {
        cpu.run(&mut spectrum, cpu.cycles() + 10_000_000);
        assert!(cpu.cycles() < 200_000_000_000, "{name} did not end:\n{}", spectrum.printed);
    }
    println!("{name}, {} T-states:\n{}", cpu.cycles(), spectrum.printed);
    spectrum.printed
}

/// Runs a program, and checks that it says that all its tests passed, and that it skipped only
/// the four for other makers' Z80s.
fn passes(name: &str) {
    let printed = run(name);
    let passed = printed.lines().filter(|line| line.ends_with(" OK")).count();
    let skipped: Vec<&str> = printed.lines().filter(|line| line.ends_with(" Skipped")).collect();
    assert!(printed.contains("Result: all tests passed."), "{name}: {passed} passed:\n{printed}");
    assert_eq!(passed, 156, "{name}: tests that passed");
    assert_eq!(
        skipped,
        [
            "003 SCF (NEC) Skipped",
            "004 CCF (NEC) Skipped",
            "005 SCF (ST) Skipped",
            "006 CCF (ST) Skipped"
        ],
        "{name}: tests that were skipped"
    );
}

#[test]
fn z80full_passes_every_test() {
    passes("z80full");
}

#[test]
fn z80doc_passes_every_test() {
    passes("z80doc");
}

#[test]
fn z80flags_passes_every_test() {
    passes("z80flags");
}

#[test]
fn z80docflags_passes_every_test() {
    passes("z80docflags");
}

#[test]
fn z80ccf_passes_every_test() {
    passes("z80ccf");
}

#[test]
fn z80memptr_passes_every_test() {
    passes("z80memptr");
}
