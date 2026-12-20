//! Runs random instructions on the interpreter and on the host's own x86 processor (through
//! `host.asm`) and compares registers, defined flags and memory.
//!
//! `host_compare HOST COUNT SEED`

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::sync_channel;

use forge_i386::{Acknowledge, Bus, Cpu, flag};

const CODE: u32 = 0x3000_0000;
const DATA: u32 = 0x2000_0000;
const DATA_LEN: usize = 1024;
/// The processor is put into flat protected mode before this cycle; random code runs after it.
const START: u64 = 5000;

/// The host program's two pages, and low memory for the way into protected mode.
struct Memory {
    code: [u8; 32],
    data: [u8; DATA_LEN],
    low: Vec<u8>,
    /// An access that the host program has no memory for.
    outside: bool,
}

impl Bus for Memory {
    fn read_u8(&mut self, addr: u32, at: u64) -> u8 {
        if addr.wrapping_sub(DATA) < DATA_LEN as u32 {
            self.data[(addr - DATA) as usize]
        } else if addr.wrapping_sub(CODE) < 32 {
            self.code[(addr - CODE) as usize]
        } else if at < START {
            // The reset vector: JMP 0:100h.
            let jump = [0xea, 0x00, 0x01, 0x00, 0x00];
            match addr {
                0xffff_fff0..=0xffff_fff4 => jump[(addr & 15) as usize],
                _ => self.low[addr as usize],
            }
        } else {
            self.outside = true;
            0
        }
    }

    fn write_u8(&mut self, addr: u32, val: u8, at: u64) {
        if addr.wrapping_sub(DATA) < DATA_LEN as u32 {
            self.data[(addr - DATA) as usize] = val;
        } else if at < START {
            self.low[addr as usize] = val;
        } else {
            self.outside = true;
        }
    }

    fn acknowledge_irq(&mut self, _at: u64) -> Acknowledge {
        unreachable!("no interrupt is raised")
    }
}

/// A xorshift generator that likes the ends of the ranges.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    fn pick(&mut self, from: &[u8]) -> u8 {
        from[self.below(from.len() as u32) as usize]
    }

    fn value(&mut self) -> u32 {
        match self.below(8) {
            0 => 0,
            1 => 1,
            2 => u32::MAX,
            3 => 0x8000_0000,
            4 => 0x7fff_ffff,
            5 => self.next() & 0xff,
            6 => (self.next() & 0xffff).wrapping_sub(0x8000),
            _ => self.next(),
        }
    }
}

/// An instruction with the registers it needs and the flags it defines.
struct Case {
    code: Vec<u8>,
    regs: [u32; 8],
    flags: u32,
    name: String,
}

/// Adds a `ModR/M` operand with `reg` in its register field; true for memory, whose base and index
/// are then set to reach the data page.
fn operand(r: &mut Random, c: &mut Case, reg: u8) -> bool {
    let mut not_esp = || match r.below(8) as u8 {
        4 => 0,
        n => n,
    };
    let (mut base, mut index) = (not_esp(), not_esp());
    let kind = r.below(6);
    let disp = r.next();
    let page = DATA + 0x100;
    match kind {
        2 | 3 => {
            if kind == 2 && base == 5 {
                base = 3;
            }
            c.regs[usize::from(base)] = page + (disp & 0xff);
            if kind == 2 {
                c.code.push(reg << 3 | base);
            } else {
                c.code.extend([0x40 | reg << 3 | base, (disp >> 8) as u8]);
            }
        }
        4 => {
            if index == base {
                index = if base == 6 { 7 } else { 6 };
            }
            c.regs[usize::from(index)] = disp & 0x1f;
            c.regs[usize::from(base)] = page + (disp >> 8 & 0x7f);
            let scale = (disp >> 16) as u8 & 3;
            c.code.extend([
                0x44 | reg << 3,
                scale << 6 | index << 3 | base,
                (disp >> 20) as u8 & 0x7f,
            ]);
        }
        5 => {
            c.code.push(reg << 3 | 5);
            c.code.extend((page + (disp & 0xff)).to_le_bytes());
        }
        _ => {
            c.code.push(0xc0 | reg << 3 | base);
            return false;
        }
    }
    true
}

fn immediate(r: &mut Random, c: &mut Case, size: usize) {
    let val = r.value().to_le_bytes();
    c.code.extend(&val[..size]);
}

/// A random instruction, or `None` when it would leave the page or is undefined.
fn case(r: &mut Random) -> Option<Case> {
    let mut regs = [0; 8].map(|_: u32| r.value());
    regs[4] = DATA + 0x200 + (r.next() & 0x3c);
    let all = flag::CF | flag::PF | flag::AF | flag::ZF | flag::SF | flag::OF;
    let mut c = Case { code: Vec::new(), regs, flags: all, name: String::new() };
    let size = if r.below(3) == 0 {
        c.code.push(0x66);
        2
    } else {
        4
    };
    let wide = r.next() as u8 & 1;
    let bytes = if wide == 1 { size } else { 1 };
    // ESP stays in the page, so it is never a destination.
    let reg = match r.below(8) as u8 {
        4 => 3,
        n => n,
    };
    let sub = r.next() as u8 & 7;
    let logic = matches!(sub, 1 | 4 | 6);
    let kind = r.below(24);
    c.name = match kind {
        0..=4 => {
            match r.below(3) {
                0 => {
                    c.code.push(sub << 3 | r.next() as u8 & 2 | wide);
                    operand(r, &mut c, reg);
                }
                1 => {
                    c.code.push(sub << 3 | 4 | wide);
                    immediate(r, &mut c, bytes);
                }
                _ => {
                    let form = r.pick(&[0x80, 0x81, 0x83]);
                    c.code.push(form);
                    operand(r, &mut c, sub);
                    immediate(r, &mut c, if form == 0x81 { size } else { 1 });
                }
            }
            if logic {
                c.flags &= !flag::AF;
            }
            format!("arithmetic {sub}")
        }
        5..=7 => {
            let form = r.pick(&[0xc0, 0xd0, 0xd2]) | wide;
            c.code.push(form);
            operand(r, &mut c, sub);
            let count = match form & 0xfe {
                0xc0 => {
                    let count = r.next() as u8;
                    c.code.push(count);
                    count
                }
                0xd0 => 1,
                _ => c.regs[1] as u8,
            } & 31;
            if sub >= 4 {
                c.flags &= !flag::AF;
            }
            if count > 1 {
                c.flags &= !flag::OF;
            }
            if usize::from(count) >= 8 * bytes && matches!(sub, 4..=6) {
                c.flags &= !flag::CF;
            }
            format!("shift {sub}")
        }
        8 => {
            c.code.push(0x84 | wide);
            operand(r, &mut c, reg);
            c.flags &= !flag::AF;
            "test".into()
        }
        9 => {
            c.code.push(0x88 | r.next() as u8 & 3);
            operand(r, &mut c, reg);
            "mov".into()
        }
        10 => {
            c.code.extend([0x0f, r.pick(&[0xb6, 0xb7, 0xbe, 0xbf])]);
            operand(r, &mut c, reg);
            "movzx, movsx".into()
        }
        11 => {
            c.code.push(0x40 | r.next() as u8 & 8 | reg);
            "inc, dec".into()
        }
        12 | 13 => {
            let sub = if sub == 1 { 0 } else { sub };
            if sub >= 6 && r.below(4) != 0 {
                // A high half that makes most quotients fit.
                let a = c.regs[0];
                let small = r.next() & 3;
                match (bytes, sub) {
                    (1, 6) => c.regs[0] = a & 0x3ff,
                    (1, _) => c.regs[0] = (a as i16 >> 7) as u32,
                    (_, 6) => c.regs[2] = small,
                    (2, _) => c.regs[2] = (a as i16 >> 15) as u32,
                    _ => c.regs[2] = (a as i32 >> 31) as u32,
                }
            }
            c.code.push(0xf6 | wide);
            operand(r, &mut c, sub);
            match sub {
                0 => {
                    immediate(r, &mut c, bytes);
                    c.flags &= !flag::AF;
                }
                4 | 5 => c.flags = flag::CF | flag::OF,
                6 | 7 => c.flags = 0,
                _ => {}
            }
            format!("group 3 {sub}")
        }
        14 => {
            let left = r.pick(&[0xa4, 0xac]);
            c.code.extend([0x0f, left | wide]);
            operand(r, &mut c, reg);
            let mut count = c.regs[1] as u8;
            if wide == 0 {
                count = r.next() as u8;
                c.code.push(count);
            }
            let count = count & 31;
            if usize::from(count) > 8 * size {
                return None;
            }
            c.flags &= !flag::AF;
            if count > 1 {
                c.flags &= !flag::OF;
            }
            "shld, shrd".into()
        }
        15 => {
            c.code.extend([0x0f, r.pick(&[0xa3, 0xab, 0xb3, 0xbb])]);
            let at = c.code.len();
            let before = c.regs;
            if operand(r, &mut c, reg) {
                // The bit offset reaches 64 bytes either way.
                if c.regs[usize::from(reg)] != before[usize::from(reg)] || c.code[at] & 7 == reg {
                    return None;
                }
                c.regs[usize::from(reg)] = (r.next() & 0x3ff).wrapping_sub(0x200);
            }
            c.flags = flag::CF | flag::ZF;
            "bit tests".into()
        }
        16 => {
            c.code.extend([0x0f, 0xba]);
            operand(r, &mut c, 4 | sub);
            c.code.push(r.next() as u8);
            c.flags = flag::CF | flag::ZF;
            "bit tests, immediate".into()
        }
        17 => {
            c.code.extend([0x0f, 0xbc | wide]);
            operand(r, &mut c, reg);
            c.flags = flag::ZF;
            "bsf, bsr".into()
        }
        18 => {
            match r.below(3) {
                0 => {
                    c.code.extend([0x0f, 0xaf]);
                    operand(r, &mut c, reg);
                }
                n => {
                    c.code.push(if n == 1 { 0x69 } else { 0x6b });
                    operand(r, &mut c, reg);
                    immediate(r, &mut c, if n == 1 { size } else { 1 });
                }
            }
            c.flags = flag::CF | flag::OF;
            "imul".into()
        }
        19 => {
            let op = r.pick(&[0x27, 0x2f, 0x37, 0x3f, 0xd4, 0xd5]);
            c.code.push(op);
            c.flags = match op {
                0x27 | 0x2f => all & !flag::OF,
                0x37 | 0x3f => flag::CF | flag::AF,
                _ => {
                    c.code.push(r.below(30) as u8 + 1);
                    flag::SF | flag::ZF | flag::PF
                }
            };
            format!("decimal {op:02x}")
        }
        20 => {
            c.code.extend([0x0f, 0x90 | r.next() as u8 & 15]);
            operand(r, &mut c, 0);
            "setcc".into()
        }
        21 => {
            let op = r.pick(&[
                0x98, 0x99, 0xf5, 0xf8, 0xf9, 0xfc, 0xfd, 0x9e, 0x9f, 0x60, 0x50, 0x59, 0x91,
            ]);
            c.code.push(op);
            format!("plain {op:02x}")
        }
        22 => {
            let op = r.pick(&[0xa4, 0xa6, 0xaa, 0xac, 0xae]) | wide;
            match r.below(3) {
                0 => {}
                1 if matches!(op, 0xa6 | 0xa7 | 0xae | 0xaf) => c.code.insert(0, 0xf2),
                _ => c.code.insert(0, 0xf3),
            }
            c.code.push(op);
            c.regs[1] = r.below(20);
            c.regs[6] = DATA + 0x100 + r.below(0x100);
            c.regs[7] = DATA + 0x180 + r.below(0x100);
            format!("string {op:02x}")
        }
        _ => match r.below(6) {
            0 => {
                c.code.push(0x8d);
                if !operand(r, &mut c, reg) {
                    return None;
                }
                "lea".into()
            }
            1 => {
                c.code.push(0xff);
                operand(r, &mut c, 6);
                "push".into()
            }
            2 => {
                c.code.push(0x8f);
                operand(r, &mut c, 0);
                "pop".into()
            }
            3 => {
                c.regs[5] = DATA + 0x200;
                c.code.push(0xc9);
                "leave".into()
            }
            4 => {
                c.regs[5] = DATA + 0x280;
                c.code.extend([0xc8, r.next() as u8 & 0x3c, 0, r.below(5) as u8]);
                "enter".into()
            }
            _ => {
                c.code.push(0x86 | wide);
                operand(r, &mut c, reg);
                "xchg".into()
            }
        },
    };
    (c.code.len() <= 16).then_some(c)
}

/// A processor in flat 32-bit protected mode about to run the code page.
fn flat() -> (Cpu, Vec<u8>) {
    let mut low = vec![0; 4096];
    #[rustfmt::skip]
    let real = [
        0x66, 0x0f, 0x01, 0x16, 0x00, 0x02,             // LGDT [200h]
        0x0f, 0x20, 0xc0, 0x0c, 0x01, 0x0f, 0x22, 0xc0, // CR0's PE
        0x66, 0xea, 0x50, 0x01, 0, 0, 8, 0,             // JMP 8:150h
    ];
    low[0x100..0x100 + real.len()].copy_from_slice(&real);
    #[rustfmt::skip]
    let wide = [
        0x66, 0xb8, 0x10, 0, 0x8e, 0xd8, 0x8e, 0xc0, 0x8e, 0xd0, // DS, ES, SS
        0xe9, 0xa1, 0xfe, 0xff, 0x2f,                           // JMP 30000000h
    ];
    low[0x150..0x150 + wide.len()].copy_from_slice(&wide);
    low[0x200..0x206].copy_from_slice(&[0x17, 0, 0, 3, 0, 0]);
    low[0x308..0x310].copy_from_slice(&[0xff, 0xff, 0, 0, 0, 0x9b, 0xcf, 0]);
    low[0x310..0x318].copy_from_slice(&[0xff, 0xff, 0, 0, 0, 0x93, 0xcf, 0]);
    let mut memory = Memory { code: [0x90; 32], data: [0; DATA_LEN], low, outside: false };
    let mut cpu = Cpu::new();
    for _ in 0..11 {
        cpu.step(&mut memory);
    }
    assert_eq!(cpu.linear_ip(), CODE);
    (cpu, memory.low)
}

struct Answer {
    record: Vec<u8>,
    state: Vec<u8>,
    data: [u8; DATA_LEN],
    flags: u32,
    name: String,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, host, count, seed] = &args[..] else {
        eprintln!("usage: host_compare HOST COUNT SEED");
        std::process::exit(2);
    };
    let count: u64 = count.parse().expect("a count");
    let seed: u64 = seed.parse().expect("a seed");
    let mut r = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut child = Command::new(host)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the host program runs");
    let mut to = child.stdin.take().expect("its input");
    let mut from = child.stdout.take().expect("its output");
    let (tx, rx) = sync_channel::<Answer>(64);
    let reader = std::thread::spawn(move || {
        let mut differ = BTreeMap::<String, u64>::new();
        for a in rx {
            let mut host = vec![0; 36 + DATA_LEN];
            if from.read_exact(&mut host).is_err() {
                println!("the host program died at {}: {:02x?}", a.name, &a.record[..16]);
                return false;
            }
            let word = |v: &[u8]| u32::from_le_bytes(v[32..36].try_into().expect("four bytes"));
            let flags = (word(&host) ^ word(&a.state)) & a.flags;
            if host[..32] != a.state[..32] || flags != 0 || host[36..] != a.data {
                let seen = differ.entry(a.name).or_default();
                *seen += 1;
                if *seen <= 3 {
                    println!(
                        "{:02x?} from {:02x?}\n  host {:02x?}\n  core {:02x?} flags {flags:x}",
                        &a.record[..16],
                        &a.record[16..52],
                        &host[..36],
                        a.state
                    );
                }
            }
        }
        println!("differences: {differ:?}");
        differ.is_empty()
    });
    let (ready, low) = flat();
    let mut faults = BTreeMap::<String, u64>::new();
    let mut done = 0;
    while done < count {
        let Some(c) = case(&mut r) else { continue };
        let mut code = [0x90; 16];
        code[..c.code.len()].copy_from_slice(&c.code);
        let mut data = [0; DATA_LEN];
        for word in data.as_chunks_mut::<4>().0 {
            *word = r.value().to_le_bytes();
        }
        let direction = if r.below(4) == 0 { flag::DF } else { 0 };
        let flags = 2 | flag::IF | r.next() & 0x8d5 | direction;
        let mut record = code.to_vec();
        record.extend(c.regs.iter().flat_map(|v| v.to_le_bytes()));
        record.extend(flags.to_le_bytes());
        record.extend(data);

        let mut memory = Memory { code: [0x90; 32], data, low: low.clone(), outside: false };
        let mut cpu = ready.clone();
        cpu.set_cycles(START);
        // POPFD from the data page gives the flags.
        memory.code[0] = 0x9d;
        memory.data[..4].copy_from_slice(&flags.to_le_bytes());
        cpu.set_reg(4, DATA);
        cpu.step(&mut memory);
        memory.data = data;
        memory.code[1..17].copy_from_slice(&code);
        for (n, &val) in c.regs.iter().enumerate() {
            cpu.set_reg(n, val);
        }
        let end = CODE + 1 + c.code.len() as u32;
        let mut steps = 0;
        while cpu.linear_ip() != end && steps < 100 && !cpu.shut_down() {
            cpu.step(&mut memory);
            steps += 1;
        }
        if cpu.linear_ip() != end || memory.outside {
            *faults.entry(c.name).or_default() += 1;
            continue;
        }
        let mut state: Vec<u8> = (0..8).flat_map(|n| cpu.reg(n).to_le_bytes()).collect();
        state.extend(cpu.eflags().to_le_bytes());
        let answer = Answer {
            record: record.clone(),
            state,
            data: memory.data,
            flags: c.flags | flag::DF,
            name: c.name,
        };
        if tx.send(answer).is_err() || to.write_all(&record).is_err() {
            break;
        }
        done += 1;
    }
    drop(tx);
    let same = reader.join().expect("the reader ends");
    drop(to);
    let _ = child.wait();
    println!("{done} instructions compared; not compared, as they fault: {faults:?}");
    std::process::exit(i32::from(!same));
}
