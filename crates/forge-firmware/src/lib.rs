//! Watches a console's own program (a BIOS, a boot ROM, a chip's firmware) where it meets the game,
//! to write our own replacement from what it is seen to do: the harness's
//! [`guides/firmware.md`](https://github.com/emuforge/harness/blob/main/guides/firmware.md).
//!
//! The original, from a dump of the developer's own console, runs the game. At each call from the
//! game into it, the machine is copied, and the copy runs the same call with ours, from the same
//! state. So each of our routines is tested in the original's setting, one call at a time, and one
//! difference does not hide those after it. What is compared is what crosses the boundary: the
//! registers, where the call returns to, the memories that the emulator names, and the time.
//!
//! **What matters to the game** is found by following it: for the first calls at each address that
//! differ, the original's state after the call gets only our registers, then the memories that
//! the emulator marks as followed too, and both go on with the original for a while, with the time
//! the same. Most differences in registers and in time change nothing.
//!
//! **What is never shown:** no instruction inside the original is logged. A value that the call
//! could have taken from the original's own bytes (one that equals a byte that it read of them as
//! data) is shown as `rom`, and then only whether each side wrote there is compared. A call that
//! read [`Options::bulk`] or more of them copies its content (a font, a picture, a tune), and is told
//! only as where and how much each side wrote. A memory that holds the stack is not compared below
//! the game's stack pointer: that is where the routines keep their return addresses. A value that
//! the original changed after reading it, or kept from an earlier call, is not recognised.
//!
//! An emulator implements [`Watched`] for its console in its developer program, behind a Cargo
//! feature that is off by default, and calls [`compare`]. `tools/firmware.py` runs it over a list of
//! games and ranks the routines by how many games ours changes.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use sha1::{Digest, Sha1};

/// A dump that an emulator knows: its SHA-1, and its name. A hash is a fact about a file.
#[derive(Clone, Copy, Debug)]
pub struct Known {
    /// The SHA-1, in small hexadecimal digits.
    pub sha1: &'static str,
    /// The name, as the known good dumps' lists have it.
    pub name: &'static str,
}

/// Which known dump this is. A dump that is not known gives its SHA-1 as the error: a tool can go
/// on, and says so.
///
/// # Errors
/// The dump's SHA-1, when no known dump has it.
pub fn identify(dump: &[u8], known: &[Known]) -> Result<&'static str, String> {
    let sha1: String = Sha1::digest(dump).iter().map(|b| format!("{b:02x}")).collect();
    known.iter().find(|k| k.sha1 == sha1).map(|k| k.name).ok_or(sha1)
}

/// A register as the comparison sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Register {
    /// Its name.
    pub name: &'static str,
    /// Its value.
    pub value: u64,
    /// How many bytes it has.
    pub bytes: u8,
    /// The bits that are compared: all, or the documented flags of a flag register.
    pub compared: u64,
}

/// A memory that the game, the console's program and the chips see: RAM, video memory, a chip's
/// registers.
#[derive(Clone, Debug)]
pub struct Memory<'a> {
    /// Its name, as a tool's options name it.
    pub name: &'static str,
    /// The address of its first byte, in its own space.
    pub base: u32,
    /// What it holds.
    pub bytes: Cow<'a, [u8]>,
    /// Whether the CPU's stack is in it (it grows down): it is not compared below the game's stack
    /// pointer.
    pub stack: bool,
    /// Whether following puts ours into the original's state ([`Watched::take_memory`]).
    pub followed: bool,
}

/// A write of the CPU to a chip's port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Write {
    /// Where.
    pub address: u32,
    /// What.
    pub value: u32,
    /// How many bytes.
    pub bytes: u8,
}

/// A call from the game into the console's program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    /// Where it went.
    pub entry: u32,
    /// The game's instruction that went there.
    pub from: u32,
    /// The stack pointer at or above which the game has its place again: where it was before a
    /// call put its return address on the stack.
    pub back: u32,
}

/// A console in an emulator's developer program, with the original's program in it. A clone is a
/// copy that goes on by itself.
pub trait Watched: Clone {
    /// Starts a frame with player 1's buttons, and gives the cycle at which it ends.
    fn begin_frame(&mut self, input: u32) -> u64;
    /// Catches the chips up at the end of a frame.
    fn end_frame(&mut self);
    /// Runs one instruction, or an interrupt's entry. True when an interrupt was taken.
    fn step(&mut self) -> bool;
    /// The CPU's cycles since power on.
    fn cycles(&self) -> u64;
    /// The cycles of a frame, for how long a call may take and how long to follow.
    fn frame_cycles(&self) -> u64;
    /// The program counter.
    fn pc(&self) -> u32;
    /// The stack pointer.
    fn sp(&self) -> u32;
    /// Whether an address is the console's program.
    fn in_firmware(&self, address: u32) -> bool;
    /// After a step from `from`: the call, when the game went into the console's program. Not a
    /// return into it, and not an interrupt that it passes on to the game.
    fn entered(&self, from: u32) -> Option<Call>;
    /// Whether `call` has returned control to the game.
    ///
    /// The default checks that the program counter left the console's program and the stack
    /// pointer is at or above `call.back`. Consoles whose firmware can switch threads (returning
    /// with a lower stack pointer) or invoke a game-registered callback while still in exception
    /// context override this.
    fn returned(&self, call: &Call) -> bool {
        !self.in_firmware(self.pc()) && self.sp() >= call.back
    }
    /// The registers that a call is given and gives back. Not those that count instructions or
    /// refresh memory.
    fn registers(&self) -> Vec<Register>;
    /// Takes `from`'s registers, as [`Watched::registers`] has them, and the interrupt flags.
    fn take_registers(&mut self, from: &Self);
    /// The memories to compare.
    fn memories(&self) -> Vec<Memory<'_>>;
    /// Takes `from`'s memory of this name, one that is [`Memory::followed`].
    fn take_memory(&mut self, name: &str, from: &Self);
    /// From now on, notes each address of the console's program that is read as data, and not
    /// fetched as code.
    fn note_reads(&mut self);
    /// What was noted since [`Watched::note_reads`], which stops noting.
    fn take_reads(&mut self) -> Vec<u32>;
    /// What else was noted since [`Watched::note_reads`]: the console's program's bytes that were
    /// read as data by another part of the machine, such as a second processor that runs a part of
    /// the program that the original copied to its RAM. Values equal to these are hidden too, but
    /// they do not make a call one that copies its content ([`Options::bulk`]), as such a processor
    /// reads its own variables all the time. Their addresses are as [`Watched::firmware_byte`]
    /// takes them. None, unless an emulator has such a part.
    fn take_other_reads(&mut self) -> Vec<u32> {
        Vec::new()
    }
    /// From now on, notes what the CPU writes to the chips' ports, in order. None, unless an
    /// emulator notes them.
    fn note_writes(&mut self) {}
    /// What was noted since [`Watched::note_writes`]: each write's address, value and size in
    /// bytes, the first ones in order, and how many there were in all.
    fn take_writes(&mut self) -> (Vec<Write>, usize) {
        (Vec::new(), 0)
    }
    /// A byte of the console's program, to hide values equal to it. Never shown.
    fn firmware_byte(&self, address: u32) -> u8;
    /// Puts our program in place of the original.
    fn use_ours(&mut self);
}

/// What [`compare`] does.
#[derive(Clone, Debug)]
pub struct Options {
    /// How many frames.
    pub frames: usize,
    /// Prints the first this many calls that differed, as they come.
    pub detail: usize,
    /// Prints only those of this address.
    pub only: Option<u32>,
    /// Prints 8 bytes of this memory at this address before each call, and after it on each side.
    pub watch: Option<(String, u32)>,
    /// A call that reads this many bytes of the console's program copies its content.
    pub bulk: usize,
    /// How long a call may take, in frames.
    pub budget: u64,
    /// How long to follow, in frames.
    pub follow: u64,
    /// How many calls of each address to follow.
    pub followed: usize,
    /// Hexadecimal digits of an address.
    pub digits: usize,
    /// How many writes to ports are shown of each side, from the first that differs.
    pub writes: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            frames: 2400,
            detail: 0,
            only: None,
            watch: None,
            bulk: 64,
            budget: 4,
            follow: 60,
            followed: 3,
            digits: 4,
            writes: 6,
        }
    }
}

/// How one side's call went.
struct Ran {
    returned: bool,
    cycles: u64,
    interrupts: u32,
    lowest_sp: u32,
    /// What it wrote to ports, the first ones, and how many there were.
    writes: (Vec<Write>, usize),
}

/// Runs the call that has just entered the console's program until the game has its place again.
fn run_call<W: Watched>(machine: &mut W, call: &Call, budget: u64) -> Ran {
    let start = machine.cycles();
    let (mut interrupts, mut lowest_sp) = (0, machine.sp());
    machine.note_writes();
    loop {
        interrupts += u32::from(machine.step());
        lowest_sp = lowest_sp.min(machine.sp());
        let cycles = machine.cycles() - start;
        let returned = machine.returned(call);
        if returned || cycles > budget {
            let writes = machine.take_writes();
            return Ran { returned, cycles, interrupts, lowest_sp, writes };
        }
    }
}

/// Where the writes to ports of both sides first differ, and a few from there on.
fn writes_differ(
    real: &Ran,
    ours: &Ran,
    mask: &Mask,
    digits: usize,
    most: usize,
) -> Option<String> {
    let (a, b) = (&real.writes, &ours.writes);
    if a == b {
        return None;
    }
    let first = a.0.iter().zip(&b.0).position(|(x, y)| x != y).unwrap_or(a.0.len().min(b.0.len()));
    let show = |list: &[Write], hide: bool| -> String {
        let shown: Vec<String> = list
            .iter()
            .skip(first)
            .take(most)
            .map(|w| {
                let value = (0..w.bytes).map(|i| (w.value >> (8 * i)) as u8);
                let value = if hide && value.into_iter().any(|v| mask.hides(v)) {
                    "rom".to_string()
                } else {
                    hex(w.value.into(), usize::from(w.bytes) * 2)
                };
                format!("{}={value}", hex(w.address.into(), digits))
            })
            .collect();
        if shown.is_empty() { "nothing".into() } else { shown.join(" ") }
    };
    Some(format!(
        "{} and ours {} writes; from write {first}: {}, ours {}",
        a.1,
        b.1,
        show(&a.0, true),
        show(&b.0, false)
    ))
}

/// Whether a value could be one of the original's own bytes, so that it is not shown.
struct Mask {
    bulk: bool,
    values: BTreeSet<u8>,
}

impl Mask {
    fn hides(&self, value: u8) -> bool {
        self.bulk || self.values.contains(&value)
    }

    fn show(&self, register: &Register) -> String {
        let bytes = (0..register.bytes).map(|i| (register.value >> (8 * i)) as u8);
        if bytes.into_iter().any(|b| self.hides(b)) {
            "rom".into()
        } else {
            hex(register.value, usize::from(register.bytes) * 2)
        }
    }
}

fn hex(value: u64, digits: usize) -> String {
    format!("{value:0digits$X}")
}

/// A byte where the two sides differ: its offset, both values when they may be shown, and whether
/// each side wrote it.
type Differs = (usize, Option<(u8, u8)>, (bool, bool));

fn bytes_differ(
    before: &[u8],
    real: &[u8],
    ours: &[u8],
    mask: &Mask,
    skip: &dyn Fn(usize) -> bool,
) -> Vec<Differs> {
    let mut out = Vec::new();
    for at in 0..real.len().min(ours.len()).min(before.len()) {
        if skip(at) || real[at] == ours[at] {
            continue;
        }
        let wrote = (real[at] != before[at], ours[at] != before[at]);
        if mask.hides(real[at]) {
            if wrote.0 != wrote.1 {
                out.push((at, None, wrote));
            }
        } else {
            out.push((at, Some((real[at], ours[at])), wrote));
        }
    }
    out
}

fn ranges(base: u32, digits: usize, offsets: impl Iterator<Item = usize>) -> String {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for at in offsets {
        match spans.last_mut() {
            Some((_, end)) if *end + 1 == at => *end = at,
            _ => spans.push((at, at)),
        }
    }
    let address = |at: usize| hex(u64::from(base) + at as u64, digits);
    let text: Vec<String> = spans
        .iter()
        .take(8)
        .map(|&(a, b)| if a == b { address(a) } else { format!("{}-{}", address(a), address(b)) })
        .collect();
    let more =
        if spans.len() > 8 { format!(" and {} more", spans.len() - 8) } else { String::new() };
    format!("{}{more}", text.join(","))
}

/// What both sides are, after one call.
struct After<'a, W> {
    machine: &'a W,
    ran: &'a Ran,
}

/// The differences of one call, each with its kind.
fn differences<W: Watched>(
    before: &W,
    real: &After<'_, W>,
    ours: &After<'_, W>,
    mask: &Mask,
    call: &Call,
    options: &Options,
) -> Vec<(&'static str, String)> {
    let digits = options.digits;
    let mut out: Vec<(&'static str, String)> = Vec::new();
    if !real.ran.returned && !ours.ran.returned {
        // Both are still inside, as in a routine that waits for a key: nothing to compare yet.
        out.push(("long", format!("neither returned within {} cycles", real.ran.cycles)));
        return out;
    }
    if real.ran.returned != ours.ran.returned {
        let who = if real.ran.returned { "ours" } else { "the original" };
        out.push(("return", format!("{who} did not return within {} cycles", real.ran.cycles)));
    } else if real.machine.pc() != ours.machine.pc() || real.machine.sp() != ours.machine.sp() {
        let at =
            |m: &W| format!("{} SP {}", hex(m.pc().into(), digits), hex(m.sp().into(), digits));
        out.push(("place", format!("back at {}, ours {}", at(real.machine), at(ours.machine))));
    }
    if let Some(text) = writes_differ(real.ran, ours.ran, mask, digits, options.writes) {
        out.push(("ports", text));
    }
    if real.ran.interrupts != ours.ran.interrupts {
        out.push((
            "interrupt",
            format!(
                "interrupts during it: {} and ours {}",
                real.ran.interrupts, ours.ran.interrupts
            ),
        ));
    }
    let regs: Vec<String> = real
        .machine
        .registers()
        .iter()
        .zip(ours.machine.registers())
        .filter(|(r, o)| r.value & r.compared != o.value & o.compared)
        .map(|(r, o)| {
            if r.compared == u64::MAX >> (64 - 8 * u32::from(r.bytes)) {
                format!(
                    "{} {} ours {}",
                    r.name,
                    mask.show(r),
                    hex(o.value, usize::from(o.bytes) * 2)
                )
            } else {
                // A flag register: its compared bits, as bits.
                let width = usize::from(r.bytes) * 8;
                format!(
                    "{} {:0width$b} ours {:0width$b}",
                    r.name,
                    r.value & r.compared,
                    o.value & o.compared
                )
            }
        })
        .collect();
    if !regs.is_empty() {
        out.push(("regs", regs.join(", ")));
    }
    let low = real.ran.lowest_sp.min(ours.ran.lowest_sp);
    let (b, r, o) = (before.memories(), real.machine.memories(), ours.machine.memories());
    for ((b, r), o) in b.iter().zip(&r).zip(&o) {
        let dead = |at: usize| {
            let address = u64::from(b.base) + at as u64;
            b.stack && address >= u64::from(low) && address < u64::from(call.back)
        };
        let found = bytes_differ(&b.bytes, &r.bytes, &o.bytes, mask, &dead);
        if found.is_empty() {
            continue;
        }
        let address = |at: usize| hex(u64::from(b.base) + at as u64, digits);
        // A followed memory (RAM) is listed; another (video memory) only when the list is short.
        let listed = b.followed || (found.len() <= 8 && found.iter().all(|(_, v, _)| v.is_some()));
        let text = if listed {
            let shown: Vec<String> = found
                .iter()
                .take(12)
                .map(|(at, values, wrote)| match values {
                    Some((x, y)) => format!("{} {x:02X}/{y:02X}", address(*at)),
                    None => {
                        let who = if wrote.0 { "the original" } else { "ours" };
                        format!("{} written by {who}", address(*at))
                    }
                })
                .collect();
            let more =
                if found.len() > 12 { format!(" (+{})", found.len() - 12) } else { String::new() };
            format!("{}{more}", shown.join(" "))
        } else {
            let only = |first: bool| {
                found
                    .iter()
                    .filter(|(_, _, w)| if first { w.0 && !w.1 } else { w.1 && !w.0 })
                    .count()
            };
            format!(
                "{} bytes at {} ({} written only by the original, {} only by ours)",
                found.len(),
                ranges(b.base, digits, found.iter().map(|(at, _, _)| *at)),
                only(true),
                only(false)
            )
        };
        out.push((b.name, text));
    }
    out
}

/// Puts what our call left into the original's state after its call, the time and the rest being
/// the same: our registers, and with `memories` our followed memories too. Then follows both, and
/// says how many bytes of each memory differ. Only counts: no value is shown. In a memory with the
/// stack, the bytes from `dead.0` up to `dead.1` (below the game's stack pointer, where each side's
/// routine left its own return addresses and saved registers) are not counted: a game that reads
/// them changes other bytes too.
fn follow<W: Watched>(
    real: &W,
    ours: &W,
    memories: bool,
    cycles: u64,
    dead: (u32, u32),
) -> Vec<(&'static str, usize)> {
    let (mut a, mut b) = (real.clone(), real.clone());
    b.take_registers(ours);
    if memories {
        for memory in ours.memories() {
            if memory.followed {
                b.take_memory(memory.name, ours);
            }
        }
    }
    let end = a.cycles() + cycles;
    for side in [&mut a, &mut b] {
        while side.cycles() < end {
            side.step();
        }
        side.end_frame();
    }
    a.memories()
        .iter()
        .zip(b.memories())
        .map(|(x, y)| {
            let counted = |at: usize| {
                let address = u64::from(x.base) + at as u64;
                !(x.stack && address >= u64::from(dead.0) && address < u64::from(dead.1))
            };
            let differ = x
                .bytes
                .iter()
                .zip(y.bytes.iter())
                .enumerate()
                .filter(|(at, (p, q))| p != q && counted(*at))
                .count();
            (x.name, differ)
        })
        .collect()
}

/// What is said of each address of the console's program that games call.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    /// Calls.
    pub calls: usize,
    /// Calls in which nothing differed.
    pub same: usize,
    /// Calls that differed in more than registers and interrupts.
    pub visible: usize,
    /// Followed calls after which the game went on the same.
    pub harmless: usize,
    /// Followed calls after which it did not.
    pub diverged: usize,
    /// The original's cycles, all calls.
    pub cycles: u64,
    /// Ours.
    pub ours: u64,
    /// How often each kind of difference came.
    pub kinds: BTreeMap<&'static str, usize>,
    /// The first call that differed, as text.
    pub first: Option<String>,
}

/// What [`compare`] found.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// The frame of the first call from the game, if any.
    pub first_call: Option<usize>,
    /// Each address that games called.
    pub entries: BTreeMap<u32, Entry>,
    /// Hexadecimal digits of an address.
    pub digits: usize,
}

impl Report {
    /// The report as text: a line for all calls, a line for each address with the first call that
    /// differed, and at the end one line of JSON (`{"firmware": ...}`) for tools.
    #[must_use]
    pub fn text(&self) -> String {
        let total: usize = self.entries.values().map(|e| e.calls).sum();
        let same: usize = self.entries.values().map(|e| e.same).sum();
        let first = self.first_call.map_or_else(|| "none".into(), |f| f.to_string());
        let mut out =
            format!("calls {total} same {same} differ {} first-call-frame {first}\n", total - same);
        let mut json = Vec::new();
        for (address, e) in &self.entries {
            let calls = e.calls.max(1) as u64;
            let kinds: Vec<String> = e.kinds.iter().map(|(k, n)| format!("{k} {n}")).collect();
            let at = hex(u64::from(*address), self.digits);
            let _ = writeln!(
                out,
                "entry {at} calls {} same {} visible {} followed harmless {} diverged {} cycles {} ours {} {}",
                e.calls,
                e.same,
                e.visible,
                e.harmless,
                e.diverged,
                e.cycles / calls,
                e.ours / calls,
                kinds.join(", ")
            );
            if let Some(first) = &e.first {
                let _ = writeln!(out, "    first: {first}");
            }
            json.push(serde_json::json!({
                "entry": at, "calls": e.calls, "same": e.same, "visible": e.visible,
                "harmless": e.harmless, "diverged": e.diverged,
                "cycles": e.cycles / calls, "ours": e.ours / calls, "kinds": e.kinds,
            }));
        }
        let summary = serde_json::json!({
            "firmware": { "calls": total, "same": same, "first_call": self.first_call, "entries": json }
        });
        let _ = writeln!(out, "{summary}");
        out
    }
}

/// Runs `options.frames` frames with the original in `machine`, and compares each call from the
/// game with ours. `input` gives player 1's buttons for each frame, counted from 1. The calls that
/// [`Options::detail`] asks for are printed as they come.
pub fn compare<W: Watched>(
    machine: &mut W,
    input: &dyn Fn(usize) -> u32,
    options: &Options,
) -> Report {
    let mut report = Report { digits: options.digits, ..Report::default() };
    let frame_cycles = machine.frame_cycles();
    let budget = options.budget * frame_cycles;
    let mut detail = options.detail;
    let mut frame = 1;
    let mut until = machine.begin_frame(input(frame));
    'run: loop {
        while machine.cycles() >= until {
            machine.end_frame();
            frame += 1;
            if frame > options.frames {
                break 'run;
            }
            until = machine.begin_frame(input(frame));
        }
        let from = machine.pc();
        machine.step();
        let Some(call) = machine.entered(from) else { continue };
        report.first_call.get_or_insert(frame);
        let given: Vec<String> = machine
            .registers()
            .iter()
            .map(|r| format!("{}={}", r.name, hex(r.value, usize::from(r.bytes) * 2)))
            .collect();
        let before = machine.clone();
        let mut other = machine.clone();
        other.use_ours();
        machine.note_reads();
        let real_ran = run_call(machine, &call, budget);
        let read: BTreeSet<u32> = machine.take_reads().into_iter().collect();
        let elsewhere: BTreeSet<u32> = machine.take_other_reads().into_iter().collect();
        let our_ran = run_call(&mut other, &call, budget);
        let mask = Mask {
            bulk: read.len() >= options.bulk,
            values: read.iter().chain(&elsewhere).map(|&at| machine.firmware_byte(at)).collect(),
        };
        let found = differences(
            &before,
            &After { machine: &*machine, ran: &real_ran },
            &After { machine: &other, ran: &our_ran },
            &mask,
            &call,
            options,
        );
        let entry = report.entries.entry(call.entry).or_default();
        entry.calls += 1;
        entry.cycles += real_ran.cycles;
        entry.ours += our_ran.cycles;
        if found.is_empty() {
            entry.same += 1;
            continue;
        }
        let digits = options.digits;
        let mut text =
            format!("frame {frame} from {} {}", hex(call.from.into(), digits), given.join(" "));
        if mask.bulk {
            let _ = write!(text, " [copies its own content: {} bytes read]", read.len());
        } else if !read.is_empty() {
            let _ = write!(text, " [read {} of its own bytes]", read.len());
        }
        if let Some((name, at)) = &options.watch {
            let show = |m: &W, hide: bool| -> String {
                let memories = m.memories();
                let Some(memory) = memories.iter().find(|x| x.name == name) else {
                    return "no such memory".into();
                };
                (0..8u32)
                    .map(|i| {
                        let offset = at.wrapping_add(i).wrapping_sub(memory.base) as usize;
                        match memory.bytes.get(offset) {
                            Some(&v) if hide && mask.hides(v) => "rom".into(),
                            Some(v) => format!("{v:02X}"),
                            None => "--".into(),
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let _ = write!(
                text,
                "\n      at {name} {}: before {}, after {}, ours {}",
                hex((*at).into(), digits),
                show(&before, false),
                show(machine, true),
                show(&other, false)
            );
        }
        for (kind, what) in &found {
            *entry.kinds.entry(kind).or_default() += 1;
            let _ = write!(text, "\n      {kind}: {what}");
        }
        if found.iter().any(|(kind, _)| !matches!(*kind, "regs" | "interrupt")) {
            entry.visible += 1;
        }
        let followed_kinds = |kind: &str| {
            // What was written to ports cannot be taken over: following then tells whether the
            // rest of the difference changes the game, and the ports are told as they are
            matches!(kind, "regs" | "interrupt" | "ports")
                || machine.memories().iter().any(|m| m.followed && m.name == kind)
        };
        let followable = found.iter().all(|(kind, _)| followed_kinds(kind));
        if followable && entry.harmless + entry.diverged < options.followed {
            let length = options.follow * frame_cycles;
            let dead = (real_ran.lowest_sp.min(our_ran.lowest_sp), call.back);
            let regs = follow(machine, &other, false, length, dead);
            let all = follow(machine, &other, true, length, dead);
            let say = |counts: &[(&str, usize)]| {
                let differ: Vec<String> = counts
                    .iter()
                    .filter(|(_, n)| *n > 0)
                    .map(|(m, n)| format!("{n} bytes of {m}"))
                    .collect();
                if differ.is_empty() {
                    "the same".to_string()
                } else {
                    format!("{} differ", differ.join(", "))
                }
            };
            if all.iter().all(|(_, n)| *n == 0) {
                entry.harmless += 1;
            } else {
                entry.diverged += 1;
            }
            let _ = write!(
                text,
                "\n      after {} frames with our registers: {}; with our memories too: {}",
                options.follow,
                say(&regs),
                say(&all)
            );
        }
        if detail > 0 && options.only.is_none_or(|only| only == call.entry) {
            detail -= 1;
            println!("differs {} {text}", hex(call.entry.into(), digits));
        }
        entry.first.get_or_insert(text);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine of a few parts: the game at $100 calls the program at $10 once a step, and the
    /// program, in one step, adds to RAM[0] (2 in the original, 1 in ours), puts it in A, and the
    /// original also copies its own byte at $20 into RAM[1]. A register `X` is the original's only.
    #[derive(Clone, Debug)]
    struct Toy {
        pc: u32,
        sp: u32,
        a: u8,
        x: u8,
        ram: [u8; 4],
        ours: bool,
        cycles: u64,
        reads: Option<Vec<u32>>,
        /// The stack is in RAM, from $7004 down, and ours leaves a byte of its own there.
        stack: bool,
        /// The original's byte is read by another part of the machine, and not by the call.
        elsewhere: bool,
        other_reads: Option<Vec<u32>>,
        /// The original writes A to a port $40, and ours does not.
        ports: bool,
        writes: Option<Vec<Write>>,
        /// Simulates a firmware call that switches to another thread with a lower stack pointer.
        thread_switch: bool,
        /// Whether the CPU is currently inside an exception/firmware level.
        in_exception: bool,
    }

    const ROM_BYTE: u8 = 0x42;

    impl Toy {
        fn new() -> Self {
            Self {
                pc: 0x100,
                sp: 0x80,
                a: 0,
                x: 0,
                ram: [0; 4],
                ours: false,
                cycles: 0,
                reads: None,
                stack: false,
                elsewhere: false,
                other_reads: None,
                ports: false,
                writes: None,
                thread_switch: false,
                in_exception: false,
            }
        }

        fn with_stack() -> Self {
            Self { sp: 0x7004, stack: true, ..Self::new() }
        }
    }

    impl Watched for Toy {
        fn begin_frame(&mut self, _input: u32) -> u64 {
            self.cycles + 100
        }
        fn end_frame(&mut self) {}
        fn step(&mut self) -> bool {
            if self.pc >= 0x100 {
                self.sp = self.sp.saturating_sub(2);
                self.pc = 0x10;
                self.in_exception = true;
                self.cycles += 10;
            } else {
                self.ram[0] = self.ram[0].wrapping_add(if self.ours { 1 } else { 2 });
                self.a = self.ram[0];
                if self.stack && self.ours {
                    self.ram[2] = 0xEE;
                }
                if !self.ours {
                    self.x = self.x.wrapping_add(1);
                    let reads =
                        if self.elsewhere { &mut self.other_reads } else { &mut self.reads };
                    if let Some(reads) = reads {
                        reads.push(0x20);
                    }
                    self.ram[1] = ROM_BYTE;
                    if let Some(writes) = &mut self.writes {
                        writes.push(Write { address: 0x40, value: self.a.into(), bytes: 1 });
                    }
                }
                if self.thread_switch {
                    // Return to user code on another thread's lower stack.
                    self.sp = 0x40;
                } else {
                    self.sp += 2;
                }
                self.pc = 0x100;
                self.in_exception = false;
                self.cycles += if self.ours { 15 } else { 20 };
            }
            false
        }
        fn cycles(&self) -> u64 {
            self.cycles
        }
        fn frame_cycles(&self) -> u64 {
            100
        }
        fn pc(&self) -> u32 {
            self.pc
        }
        fn sp(&self) -> u32 {
            self.sp
        }
        fn in_firmware(&self, address: u32) -> bool {
            address < 0x100
        }
        fn entered(&self, from: u32) -> Option<Call> {
            (from >= 0x100 && self.pc < 0x100).then_some(Call {
                entry: self.pc,
                from,
                back: self.sp + 2,
            })
        }
        fn registers(&self) -> Vec<Register> {
            vec![
                Register { name: "A", value: self.a.into(), bytes: 1, compared: 0xFF },
                Register { name: "X", value: self.x.into(), bytes: 1, compared: 0xFF },
            ]
        }
        fn take_registers(&mut self, from: &Self) {
            (self.a, self.x) = (from.a, from.x);
        }
        fn memories(&self) -> Vec<Memory<'_>> {
            vec![Memory {
                name: "ram",
                base: 0x7000,
                bytes: Cow::Borrowed(&self.ram),
                stack: self.stack,
                followed: true,
            }]
        }
        fn take_memory(&mut self, _name: &str, from: &Self) {
            self.ram = from.ram;
        }
        fn note_reads(&mut self) {
            self.reads = Some(Vec::new());
            self.other_reads = Some(Vec::new());
        }
        fn take_other_reads(&mut self) -> Vec<u32> {
            self.other_reads.take().unwrap_or_default()
        }
        fn take_reads(&mut self) -> Vec<u32> {
            self.reads.take().unwrap_or_default()
        }
        fn firmware_byte(&self, _address: u32) -> u8 {
            ROM_BYTE
        }
        fn note_writes(&mut self) {
            if self.ports {
                self.writes = Some(Vec::new());
            }
        }
        fn take_writes(&mut self) -> (Vec<Write>, usize) {
            let writes = self.writes.take().unwrap_or_default();
            let count = writes.len();
            (writes, count)
        }
        fn use_ours(&mut self) {
            self.ours = true;
        }
    }

    fn run(options: &Options) -> Report {
        compare(&mut Toy::new(), &|_| 0, options)
    }

    #[test]
    fn each_call_is_compared_from_the_originals_state() {
        let report = run(&Options { frames: 3, ..Options::default() });
        let entry = &report.entries[&0x10];
        // 30 cycles a call, in 3 frames of 100.
        assert_eq!((entry.calls, entry.same), (12, 0), "{}", report.text());
        assert_eq!(report.first_call, Some(1));
        // From the same state each time: ours adds 1 where the original adds 2.
        let first = entry.first.as_deref().unwrap_or_default();
        assert!(first.contains("ram: 7000 02/01"), "{first}");
        assert!(first.contains("A 02 ours 01"), "{first}");
        assert_eq!((entry.cycles / 12, entry.ours / 12), (20, 15));
    }

    #[test]
    fn a_value_that_could_be_its_own_byte_is_never_shown() {
        let report = run(&Options { frames: 1, ..Options::default() });
        let text = report.text();
        assert!(text.contains("7001 written by the original"), "{text}");
        assert!(!text.contains("42"), "the original's byte was shown: {text}");
    }

    #[test]
    fn following_tells_what_changes_the_game() {
        let report = run(&Options { frames: 2, ..Options::default() });
        let first = report.entries[&0x10].first.clone().unwrap_or_default();
        // Our registers alone change nothing: the next call writes A and X again. Our RAM does.
        assert!(first.contains("with our registers: the same"), "{first}");
        assert!(first.contains("with our memories too: 1 bytes of ram differ"), "{first}");
        // Three calls are followed (`Options::followed`).
        assert_eq!(report.entries[&0x10].diverged, 3);
    }

    #[test]
    fn what_ours_leaves_below_the_games_stack_is_not_counted_when_following() {
        let report =
            compare(&mut Toy::with_stack(), &|_| 0, &Options { frames: 2, ..Options::default() });
        let first = report.entries[&0x10].first.clone().unwrap_or_default();
        // RAM[0] differs; RAM[2], below the game's stack, is not counted.
        assert!(first.contains("with our memories too: 1 bytes of ram differ"), "{first}");
        assert!(!first.contains("7002"), "{first}");
    }

    #[test]
    fn a_call_that_reads_much_of_it_is_told_only_as_where() {
        let report = run(&Options { frames: 1, bulk: 1, ..Options::default() });
        let first = report.entries[&0x10].first.clone().unwrap_or_default();
        assert!(first.contains("copies its own content"), "{first}");
        assert!(!first.contains("02/01") && first.contains("rom"), "{first}");
    }

    #[test]
    fn a_read_elsewhere_hides_its_value_but_is_no_copy() {
        let mut toy = Toy { elsewhere: true, ..Toy::new() };
        let report =
            compare(&mut toy, &|_| 0, &Options { frames: 1, bulk: 1, ..Options::default() });
        let first = report.entries[&0x10].first.clone().unwrap_or_default();
        assert!(!first.contains("copies its own content"), "{first}");
        assert!(
            first.contains("7001 written by the original") && first.contains("02/01"),
            "{first}"
        );
        assert!(!first.contains("42"), "the original's byte was shown: {first}");
    }

    #[test]
    fn writes_to_ports_are_compared_in_order() {
        let mut toy = Toy { ports: true, ..Toy::new() };
        let report = compare(&mut toy, &|_| 0, &Options { frames: 1, ..Options::default() });
        let first = report.entries[&0x10].first.clone().unwrap_or_default();
        assert!(
            first.contains("ports: 1 and ours 0 writes; from write 0: 0040=02, ours nothing"),
            "{first}"
        );
    }

    #[test]
    fn the_report_ends_with_json_for_tools() {
        let text = run(&Options { frames: 1, ..Options::default() }).text();
        let last = text.lines().last().unwrap_or_default();
        let json: serde_json::Value = serde_json::from_str(last).unwrap_or_default();
        assert_eq!(json["firmware"]["entries"][0]["entry"], "0010", "{last}");
    }

    #[test]
    fn a_known_dump_is_named_and_another_gives_its_hash() {
        let known = [Known { sha1: "da39a3ee5e6b4b0d3255bfef95601890afd80709", name: "nothing" }];
        assert_eq!(identify(b"", &known), Ok("nothing"));
        assert_eq!(identify(b"a", &known), Err("86f7e437faa5a7fce15d1ddcb9eaeaea377667b8".into()));
    }

    #[derive(Clone, Debug)]
    struct ThreadSwitchToy(Toy);

    impl Watched for ThreadSwitchToy {
        fn begin_frame(&mut self, input: u32) -> u64 {
            self.0.begin_frame(input)
        }
        fn end_frame(&mut self) {
            self.0.end_frame();
        }
        fn step(&mut self) -> bool {
            self.0.step()
        }
        fn cycles(&self) -> u64 {
            self.0.cycles()
        }
        fn frame_cycles(&self) -> u64 {
            self.0.frame_cycles()
        }
        fn pc(&self) -> u32 {
            self.0.pc()
        }
        fn sp(&self) -> u32 {
            self.0.sp()
        }
        fn in_firmware(&self, address: u32) -> bool {
            self.0.in_firmware(address)
        }
        fn entered(&self, from: u32) -> Option<Call> {
            self.0.entered(from)
        }
        fn returned(&self, _call: &Call) -> bool {
            !self.0.in_firmware(self.0.pc()) && !self.0.in_exception
        }
        fn registers(&self) -> Vec<Register> {
            self.0.registers()
        }
        fn take_registers(&mut self, from: &Self) {
            self.0.take_registers(&from.0);
        }
        fn memories(&self) -> Vec<Memory<'_>> {
            self.0.memories()
        }
        fn take_memory(&mut self, name: &str, from: &Self) {
            self.0.take_memory(name, &from.0);
        }
        fn note_reads(&mut self) {
            self.0.note_reads();
        }
        fn take_reads(&mut self) -> Vec<u32> {
            self.0.take_reads()
        }
        fn firmware_byte(&self, address: u32) -> u8 {
            self.0.firmware_byte(address)
        }
        fn use_ours(&mut self) {
            self.0.use_ours();
        }
    }

    #[test]
    fn custom_returned_handles_lower_stack_pointer_after_thread_switch() {
        let mut toy = ThreadSwitchToy(Toy { thread_switch: true, ..Toy::new() });
        let report = compare(&mut toy, &|_| 0, &Options { frames: 1, ..Options::default() });
        let entry = &report.entries[&0x10];
        assert!(entry.calls > 0, "expected at least one call");
        assert!(
            !entry.kinds.contains_key("long") && !entry.kinds.contains_key("return"),
            "call should return cleanly despite lower stack pointer: {}",
            report.text()
        );
        let first = entry.first.as_deref().unwrap_or_default();
        assert!(first.contains("A 02 ours 01"), "{first}");
    }
}
