//! A skipped idle loop has to leave the CPU and memory as running it does: each test runs the
//! same program on a bus that declares its RAM plain and on one that does not, and compares.

use super::*;

const RAM: usize = 0x1_0000;

struct TestBus {
    ram: Vec<u8>,
    irl: u8,
    plain: bool,
}

impl TestBus {
    fn new(plain: bool) -> Self {
        Self { ram: vec![0; RAM], irl: 0, plain }
    }

    fn put_u16(&mut self, addr: u32, val: u16) {
        self.ram[addr as usize..addr as usize + 2].copy_from_slice(&val.to_be_bytes());
    }

    fn put_u32(&mut self, addr: u32, val: u32) {
        self.ram[addr as usize..addr as usize + 4].copy_from_slice(&val.to_be_bytes());
    }

    fn load(&mut self, base: u32, ops: &[u16]) {
        for (i, &op) in ops.iter().enumerate() {
            self.put_u16(base + 2 * i as u32, op);
        }
    }
}

impl Bus for TestBus {
    fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
        self.ram[addr as usize % RAM]
    }

    fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
        self.ram[addr as usize % RAM] = val;
    }

    fn irq_level(&self) -> u8 {
        self.irl
    }

    fn ack_irq(&mut self, _level: u8, _vector: u8, _at: u64) {
        self.irl = 0;
    }

    fn plain(&self, addr: u32) -> Plain {
        if self.plain && (addr as usize) < RAM { Plain::ReadWrite } else { Plain::No }
    }
}

/// `BT`/`BF`/`BT/S`/`BF/S` (`base` 0x89, 0x8B, 0x8D, 0x8F) at `from` to `to`.
fn bcond(base: u16, from: u32, to: u32) -> u16 {
    let disp = (to as i32 - (from as i32 + 4)) / 2;
    assert!((-128..128).contains(&disp));
    (base << 8) | (disp as u16 & 0xFF)
}

/// `BRA` at `from` to `to`.
fn bra(from: u32, to: u32) -> u16 {
    let disp = (to as i32 - (from as i32 + 4)) / 2;
    0xA000 | (disp as u16 & 0x0FFF)
}

/// `MOV.L @(disp,PC),Rn` at `from` for the literal at `lit`.
fn movl_pc(n: u16, from: u32, lit: u32) -> u16 {
    let disp = (lit - ((from + 4) & !3)) / 4;
    assert!(disp < 256 && lit.is_multiple_of(4));
    0xD000 | (n << 8) | disp as u16
}

/// A level-4 interrupt handler at 0x0300 that writes `val` (`size` bytes) to `addr`.
fn handler(bus: &mut TestBus, addr: u32, size: u8, val: u8) {
    bus.put_u32(0x4000 + 66 * 4, 0x0300);
    let store = match size {
        1 => 0x2650,
        2 => 0x2651,
        _ => 0x2652,
    };
    bus.load(0x0300, &[0xE500 | u16::from(val), movl_pc(6, 0x0302, 0x030C), store, 0x002B, 0x0009]);
    bus.put_u32(0x030C, addr);
}

/// Runs `program` on both buses with interrupts at `irq_every` cycles, in runs of the lengths
/// given, and compares after each. Gives whether the plain side kept a proof.
fn same(program: impl Fn(&mut TestBus, &mut Sh2), runs: &[u64], irq_every: u64) -> bool {
    same_for(program, runs, irq_every, 400) > 0
}

/// The same for `count` runs; gives the cycles skipped.
fn same_for(
    program: impl Fn(&mut TestBus, &mut Sh2),
    runs: &[u64],
    irq_every: u64,
    count: usize,
) -> u64 {
    let mut sides = [(TestBus::new(true), Sh2::new()), (TestBus::new(false), Sh2::new())];
    for (bus, cpu) in &mut sides {
        bus.put_u32(0, 0x0100);
        bus.put_u32(4, 0xF000);
        cpu.reset(bus);
        cpu.sr = 0;
        cpu.vbr = 0x4000;
        program(bus, cpu);
    }
    let mut skipped = 0;
    let mut until = 0;
    let mut next_irq = irq_every;
    for (i, &len) in runs.iter().cycle().take(count).enumerate() {
        until += len;
        for (bus, cpu) in &mut sides {
            if until >= next_irq {
                bus.irl = 4;
            }
            cpu.run(bus, until);
        }
        if until >= next_irq {
            next_irq += irq_every;
        }
        skipped = sides[0].1.spin.skipped;
        let [(a_bus, a), (b_bus, b)] = &mut sides;
        assert_eq!(saved(a), saved(b), "CPU after run {i}");
        assert_eq!(a.cycles(), b.cycles(), "cycles after run {i}");
        assert!(a_bus.ram == b_bus.ram, "memory after run {i}");
    }
    skipped
}

/// What a savestate keeps of `cpu`.
fn saved(cpu: &mut Sh2) -> Vec<u8> {
    use forge_state::{StateIo, Stateful};
    let mut io = StateIo::save();
    cpu.state(&mut io);
    io.into_bytes()
}

/// Psikyo's loop: count in memory, then poll a flag that the interrupt sets.
fn counter_loop(bus: &mut TestBus, cpu: &mut Sh2) {
    bus.load(
        0x0100,
        &[
            0x61D2, // MOV.L @R13,R1
            0x7101, // ADD #1,R1
            0x2D12, // MOV.L R1,@R13
            movl_pc(3, 0x0106, 0x0118),
            0x6032, // MOV.L @R3,R0
            0x2008, // TST R0,R0
            bcond(0x89, 0x010C, 0x0100),
            0xE000, // MOV #0,R0
            0x2302, // MOV.L R0,@R3
            0x7401, // ADD #1,R4
            bra(0x0114, 0x0100),
            0x0009,
        ],
    );
    bus.put_u32(0x0118, 0x2100);
    handler(bus, 0x2100, 4, 1);
    cpu.r[13] = 0x2000;
}

#[test]
fn counter_loop_is_skipped_exactly() {
    assert!(same(counter_loop, &[1000, 3333, 17, 9000, 50_001], 12_000));
    assert!(same(counter_loop, &[100_000], 7_919));
}

/// SKNS's loop: poll a word, the branch back with a delay slot.
fn poll_loop(bus: &mut TestBus, _cpu: &mut Sh2) {
    bus.load(
        0x0100,
        &[
            movl_pc(0, 0x0100, 0x011C),
            0x6101, // MOV.W @R0,R1
            0x4115, // CMP/PL R1
            bcond(0x89, 0x0106, 0x0110),
            bra(0x0108, 0x0100),
            0x0009,
            0x0009,
            0x0009,
            0xE100, // 0x0110: MOV #0,R1
            0x2011, // MOV.W R1,@R0
            0x7401, // ADD #1,R4
            bra(0x0116, 0x0100),
            0x0009,
        ],
    );
    bus.put_u32(0x011C, 0x2100);
    handler(bus, 0x2100, 2, 1);
}

#[test]
fn poll_loop_is_skipped_exactly() {
    assert!(same(poll_loop, &[1000, 3333, 17, 9000, 50_001], 12_000));
}

/// CPS-3's loop: four tasks, each looked at with interrupts masked, then unmasked to level 1;
/// after the last, a counter and a call.
fn task_loop(bus: &mut TestBus, cpu: &mut Sh2) {
    let head = 0x0100;
    let mut ops = vec![
        0x0002, // STC SR,R0
        0xCBF0, // OR #0xF0,R0
        0x400E, // LDC R0,SR
        0x60B3, // MOV R11,R0
        0x4008, // SHLL2 R0
        0x308C, // ADD R8,R0
        0x6202, // MOV.L @R0,R2
        0x2228, // TST R2,R2
    ];
    let work = 0x0180;
    ops.push(bcond(0x8B, head + 2 * ops.len() as u32, work));
    ops.extend([
        0x0002, // STC SR,R0
        0x2099, // AND R9,R0
        0xCB10, // OR #0x10,R0
        0x400E, // LDC R0,SR
        0x7B01, // ADD #1,R11
        0x60B3, // MOV R11,R0
        0x8804, // CMP/EQ #4,R0
    ]);
    ops.push(bcond(0x8B, head + 2 * ops.len() as u32, head));
    ops.extend([
        0xEB00, // MOV #0,R11
        0x63C2, // MOV.L @R12,R3
        0x7301, // ADD #1,R3
        0x2C32, // MOV.L R3,@R12
    ]);
    ops.push(movl_pc(2, head + 2 * ops.len() as u32, 0x0170));
    ops.extend([0x420B, 0x0009]); // JSR @R2; NOP
    ops.push(bra(head + 2 * ops.len() as u32, head));
    ops.push(0x0009);
    bus.load(head, &ops);
    bus.put_u32(0x0170, 0x0200);
    // The call: push and pop R14 and PR, return.
    bus.load(0x0200, &[0x4F22, 0x2FE6, 0x6EF6, 0x4F26, 0x000B, 0x0009]);
    // The work: clear the task's flag, count, go on with the next task.
    bus.load(work, &[0xE200, 0x2022, 0x7401, bra(work + 6, head + 18), 0x0009]);
    handler(bus, 0x2008, 4, 1);
    cpu.r[8] = 0x2000;
    cpu.r[9] = 0xFFFF_FF0F;
    cpu.r[12] = 0x2400;
    cpu.r[15] = 0xF000;
}

#[test]
fn task_loop_is_skipped_exactly() {
    assert!(same(task_loop, &[1000, 3333, 17, 9000, 50_001], 12_000));
}

/// A loop that counts up to a limit: skipped up to the turn before the comparison changes.
fn bounded_loop(bus: &mut TestBus, cpu: &mut Sh2) {
    bus.load(
        0x0100,
        &[
            0x61D2, // MOV.L @R13,R1
            0x7101, // ADD #1,R1
            0x2D12, // MOV.L R1,@R13
            0x3170, // CMP/EQ R7,R1
            bcond(0x8B, 0x0108, 0x0100),
            0xE100, // MOV #0,R1
            0x2D12, // MOV.L R1,@R13
            bra(0x010E, 0x0100),
            0x0009,
        ],
    );
    cpu.r[13] = 0x2000;
    cpu.r[7] = 5000;
}

#[test]
fn a_counter_compared_with_a_limit_is_skipped_up_to_it() {
    assert!(same(bounded_loop, &[1000, 3333, 17, 9000, 50_001], 1 << 40));
    assert!(same(bounded_loop, &[7, 13, 100_003], 1 << 40));
}

/// A loop that tests a bit of its counter must run as it is, and come out the same.
fn bit_loop(bus: &mut TestBus, cpu: &mut Sh2) {
    bus.load(
        0x0100,
        &[
            0x60D2, // MOV.L @R13,R0
            0x7001, // ADD #1,R0
            0x2D02, // MOV.L R0,@R13
            0xC880, // TST #0x80,R0
            bcond(0x89, 0x0108, 0x0100),
            0x7401, // ADD #1,R4
            bra(0x010C, 0x0100),
            0x0009,
        ],
    );
    cpu.r[13] = 0x2000;
}

#[test]
fn a_counter_tested_bit_by_bit_is_not_skipped() {
    assert!(!same(bit_loop, &[1000, 3333, 17, 9000, 50_001], 1 << 40));
}

/// Random loops over three cells, a flag that the interrupt sets, the stack and `SR`: whatever
/// is skipped has to come out as it runs.
#[test]
fn random_loops_come_out_the_same() {
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 32) as u32 % n
    };
    let (mut skipping, mut total) = (0, 0);
    for _ in 0..400 {
        let mut ops = Vec::new();
        for _ in 0..1 + next(8) {
            let n = next(8) as u16;
            let m = next(8) as u16;
            let ptr = 8 + next(3) as u16;
            ops.push(match next(27) {
                0 => 0x6002 | (n << 8) | (ptr << 4),
                1 => 0x6001 | (n << 8) | (ptr << 4),
                2 => 0x6000 | (n << 8) | (ptr << 4),
                3 => 0x2002 | (ptr << 8) | (m << 4),
                4 => 0x2001 | (ptr << 8) | (m << 4),
                5 => 0x2000 | (ptr << 8) | (m << 4),
                6 => 0x7000 | (n << 8) | [0x00, 0x01, 0x02, 0xFF][next(4) as usize],
                7 => 0x6003 | (n << 8) | (m << 4),
                8 => 0x300C | (n << 8) | (m << 4),
                9 => 0x2008 | (n << 8) | (m << 4),
                10 => 0x3000 | (n << 8) | (m << 4),
                11 => 0x4015 | (n << 8),
                12 => 0xE000 | (n << 8) | next(4) as u16,
                13 => 0xC901,
                14 => 0x4010 | (n << 8),
                15 => 0x0002,
                16 => 0x400E,
                17 => [0x2F16, 0x61F6][next(2) as usize],
                18 => 0x4000 | (n << 8),
                19 => 0x0029 | (n << 8),
                20 => 0x4024 | (n << 8),
                21 => 0x3002 | (n << 8) | (m << 4),
                22 => 0x3003 | (n << 8) | (m << 4),
                23 => 0x3006 | (n << 8) | (m << 4),
                24 => 0x3007 | (n << 8) | (m << 4),
                25 => 0x4011 | (n << 8),
                _ => 0x8800 | next(3) as u16,
            });
        }
        let at = 0x0100 + 2 * ops.len() as u32;
        let back = next(5);
        match back {
            0 => ops.push(bcond(0x89, at, 0x0100)),
            1 => ops.push(bcond(0x8B, at, 0x0100)),
            2 => ops.extend([bcond(0x8D, at, 0x0100), 0x0009]),
            3 => ops.extend([bcond(0x8F, at, 0x0100), 0x7001]),
            _ => ops.extend([bra(at, 0x0100), 0x0009]),
        }
        let exit = 0x0100 + 2 * ops.len() as u32;
        ops.extend([0xE000, 0x2A02, 0x7401, bra(exit + 6, 0x0100), 0x0009]);
        let program = |bus: &mut TestBus, cpu: &mut Sh2| {
            bus.load(0x0100, &ops);
            handler(bus, 0x2100, 4, 1);
            cpu.r[8] = 0x2000;
            cpu.r[9] = 0x2004;
            cpu.r[10] = 0x2100;
        };
        let skipped = same_for(program, &[700, 1333, 17, 2900, 5001], 4_000, 40);
        total += 1;
        skipping += usize::from(skipped > 0);
    }
    assert!(skipping * 10 > total, "{skipping} of {total} loops were skipped");
}
