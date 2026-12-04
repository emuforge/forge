//! Runs SingleStepTests' z80 set (<https://github.com/SingleStepTests/z80>, MIT, at
//! ebe1875d48f374bcfd4b505d8eb8ee751568b5f7): 1,604 files of 1,000 cases, one file for each
//! opcode with its prefixes.
//!
//! It is not in the repository. `CHIP_TESTS` is the folder that has it as `z80` (with its
//! `v1` folder). Without that, these tests say so and pass. Run them in release, as they read
//! 1.6 GB:
//!
//! ```sh
//! CHIP_TESTS=FOLDER cargo test --release -p forge-z80 --test single_step
//! ```
//!
//! A case gives the registers (with MEMPTR, Q, the `LD A,I` mark P, `EI`'s mark, both
//! interrupt flip-flops and the mode), memory and ports before and after one instruction, and the
//! bus pins in every T-state. This compares all of them: the registers, memory, every access in
//! its order with its kind (opcode fetch, read, write, I/O read, I/O write), address and value,
//! the T-state that it names (`at`) against the one where the set shows it, and the number of
//! T-states.
//!
//! The set was made by translating another emulator's Z80 (its README), so it is a check of
//! consistency and not a measurement. Where it disagrees with the manual, Young or z80test, those
//! decide; `docs/hw/z80.md` lists such cases (there are none so far).

use std::path::Path;

use forge_z80::{Bus, Cpu};
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    name: String,
    initial: State,
    #[serde(rename = "final")]
    expected: State,
    cycles: Vec<(Option<u16>, Option<u8>, String)>,
    #[serde(default)]
    ports: Vec<(u16, u8, String)>,
}

#[derive(Deserialize)]
struct State {
    pc: u16,
    sp: u16,
    a: u8,
    b: u8,
    c: u8,
    d: u8,
    e: u8,
    f: u8,
    h: u8,
    l: u8,
    i: u8,
    r: u8,
    ei: u8,
    wz: u16,
    ix: u16,
    iy: u16,
    af_: u16,
    bc_: u16,
    de_: u16,
    hl_: u16,
    im: u8,
    p: u8,
    q: u8,
    iff1: u8,
    iff2: u8,
    ram: Vec<(u16, u8)>,
}

impl State {
    /// Sets the registers of `cpu` to these.
    fn apply(&self, cpu: &mut Cpu) {
        cpu.a = self.a;
        cpu.f = self.f;
        cpu.bc = u16::from_be_bytes([self.b, self.c]);
        cpu.de = u16::from_be_bytes([self.d, self.e]);
        cpu.hl = u16::from_be_bytes([self.h, self.l]);
        cpu.ix = self.ix;
        cpu.iy = self.iy;
        cpu.sp = self.sp;
        cpu.pc = self.pc;
        cpu.wz = self.wz;
        cpu.af_alt = self.af_;
        cpu.bc_alt = self.bc_;
        cpu.de_alt = self.de_;
        cpu.hl_alt = self.hl_;
        cpu.i = self.i;
        cpu.r = self.r;
        cpu.iff1 = self.iff1 != 0;
        cpu.iff2 = self.iff2 != 0;
        cpu.im = self.im;
        cpu.q = self.q;
        cpu.p = self.p != 0;
        cpu.ei = self.ei != 0;
        cpu.halted = false;
        cpu.nmi_pending = false;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Fetch,
    Read,
    /// A memory read that the set does not tell from an opcode fetch: the refresh address after
    /// it is the same as its own.
    FetchOrRead,
    Write,
    Input,
    Output,
}

#[derive(Clone, Copy, Debug)]
struct Access {
    kind: Kind,
    address: u16,
    value: u8,
    at: u64,
}

impl PartialEq for Access {
    fn eq(&self, other: &Self) -> bool {
        let kinds = match (self.kind, other.kind) {
            (Kind::FetchOrRead, Kind::Fetch | Kind::Read)
            | (Kind::Fetch | Kind::Read, Kind::FetchOrRead) => true,
            (one, other) => one == other,
        };
        kinds && self.address == other.address && self.value == other.value && self.at == other.at
    }
}

struct Machine {
    memory: Vec<u8>,
    accesses: Vec<Access>,
    /// The values that the ports give, in order.
    inputs: Vec<(u16, u8)>,
    start: u64,
}

impl Machine {
    fn record(&mut self, kind: Kind, address: u16, value: u8, at: u64) {
        self.accesses.push(Access { kind, address, value, at: at - self.start });
    }
}

impl Bus for Machine {
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        let value = self.memory[usize::from(address)];
        self.record(Kind::Fetch, address, value, at);
        value
    }

    fn read(&mut self, address: u16, at: u64) -> u8 {
        let value = self.memory[usize::from(address)];
        self.record(Kind::Read, address, value, at);
        value
    }

    fn write(&mut self, address: u16, value: u8, at: u64) {
        self.memory[usize::from(address)] = value;
        self.record(Kind::Write, address, value, at);
    }

    fn input(&mut self, port: u16, at: u64) -> u8 {
        let value = match self.inputs.first() {
            Some(&(expected, value)) if expected == port => {
                self.inputs.remove(0);
                value
            }
            _ => 0x5A,
        };
        self.record(Kind::Input, port, value, at);
        value
    }

    fn output(&mut self, port: u16, value: u8, at: u64) -> u32 {
        self.record(Kind::Output, port, value, at);
        0
    }

    fn int(&mut self, _at: u64) -> bool {
        false
    }
}

/// The accesses that a case shows in its pins, each with the T-state where it is shown.
fn expected_accesses(case: &Case) -> Vec<Access> {
    let cycles = &case.cycles;
    let mut accesses = Vec::new();
    for (at, (address, value, pins)) in cycles.iter().enumerate() {
        let pins = pins.as_bytes();
        let next = cycles.get(at + 1);
        let address = || address.unwrap_or_else(|| panic!("{}: no address in {at}", case.name));
        // A value that is read is on the bus in the T-state after.
        let value_after = || {
            next.and_then(|next| next.1)
                .unwrap_or_else(|| panic!("{}: no value after {at}", case.name))
        };
        let kind = match (pins[0], pins[1], pins[2], pins[3]) {
            (b'-', b'-', b'-', b'-') => continue,
            (b'r', b'-', b'm', b'-') => {
                // An opcode fetch puts the refresh address, I × 256 + R, on the bus after it, and
                // a read keeps its own address. They look the same when the two are equal.
                let after = next.and_then(|next| next.0);
                if after != Some(address()) {
                    Kind::Fetch
                } else if address() >> 8 == u16::from(case.initial.i) {
                    Kind::FetchOrRead
                } else {
                    Kind::Read
                }
            }
            (b'-', b'w', b'm', b'-') => Kind::Write,
            (b'r', b'-', b'-', b'i') => Kind::Input,
            (b'-', b'w', b'-', b'i') => Kind::Output,
            _ => panic!("{}: pins that this test does not know in {at}", case.name),
        };
        let value = match kind {
            Kind::Write | Kind::Output => {
                value.unwrap_or_else(|| panic!("{}: no value", case.name))
            }
            _ => value_after(),
        };
        accesses.push(Access { kind, address: address(), value, at: at as u64 });
    }
    accesses
}

/// Runs a case, and says what is different.
fn run_case(case: &Case, machine: &mut Machine) -> Result<(), String> {
    for &(address, value) in &case.initial.ram {
        machine.memory[usize::from(address)] = value;
    }
    machine.accesses.clear();
    machine.inputs =
        case.ports.iter().filter(|port| port.2 == "r").map(|port| (port.0, port.1)).collect();
    let mut cpu = Cpu::new();
    case.initial.apply(&mut cpu);
    machine.start = cpu.cycles();
    cpu.step(machine);
    let elapsed = cpu.cycles() - machine.start;

    let mut after = cpu;
    case.expected.apply(&mut after);
    after.halted = cpu.halted;
    let expected = expected_accesses(case);
    let mut result = Ok(());
    if cpu != after {
        result = Err(format!("registers: {cpu:x?}, and not {after:x?}"));
    } else if machine.accesses != expected {
        let at = (0..).find(|&at| machine.accesses.get(at) != expected.get(at)).unwrap_or(0);
        result = Err(format!(
            "access {at} (of {}): {:x?}, and not {:x?}",
            expected.len(),
            machine.accesses.get(at),
            expected.get(at)
        ));
    } else if elapsed != case.cycles.len() as u64 {
        result = Err(format!("{elapsed} T-states, and not {}", case.cycles.len()));
    } else {
        let outputs: Vec<(u16, u8)> = machine
            .accesses
            .iter()
            .filter(|access| access.kind == Kind::Output)
            .map(|access| (access.address, access.value))
            .collect();
        let expected_outputs: Vec<(u16, u8)> =
            case.ports.iter().filter(|port| port.2 == "w").map(|port| (port.0, port.1)).collect();
        if outputs != expected_outputs || !machine.inputs.is_empty() {
            result = Err(format!("ports: {outputs:x?}, and not {:x?}", case.ports));
        }
    }
    for &(address, value) in &case.expected.ram {
        let found = machine.memory[usize::from(address)];
        if result.is_ok() && found != value {
            result = Err(format!("memory at {address:04x}: {found:02x}, and not {value:02x}"));
        }
    }

    // Leave the memory as it was for the next case.
    for &(address, _) in case.initial.ram.iter().chain(&case.expected.ram) {
        machine.memory[usize::from(address)] = 0;
    }
    for access in &machine.accesses {
        if access.kind == Kind::Write {
            machine.memory[usize::from(access.address)] = 0;
        }
    }
    result
}

/// Runs every file whose name starts with `prefix` and then has an opcode in `opcodes`.
fn run_files(prefix: &str, opcodes: std::ops::RangeInclusive<u8>) {
    let Some(folder) = std::env::var_os("CHIP_TESTS") else {
        println!("Not run: CHIP_TESTS is not set. It is the folder with z80/v1.");
        return;
    };
    let folder = Path::new(&folder).join("z80/v1");
    if !folder.is_dir() {
        println!("Not run: {} is not there.", folder.display());
        return;
    }
    let mut machine =
        Machine { memory: vec![0; 0x1_0000], accesses: Vec::new(), inputs: Vec::new(), start: 0 };
    let (mut files, mut cases, mut failures) = (0, 0, Vec::new());
    let (first, last) = (*opcodes.start(), *opcodes.end());
    for opcode in opcodes {
        let path = folder.join(format!("{prefix}{opcode:02x}.json"));
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let file: Vec<Case> = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert_eq!(file.len(), 1000, "cases in {}", path.display());
        files += 1;
        cases += file.len();
        let failed: Vec<(&str, String)> = file
            .iter()
            .filter_map(|case| run_case(case, &mut machine).err().map(|error| (&*case.name, error)))
            .collect();
        if let Some((name, error)) = failed.first() {
            let count = failed.len();
            failures.push(format!("{prefix}{opcode:02x}: {count} cases. {name}: {error}"));
            if std::env::var_os("CHIP_TESTS_LIST").is_some() {
                for (name, error) in &failed {
                    println!("{name}: {error}");
                }
            }
        }
    }
    println!("{prefix}{first:02x} to {last:02x}: {files} files, {cases} cases");
    assert!(files > 0, "no files for {prefix}");
    assert!(
        failures.is_empty(),
        "{} files with cases that differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// One test for each group of files, so that they run beside each other.
macro_rules! groups {
    ($($name:ident: $prefix:expr, $opcodes:expr,)*) => {
        $(
            #[test]
            fn $name() {
                run_files($prefix, $opcodes);
            }
        )*
    };
}

groups! {
    opcodes_00_to_3f_match_every_case: "", 0x00..=0x3F,
    opcodes_40_to_7f_match_every_case: "", 0x40..=0x7F,
    opcodes_80_to_bf_match_every_case: "", 0x80..=0xBF,
    opcodes_c0_to_ff_match_every_case: "", 0xC0..=0xFF,
    cb_opcodes_match_every_case: "cb ", 0x00..=0xFF,
    ed_opcodes_match_every_case: "ed ", 0x00..=0xFF,
    dd_opcodes_00_to_7f_match_every_case: "dd ", 0x00..=0x7F,
    dd_opcodes_80_to_ff_match_every_case: "dd ", 0x80..=0xFF,
    fd_opcodes_00_to_7f_match_every_case: "fd ", 0x00..=0x7F,
    fd_opcodes_80_to_ff_match_every_case: "fd ", 0x80..=0xFF,
    dd_cb_opcodes_00_to_7f_match_every_case: "dd cb __ ", 0x00..=0x7F,
    dd_cb_opcodes_80_to_ff_match_every_case: "dd cb __ ", 0x80..=0xFF,
    fd_cb_opcodes_00_to_7f_match_every_case: "fd cb __ ", 0x00..=0x7F,
    fd_cb_opcodes_80_to_ff_match_every_case: "fd cb __ ", 0x80..=0xFF,
}
