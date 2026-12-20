use forge_state::{StateIo, Stateful};

use crate::{Bus, Sh3, cache::halfwords, sr};

const BASE: u32 = 0x0C00_0000;

/// 64 KiB of RAM at `BASE`, a status register at `0x1800_0000` that turns from 0 to 1 at a cycle,
/// and a byte port at `0x1000_0000` that counts its reads.
struct Board {
    ram: Vec<u8>,
    ready_at: u64,
    port: u8,
    written: Vec<(u32, u32)>,
}

impl Bus for Board {
    fn ram_base(&self) -> u32 {
        BASE
    }
    fn ram(&self) -> &[u8] {
        &self.ram
    }
    fn ram_mut(&mut self) -> &mut [u8] {
        &mut self.ram
    }
    fn read(&mut self, addr: u32, _size: u32, at: u64) -> u32 {
        match addr {
            0x1800_0000 => u32::from(at >= self.ready_at),
            0x1000_0000 => {
                self.port = self.port.wrapping_add(1);
                u32::from(self.port)
            }
            _ => 0,
        }
    }
    fn write(&mut self, addr: u32, _size: u32, val: u32, _at: u64) {
        self.written.push((addr, val));
    }
    fn is_rom(&self, _addr: u32) -> bool {
        false
    }
    fn stable_until(&self, addr: u32, at: u64) -> u64 {
        match addr {
            0x1800_0000 if at < self.ready_at => self.ready_at,
            0x1800_0000 => u64::MAX,
            _ => 0,
        }
    }
}

/// A CPU about to run `code` at `BASE`, its stack at the end of RAM, interrupts open at level 0.
fn board(code: &[u16]) -> (Sh3, Board) {
    let mut b = Board { ram: vec![0; 0x1_0000], ready_at: 0, port: 0, written: Vec::new() };
    for (d, w) in b.ram.as_chunks_mut::<2>().0.iter_mut().zip(code) {
        *d = w.to_be_bytes();
    }
    let mut c = Sh3::new();
    c.set_sr(sr::MD);
    c.pc = BASE;
    c.vbr = BASE + 0x8000;
    c.r[15] = BASE + 0x1_0000;
    (c, b)
}

/// `BRA` to itself, with a `NOP`: where programs stop.
const STOP: [u16; 2] = [0xAFFE, 0x0009];

fn run(code: &[u16], set: impl Fn(&mut Sh3)) -> (Sh3, Board) {
    let mut all = code.to_vec();
    all.extend(STOP);
    let (mut c, mut b) = board(&all);
    set(&mut c);
    c.run(&mut b, 20_000);
    assert_eq!(c.pc, BASE + code.len() as u32 * 2, "did not reach the end");
    (c, b)
}

#[test]
fn arithmetic_sets_registers_and_t() {
    // ADDC, SUBC, NEGC, ADDV, DT, CMP/STR
    let (c, _) = run(&[0x300E], |c| (c.r[0], c.t) = (u32::MAX, 1));
    assert_eq!((c.r[0], c.t), (u32::MAX, 1));
    let (c, _) = run(&[0x301A], |c| (c.r[0], c.r[1], c.t) = (5, 5, 1));
    assert_eq!((c.r[0], c.t), (u32::MAX, 1));
    let (c, _) = run(&[0x601A], |c| (c.r[1], c.t) = (0, 1));
    assert_eq!((c.r[0], c.t), (u32::MAX, 1));
    let (c, _) = run(&[0x301F], |c| (c.r[0], c.r[1]) = (0x7FFF_FFFF, 1));
    assert_eq!((c.r[0], c.t), (0x8000_0000, 1));
    let (c, _) = run(&[0x4010], |c| c.r[0] = 1);
    assert_eq!((c.r[0], c.t), (0, 1));
    let (c, _) = run(&[0x201C], |c| (c.r[0], c.r[1]) = (0x1122_3344, 0x0022_5566));
    assert_eq!(c.t, 1);
}

#[test]
fn dynamic_shifts_go_both_ways() {
    for (n, by, arithmetic, logical) in [
        (0x8000_00F1u32, 4u32, 0xF10, 0xF10),
        (0x8000_00F0, -4i32 as u32, 0xF800_000F, 0x0800_000F),
        (0x8000_0000, -32i32 as u32, u32::MAX, 0),
        (0x1234_5678, 0, 0x1234_5678, 0x1234_5678),
    ] {
        let (c, _) = run(&[0x401C, 0x421D], |c| (c.r[0], c.r[1], c.r[2]) = (n, by, n));
        assert_eq!((c.r[0], c.r[2]), (arithmetic, logical));
    }
}

#[test]
fn a_32_step_division_gives_the_quotient() {
    // DIV0U; 32 x (ROTCL R1, DIV1 R0,R2); ROTCL R1
    let mut code = vec![0x0019];
    for _ in 0..32 {
        code.extend([0x4124, 0x3204]);
    }
    code.push(0x4124);
    for (a, b) in [(1_000_003u32, 17u32), (u32::MAX, 1), (5, 9), (0xDEAD_BEEF, 0x1234)] {
        let (c, _) = run(&code, |c| (c.r[0], c.r[1], c.r[2]) = (b, a, 0));
        assert_eq!(c.r[1], a / b);
    }
}

#[test]
fn multiplies_and_accumulates() {
    let (c, _) = run(&[0x301D], |c| (c.r[0], c.r[1]) = (-3i32 as u32, 7));
    assert_eq!((c.mach, c.macl), (u32::MAX, -21i32 as u32));
    // MOV.L R1,@R2; MAC.L @R2+,@R2+ would need two words: store both first.
    let (c, _) = run(&[0x2212, 0x1201, 0x6323, 0x0028, 0x003F, 0x0009], |c| {
        (c.r[0], c.r[1], c.r[2]) = (BASE + 0x1004, 9, BASE + 0x1000);
    });
    // MAC.L @R3+,@R0+: R3 -> 9, R0 -> BASE + 0x1004 (its own address).
    let want = 9 * i64::from((BASE + 0x1004) as i32);
    assert_eq!(i64::from(c.mach) << 32 | i64::from(c.macl), want);
    assert_eq!((c.r[0], c.r[3]), (BASE + 0x1008, BASE + 0x1004));
}

#[test]
fn a_delay_slot_runs_before_its_branch_takes_effect_but_after_it_decides() {
    // CMP/EQ #0,R0; BT/S +2; CMP/EQ #1,R0 (clears T); MOV #1,R1; MOV #2,R2
    let (c, _) = run(&[0x8800, 0x8D01, 0x8801, 0xE101, 0xE202], |_| {});
    assert_eq!((c.r[1], c.r[2], c.t), (0, 2, 0));
    // JMP @R3 whose slot changes R3.
    let (c, _) = run(&[0x432B, 0x7304, 0xE101, 0xE202], |c| c.r[3] = BASE + 6);
    assert_eq!((c.r[1], c.r[2], c.r[3]), (0, 2, BASE + 10));
    // BSR, with PR read in the slot, and RTS whose slot loads PR.
    let (c, _) = run(&[0xB002, 0x012A, 0xA002, 0x0009, 0x000B, 0x422A], |c| c.r[2] = 0x1234);
    assert_eq!((c.r[1], c.pr), (BASE + 4, 0x1234));
}

#[test]
fn memory_is_big_endian_at_every_width_and_mode() {
    // MOV.L R0,@-R15; MOV.B @R15,R1; MOV.W @(2,R15),R0; MOV R0,R2; MOV.B @R15+,R3
    let (c, b) = run(&[0x2F06, 0x61F0, 0x85F1, 0x6203, 0x63F4], |c| c.r[0] = 0x8123_F567);
    assert_eq!(b.ram[0xFFFC..], [0x81, 0x23, 0xF5, 0x67]);
    assert_eq!(c.r[1], 0xFFFF_FF81);
    assert_eq!(c.r[2], 0xFFFF_F567);
    assert_eq!((c.r[3], c.r[15]), (0xFFFF_FF81, BASE + 0xFFFD));
}

#[test]
fn an_interrupt_switches_banks_and_returns() {
    let (mut c, mut b) = board(&STOP);
    // The handler at VBR + 0x600: MOV #5,R0; MOV.B R1,@R2 (clears IRR0); RTE; NOP
    for (i, w) in [0xE005u16, 0x2210, 0x002B, 0x0009].into_iter().enumerate() {
        b.ram[0x8600 + i * 2..][..2].copy_from_slice(&w.to_be_bytes());
    }
    c.r[0] = 77;
    (c.bank[1], c.bank[2]) = (0, 0xA400_0004);
    c.on.ipr[2] = 0x0B00;
    c.run(&mut b, 1_000);
    c.raise_irq(2);
    c.run(&mut b, 2_000);
    assert_eq!((c.r[0], c.bank[0], c.sr()), (77, 5, sr::MD));
    assert_eq!((c.on.intevt, c.on.intevt2, c.on.irr0), (0x280, 0x640, 0));
    assert_eq!(c.pc, BASE);
    // Masked at its own level.
    c.set_sr(sr::MD | 0xB0);
    c.raise_irq(2);
    c.run(&mut b, 3_000);
    assert_eq!(c.on.irr0, 4);
}

#[test]
fn code_that_is_written_over_runs_as_written() {
    // MOV.W R1,@R2 writes over the MOV #1,R0 after it.
    let (c, _) = run(&[0xE000, 0x2211, 0xE001], |c| (c.r[1], c.r[2]) = (0xE07B, BASE + 4));
    assert_eq!(c.r[0], 0x7B);
    // And when the branch after it has an instruction, or nothing, in its delay slot.
    for slot in [0x7301, 0x0009] {
        let code = [0xE000, 0x2211, 0xE001, 0xA000, slot];
        let (c, _) = run(&code, |c| (c.r[1], c.r[2], c.r[3]) = (0xE07B, BASE + 4, 0));
        assert_eq!((c.r[0], c.r[3]), (0x7B, u32::from(slot != 9)));
    }
    // From a delay slot: BRA +0; MOV.W R1,@R2; MOV #1,R0
    let (c, _) = run(&[0xA000, 0x2211, 0xE001], |c| (c.r[1], c.r[2]) = (0xE07B, BASE + 4));
    assert_eq!(c.r[0], 0x7B);
    // The same from an earlier block, once the target ran: a loop of two turns.
    // 0: MOV #1,R0; ADD R0,R4; MOV.W R1,@R2; DT R3; BF 0
    let (c, _) = run(&[0xE001, 0x340C, 0x2211, 0x4310, 0x8BFA], |c| {
        (c.r[1], c.r[2], c.r[3]) = (0xE010, BASE, 2);
    });
    assert_eq!(c.r[4], 0x11);
}

#[test]
fn data_beside_code_is_written_without_decoding_again() {
    // MOV.W R1,@R2 to the halfword after the program, over and over: DT R3; BF loop.
    let code = [0x2211, 0x4310, 0x8BFC, 0xAFFE, 0x0009];
    let (mut c, mut b) = board(&code);
    (c.r[1], c.r[2], c.r[3]) = (0x1234, BASE + 10, 50);
    c.run(&mut b, 50);
    let decoded = c.code.ops.len();
    c.run(&mut b, 1_000);
    assert_eq!(b.ram[10..12], [0x12, 0x34]);
    assert!(c.code.ops.len() >= decoded && c.code.ops.len() < 20);
    assert_eq!((halfwords(0x0E, 2), halfwords(0x04, 4), halfwords(0x01, 1)), (0x80, 0x0C, 1));
}

/// Loops, each with the registers it needs; run with and without the skip, they have to agree.
fn loops() -> Vec<(&'static str, Vec<u16>, [u32; 5])> {
    vec![
        // MOV.L @R1,R0; TST R0,R0; BT loop
        ("a poll of memory", vec![0x6012, 0x2008, 0x89FC], [0, BASE + 0x2000, 0, 0, 0]),
        // The same of the status register.
        ("a poll of a register", vec![0x6012, 0x2008, 0x89FC], [0, 0xB800_0000, 0, 0, 0]),
        ("a port that counts", vec![0x6010, 0x2008, 0x8BFC], [0, 0xB000_0000, 0, 0, 0]),
        // A call that stores to the stack: BSR f; NOP; TST R0,R0; BT loop; f: MOV.L R1,@-R15;
        // MOV.L @R2,R0; RTS; MOV.L @R15+,R1
        (
            "a call",
            vec![0xB002, 0x0009, 0x2008, 0x89FB, 0x2F16, 0x6022, 0x000B, 0x61F6],
            [0, 3, 0xB800_0000, 0, 0],
        ),
        // MOV.L @R1,R0; ADD #1,R0; MOV.L R0,@R1; MOV.L @R2,R0; TST R0,R0; BT loop
        (
            "an idle counter",
            vec![0x6012, 0x7001, 0x2102, 0x6022, 0x2008, 0x89F9],
            [0, BASE + 0x2000, 0xB800_0000, 0, 0],
        ),
        // DT R1; BF loop
        ("a delay", vec![0x4110, 0x8BFD], [0, 3_000, 0, 0, 0]),
    ]
}

#[test]
fn skipping_a_waiting_loop_changes_nothing() {
    for (name, code, regs) in loops() {
        let make = |skip: bool| {
            let mut all = code.clone();
            all.extend(STOP);
            let (mut c, mut b) = board(&all);
            c.r[..5].copy_from_slice(&regs);
            c.set_idle_skip(skip);
            b.ready_at = 41_234;
            // A timer whose handler counts in RAM and lets the loop of "a poll of memory" end.
            let handler = [0x6012u16, 0x7001, 0x2102, 0x2321, 0x002B, 0x0009];
            for (i, w) in handler.into_iter().enumerate() {
                b.ram[0x8600 + i * 2..][..2].copy_from_slice(&w.to_be_bytes());
            }
            (c.bank[1], c.bank[2], c.bank[3]) = (BASE + 0x2000, 0x20, 0xFFFF_FE9C);
            c.on.ipr[0] = 0xF000;
            (c.on.tmu[0].tcor, c.on.tmu[0].tcnt, c.on.tmu[0].tcr) = (777, 777, 0x20);
            c.on.tmu[0].on = true;
            (c, b)
        };
        let ((mut c, mut b), (mut d, mut e)) = (make(true), make(false));
        for until in (0..60_000).step_by(1_777) {
            c.run(&mut b, until);
            d.run(&mut e, until);
            assert_eq!(c.cycles(), d.cycles(), "{name} to {until}");
            assert_eq!((c.r, c.pc, c.sr()), (d.r, d.pc, d.sr()), "{name} to {until}");
            assert!(b.ram == e.ram, "{name} to {until}");
        }
    }
}

/// A small generator of numbers for the random tests.
fn numbers(mut seed: u32) -> impl FnMut(u32) -> u32 {
    move |below| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 12) % below
    }
}

#[test]
fn joined_instructions_do_what_they_do_one_by_one() {
    // Kinds of instruction: the bits that are fixed, and whether it may be in a delay slot.
    const KINDS: [u16; 40] = [
        0x300C, 0x3008, 0x300E, 0x300A, 0x600B, 0x600A, 0x2009, 0x200B, 0x200A, 0x6003, 0x2008,
        0x3000, 0x3002, 0x3003, 0x3006, 0x3007, 0x3004, 0x4010, 0x0029, 0x4000, 0x4001, 0x4005,
        0x4024, 0x400C, 0x400D, 0x200E, 0x001A, 0x300D, 0x000A, 0x0009, 0x0009, 0x0008, 0x0018,
        0xE000, 0x7000, 0x8800, 0xC800, 0x2002, 0x6002, 0x6006,
    ];
    let mut random = numbers(7);
    for round in 0..400 {
        let len = 60;
        let mut code: Vec<u16> = Vec::new();
        for i in 0..len {
            let k = KINDS[random(KINDS.len() as u32) as usize];
            // R8 and R9 point to RAM and are only changed by the loads that step them.
            let (n, m) = (random(8) as u16, random(8) as u16);
            let word = match k {
                0x0008 | 0x0018 | 0x0009 => k,
                0xE000 | 0x7000 => k | n << 8 | random(256) as u16,
                0x8800 | 0xC800 => k | random(16) as u16,
                0x4010 | 0x0029 | 0x4000 | 0x4001 | 0x4005 | 0x4024 | 0x001A | 0x000A => k | n << 8,
                0x2002 => k | 8 << 8 | m << 4,
                0x6002 => k | n << 8 | 8 << 4,
                0x6006 => k | n << 8 | 9 << 4,
                _ => k | n << 8 | m << 4,
            };
            // Now and then a branch on ahead: BT, BF, BT/S, BF/S, BRA; never in a delay slot.
            let slot = i > 0 && is_delayed_word(code[i - 1]);
            if !slot && i < len - 12 && random(4) == 0 {
                let to = random(8) as u16;
                code.push([0x8900, 0x8B00, 0x8D00, 0x8F00, 0xA000][random(5) as usize] | to);
            } else {
                code.push(word);
            }
        }
        code.extend(STOP);
        let make = || {
            let (mut c, b) = board(&code);
            let mut random = numbers(round);
            for r in &mut c.r[..8] {
                *r = [random(5), random(1 << 20) << 12, random(64)][random(3) as usize];
            }
            (c.r[8], c.r[9]) = (BASE + 0x1000, BASE + 0x1000);
            set_bus(&mut c);
            (c, b)
        };
        let ((mut c, mut b), (mut d, mut e)) = (make(), make());
        for until in (0..4_000).step_by(170) {
            c.run(&mut b, until);
            let mut lines = 0;
            d.run_traced(&mut e, until, &mut |_| lines += 1);
            assert_eq!(
                (c.r, c.pc, c.sr(), c.macl, c.mach, c.cycles()),
                (d.r, d.pc, d.sr(), d.macl, d.mach, d.cycles()),
                "round {round} to {until}"
            );
            assert!(b.ram == e.ram);
        }
    }
}

fn is_delayed_word(w: u16) -> bool {
    matches!(w >> 8, 0x8D | 0x8F | 0xA0..=0xAF)
}

#[test]
fn a_timer_counts_down_reloads_and_flags() {
    let (mut c, mut b) = board(&STOP);
    c.on_write(&mut b, 0xFFFF_FE94, 4, 99, 0);
    c.on_write(&mut b, 0xFFFF_FE98, 4, 99, 0);
    c.on_write(&mut b, 0xFFFF_FE92, 1, 1, 0);
    let count = 4 * c.on.pclk;
    assert_eq!(c.on_read(&mut b, 0xFFFF_FE98, 4, 10 * count), 89);
    assert_eq!(c.on_read(&mut b, 0xFFFF_FE9C, 2, 99 * count), 0);
    assert_eq!(c.on_read(&mut b, 0xFFFF_FE9C, 2, 100 * count), 0x100);
    assert_eq!(c.on_read(&mut b, 0xFFFF_FE98, 4, 150 * count), 49);
}

#[test]
fn a_dma_channel_moves_bytes_from_a_port_and_flags_its_end() {
    let (mut c, mut b) = board(&STOP);
    c.on_write(&mut b, 0xA400_0060, 2, 1, 0);
    c.on_write(&mut b, 0xA400_0020, 4, 0xB000_0000, 0);
    c.on_write(&mut b, 0xA400_0024, 4, BASE + 0x100, 0);
    c.on_write(&mut b, 0xA400_0028, 4, 5, 0);
    c.on_write(&mut b, 0xA400_002C, 4, 0x4421, 0);
    assert_eq!(b.ram[0x100..0x106], [1, 2, 3, 4, 5, 0]);
    assert_eq!(c.on_read(&mut b, 0xA400_002C, 4, 1) & 2, 0);
    assert_eq!(c.on_read(&mut b, 0xA400_002C, 4, 1_000) & 2, 2);
    assert_eq!(c.on_read(&mut b, 0xA400_0028, 4, 1_000), 0);
}

/// Sets the bus as the CV1000's games do: 51.2 MHz, SDRAM with a CAS latency of 2 in area 3.
fn set_bus(c: &mut Sh3) {
    for (at, v) in
        [(0x100, 0x0112u16), (0xE6, 0xFDD7), (0xE8, 0x543C), (0xE2, 0x39F0), (0xE4, 0x9551)]
    {
        c.on.high[at..at + 2].copy_from_slice(&v.to_be_bytes());
    }
    c.cache.ccr = 1;
    c.refresh();
}

#[test]
fn bus_accesses_take_what_the_bus_state_controller_is_set_to() {
    let (mut c, _) = board(&STOP);
    set_bus(&mut c);
    c.set_boot_width(2);
    // Area 0: 16 bits wide, 2 + 10 bus cycles an access, 2 CPU cycles each.
    assert_eq!(c.cache.uncached(0xA000_0000, 4), 48);
    // Area 4: 8 bits, 3 waits. Area 6: 32 bits, 10 waits.
    assert_eq!(c.cache.uncached(0xB000_0000, 1), 10);
    assert_eq!(c.cache.uncached(0xB800_0010, 4), 24);
    // SDRAM: a row-to-column delay of 2, a CAS latency of 2, four longwords.
    assert_eq!(c.cache.timing.fill[3], 16);
    // DMA from area 4 to SDRAM: 5 for the read, 1 idle, 3 for the write.
    assert_eq!(c.cache.dma_unit(0xB000_0000, 0x0C00_0000, 1), 18);
}

#[test]
fn the_cache_misses_once_a_line_and_writes_back_what_it_replaces() {
    let (mut c, _) = board(&STOP);
    set_bus(&mut c);
    let t = c.cache.timing;
    let [fill, rest, back, rest_write] =
        [t.fill[3], t.rest[3], t.back[3], t.rest_write[3]].map(u64::from);
    assert_eq!(c.cache.access(0x0C00_0000, 4, true, 1_000), fill);
    assert_eq!(c.cache.access(0x0C00_000C, 4, false, 2_000), 0);
    // Four more lines of the same set push the first out, written back after its fill.
    for way in 1..5 {
        let at = 2_000 + u64::from(way) * 1_000;
        assert_eq!(c.cache.access(0x0C00_0000 + way * 0x1000, 4, false, at), fill);
    }
    assert_eq!(c.cache.bus_free, 6_000 + fill + rest + back + rest_write);
    // The next miss waits for that.
    let at = 6_000 + fill;
    assert_eq!(c.cache.access(0x0C00_5000, 4, false, at), rest + back + rest_write + fill);
    assert_eq!(c.cache.access(0x0C00_2000, 4, false, 9_000), 0);
    // Uncached reads take the bus each time, and writes only keep it busy.
    assert_eq!(c.cache.access(0xAC00_0000, 4, false, 10_000), u64::from(t.single[3]));
    assert_eq!(c.cache.access(0xAC00_0000, 4, true, 11_000), 0);
    assert!(c.cache.bus_free > 11_000);
}

#[test]
fn a_loaded_register_and_a_product_are_waited_for() {
    // The cycles of a program in which everything is in the cache: its second run.
    let cycles = |code: &[u16]| {
        // MOV #2,R9 is done by the test; loop: code; DT R9; BF loop
        let mut all = code.to_vec();
        all.extend([0x4910, 0x8B00 | (0x100 - code.len() as u16 - 3)]);
        let (mut c, mut b) = board(&all);
        set_bus(&mut c);
        (c.r[1], c.r[9]) = (BASE + 0x1000, 1 << 30);
        c.set_idle_skip(false);
        for _ in 0..4 {
            c.run(&mut b, c.cycles() + 1);
        }
        let start = c.cycles();
        c.run(&mut b, start + 1);
        c.cycles() - start - 4 // DT and the taken BF
    };
    // MOV.L @R1,R0; ADD R0,R2 waits a cycle; with a NOP between it does not.
    assert_eq!(cycles(&[0x6012, 0x320C]), 3);
    assert_eq!(cycles(&[0x6012, 0x0009, 0x320C]), 3);
    assert_eq!(cycles(&[0x6012, 0x332C]), 2);
    // MULU.W R0,R2; STS MACL,R3: the product takes 3 cycles.
    assert_eq!(cycles(&[0x220E, 0x031A]), 4);
    assert_eq!(cycles(&[0x220E, 0x0009, 0x0009, 0x031A]), 4);
}

#[test]
fn a_loaded_state_goes_on_as_the_saved_one() {
    let (name, code, regs) = loops().remove(3);
    let mut all = code;
    all.extend(STOP);
    let (mut c, mut b) = board(&all);
    c.r[..5].copy_from_slice(&regs);
    b.ready_at = 9_000;
    c.run(&mut b, 5_000);
    let mut io = StateIo::save();
    c.state(&mut io);
    let bytes = io.into_bytes();
    let mut d = Sh3::new();
    let mut io = StateIo::load(bytes);
    d.state(&mut io);
    assert!(io.failed().is_none(), "{:?}", io.failed());
    let mut e =
        Board { ram: b.ram.clone(), ready_at: b.ready_at, port: b.port, written: Vec::new() };
    c.run(&mut b, 12_000);
    d.run(&mut e, 12_000);
    assert_eq!((c.r, c.pc, c.cycles()), (d.r, d.pc, d.cycles()), "{name}");
}

#[test]
fn the_savestate_layout_is_the_one_recorded() {
    let mut io = StateIo::probe();
    Sh3::new().state(&mut io);
    assert_eq!(io.shape_hash(), 7_832_653_751_567_542_577);
}
