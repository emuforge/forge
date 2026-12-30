//! Comprehensive unit tests for [`crate::Sh4`].

use forge_state::{StateIo, Stateful};

use crate::{
    Bus, Sh4,
    cache::ccr,
    exc, fpscr,
    mmu::mmucr,
    onchip::{DMAC_DE, DMAC_IE, DMAC_TE, DMAOR_DDT, DMAOR_DME, TMU_UNF, TMU_UNIE},
    sr,
};

/// Simple flat-RAM test bus with Store Queue burst, DMAC, SCIF, and IRL recording.
struct TestBus {
    ram_base: u32,
    ram: Vec<u8>,
    irl: u8,
    sq_bursts: Vec<(u32, [u8; 32])>,
    dmac_triggers: Vec<usize>,
    scif_tx_bytes: Vec<u8>,
    trap_hits: Vec<u8>,
    intercept_traps: bool,
    mmio_poll_val: u32,
    mmio_stable_until: u64,
}

impl TestBus {
    fn new(ram_base: u32, size: usize) -> Self {
        Self {
            ram_base,
            ram: vec![0; size],
            irl: 15,
            sq_bursts: Vec::new(),
            dmac_triggers: Vec::new(),
            scif_tx_bytes: Vec::new(),
            trap_hits: Vec::new(),
            intercept_traps: false,
            mmio_poll_val: 0,
            mmio_stable_until: 0,
        }
    }

    fn load_program(&mut self, addr: u32, insns: &[u16]) {
        let mut a = addr & 0x1FFF_FFFF;
        for &op in insns {
            self.write_u16(a, op, 0);
            a = a.wrapping_add(2);
        }
    }

    fn read_ram_u32(&self, addr: u32) -> u32 {
        let off = ((addr & 0x1FFF_FFFF).wrapping_sub(self.ram_base)) as usize;
        u32::from_le_bytes(self.ram[off..off + 4].try_into().unwrap())
    }

    fn write_ram_u32(&mut self, addr: u32, val: u32) {
        let off = ((addr & 0x1FFF_FFFF).wrapping_sub(self.ram_base)) as usize;
        self.ram[off..off + 4].copy_from_slice(&val.to_le_bytes());
    }
}

impl Bus for TestBus {
    fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(self.ram_base) as usize;
        self.ram.get(off).copied().unwrap_or(0)
    }

    fn read_u16(&mut self, addr: u32, _at: u64) -> u16 {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(self.ram_base) as usize;
        self.ram.get(off..off + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
    }

    fn read_u32(&mut self, addr: u32, _at: u64) -> u32 {
        let p = addr & 0x1FFF_FFFF;
        if p == 0x005F_6900 {
            return self.mmio_poll_val;
        }
        let off = p.wrapping_sub(self.ram_base) as usize;
        self.ram.get(off..off + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(self.ram_base) as usize;
        if let Some(slot) = self.ram.get_mut(off) {
            *slot = val;
        }
    }

    fn write_u16(&mut self, addr: u32, val: u16, _at: u64) {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(self.ram_base) as usize;
        if let Some(s) = self.ram.get_mut(off..off + 2) {
            s.copy_from_slice(&val.to_le_bytes());
        }
    }

    fn write_u32(&mut self, addr: u32, val: u32, _at: u64) {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(self.ram_base) as usize;
        if let Some(s) = self.ram.get_mut(off..off + 4) {
            s.copy_from_slice(&val.to_le_bytes());
        }
    }

    fn ram_base(&self) -> u32 {
        self.ram_base
    }

    fn ram(&self) -> &[u8] {
        &self.ram
    }

    fn ram_mut(&mut self) -> &mut [u8] {
        &mut self.ram
    }

    fn store_queue_burst(&mut self, addr: u32, data: &[u8; 32], at: u64) {
        self.sq_bursts.push((addr, *data));
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(self.ram_base) as usize;
        if off + 32 <= self.ram.len() {
            self.ram[off..off + 32].copy_from_slice(data);
        } else {
            let _ = at;
        }
    }

    fn irl_level(&self) -> u8 {
        self.irl
    }

    fn stable_until(&self, addr: u32, _at: u64) -> u64 {
        if (addr & 0x1FFF_FFFF) == 0x005F_6900 { self.mmio_stable_until } else { 0 }
    }

    fn has_pc_hooks(&self) -> bool {
        false
    }

    fn on_trap(&mut self, imm: u8, _cpu: &mut Sh4) -> bool {
        self.trap_hits.push(imm);
        self.intercept_traps
    }

    fn on_dmac_trigger(&mut self, ch: usize, _cpu: &mut Sh4, _at: u64) {
        self.dmac_triggers.push(ch);
    }

    fn scif_tx(&mut self, byte: u8) {
        self.scif_tx_bytes.push(byte);
    }
}

#[test]
fn reset_and_bank_swap() {
    let mut cpu = Sh4::new();
    assert_eq!(cpu.pc, 0xA000_0000);
    assert_eq!(cpu.sr, sr::RESET_VALUE);
    assert_eq!(cpu.fpscr, fpscr::RESET_VALUE);

    cpu.r[0] = 0x1111_2222;
    cpu.r_bank[0] = 0xAAAA_BBBB;
    // Clear RB while staying in MD=1 -> banks swap.
    cpu.set_sr(cpu.sr & !sr::RB);
    assert_eq!(cpu.r[0], 0xAAAA_BBBB);
    assert_eq!(cpu.r_bank[0], 0x1111_2222);

    // Set RB=1, MD=0 (user mode) -> bank 0 stays active.
    cpu.set_sr((cpu.sr | sr::RB) & !sr::MD);
    assert_eq!(cpu.r[0], 0xAAAA_BBBB);

    // Toggle FPSCR.FR -> FR and XF swap.
    cpu.fr[0] = 0x3F80_0000;
    cpu.xf[0] = 0x4000_0000;
    cpu.set_fpscr(cpu.fpscr | fpscr::FR);
    assert_eq!(cpu.fr[0], 0x4000_0000);
    assert_eq!(cpu.xf[0], 0x3F80_0000);
}

#[test]
fn integer_alu_shifts_and_tas() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.r[1] = 0x8000_0010;
    cpu.r[2] = (-4i32) as u32;
    cpu.r[3] = 0x8C00_0100;

    // SHAD R2, R1 (arithmetic right shift by 4 -> 0xF800_0001)
    // SHLD R2, R4 (R4 = 0x8000_0010 -> logical right shift by 4 -> 0x0800_0001)
    // TAS.B @R3 (0 -> T=1, mem becomes 0x80)
    // MOVT R5 (R5 = 1)
    // TAS.B @R3 (0x80 -> T=0, mem stays 0x80)
    // MOVT R6 (R6 = 0)
    cpu.r[4] = 0x8000_0010;
    bus.load_program(
        0x0C00_0000,
        &[
            0x412C, // SHAD R2, R1
            0x442D, // SHLD R2, R4
            0x431B, // TAS.B @R3
            0x0529, // MOVT R5
            0x431B, // TAS.B @R3
            0x0629, // MOVT R6
        ],
    );

    for _ in 0..6 {
        cpu.step(&mut bus);
    }

    assert_eq!(cpu.r[1], 0xF800_0001);
    assert_eq!(cpu.r[4], 0x0800_0001);
    assert_eq!(cpu.r[5], 1);
    assert_eq!(cpu.r[6], 0);
    assert_eq!(bus.read_u8(0x0C00_0100, 0), 0x80);
}

#[test]
fn multiply_mac_and_saturation() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.r[1] = 0x8C00_0200;
    cpu.r[2] = 0x8C00_0210;
    bus.write_ram_u32(0x0C00_0200, 0x7FFF_FFFF);
    bus.write_ram_u32(0x0C00_0210, 0x7FFF_FFFF);
    bus.write_ram_u32(0x0C00_0204, 100);
    bus.write_ram_u32(0x0C00_0214, (-50i32) as u32);

    bus.load_program(
        0x0C00_0000,
        &[
            0x0028, // CLRMAC
            0x0058, // SETS (enable saturation)
            0x012F, // MAC.L @R2+, @R1+ -> saturates 48-bit positive
            0x0048, // CLRS
            0x0028, // CLRMAC
            0x012F, // MAC.L @R2+, @R1+ -> 100 * -50 = -5000
        ],
    );

    // Step first 3 instructions to check 48-bit saturation.
    for _ in 0..3 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.mach, 0x0000_7FFF);
    assert_eq!(cpu.macl, 0xFFFF_FFFF);

    // Step remaining 3 instructions for signed 64-bit MAC.L.
    for _ in 0..3 {
        cpu.step(&mut bus);
    }
    let mac = ((u64::from(cpu.mach) << 32) | u64::from(cpu.macl)) as i64;
    assert_eq!(mac, -5000);
}

#[test]
fn divide_step_unsigned_32_by_16() {
    // Standard Hitachi SH-4 32-bit / 16-bit unsigned division: 100_000 / 300 = 333 rem 100.
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.r[0] = 100_000; // Dividend
    cpu.r[1] = 300 << 16; // Divisor in upper 16 bits

    let mut prog = vec![0x0019u16]; // DIV0U
    prog.extend(core::iter::repeat_n(0x3014, 16)); // 16x DIV1 R1, R0
    prog.push(0x4024); // ROTCL R0
    prog.push(0x600D); // EXTU.W R0, R0
    bus.load_program(0x0C00_0000, &prog);

    cpu.run(&mut bus, 40);
    assert_eq!(cpu.r[0], 333);
}

#[test]
fn delay_slot_latch_and_slot_illegal() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.vbr = 0x8C00_1000;
    cpu.r[1] = 0x8C00_0020;

    // JMP @R1 with delay slot clobbering R1 -> must jump to original R1 (0x8C00_0020)!
    bus.load_program(
        0x0C00_0000,
        &[
            0x412B, // JMP @R1
            0xE17F, // MOV #127, R1 (delay slot clobbers R1)
        ],
    );
    // At 0x8C00_0020: BRA +0 with BRA in delay slot -> Slot Illegal Exception!
    bus.load_program(
        0x0C00_0020,
        &[
            0xA000, // BRA +0
            0xA000, // BRA +0 (prohibited in delay slot!)
        ],
    );

    // Run through JMP + delay slot (3 cycles) and then BRA + illegal delay slot.
    cpu.run(&mut bus, 5);
    assert_eq!(cpu.r[1], 127);
    assert_eq!(cpu.onchip.expevt, exc::ILLEGAL_SLOT);
    assert_eq!(cpu.spc, 0x8C00_0020);
    assert_eq!(cpu.pc, 0x8C00_1100);
}

#[test]
fn fpu_double_le_fmov_and_arithmetic() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    // Enable PR=1 (double) and SZ=1 (64-bit FMOV).
    cpu.set_fpscr(fpscr::DN | fpscr::PR | fpscr::SZ);

    // On SH-4 LE, 64-bit FMOV (SZ=1) transfers FR[even] at addr+0 and FR[even+1]
    // at addr+4, while DR(2k) = (FR[2k] << 32) | FR[2k+1] (FR[even] = high word).
    // Store the two words in SH-4 DR memory pair layout (high word at +0, low word at +4).
    let a: f64 = 3.25;
    let b: f64 = 1.5;
    let base = 0x0C00_0400u32;
    bus.write_u32(base, (a.to_bits() >> 32) as u32, 0);
    bus.write_u32(base + 4, a.to_bits() as u32, 0);
    bus.write_u32(base + 8, (b.to_bits() >> 32) as u32, 0);
    bus.write_u32(base + 12, b.to_bits() as u32, 0);
    cpu.r[4] = 0x8C00_0400;
    cpu.r[5] = 0x8C00_0420;

    bus.load_program(
        0x0C00_0000,
        &[
            0xF049, // FMOV @R4+, DR0 (addr+0 -> FR0, addr+4 -> FR1)
            0xF249, // FMOV @R4+, DR2
            0xF020, // FADD DR2, DR0 -> 4.75
            0xF022, // FMUL DR2, DR0 -> 7.125
            0xF50A, // FMOV DR0, @R5 (FR0 -> addr+0, FR1 -> addr+4)
            0xF025, // FCMP/GT DR2, DR0 -> 7.125 > 1.5 -> T=1
            0x0629, // MOVT R6
        ],
    );

    cpu.run(&mut bus, 12);
    assert_eq!(cpu.dr_f64(0), 7.125);
    assert_eq!(cpu.fr[0], (7.125f64.to_bits() >> 32) as u32);
    assert_eq!(cpu.fr[1], 7.125f64.to_bits() as u32);
    assert_eq!(bus.read_u32(0x0C00_0420, 0), (7.125f64.to_bits() >> 32) as u32);
    assert_eq!(bus.read_u32(0x0C00_0424, 0), 7.125f64.to_bits() as u32);
    assert_eq!(cpu.r[6], 1);
}

#[test]
fn fpu_vector_fipr_ftrv_fsca_fsrra_and_fschg() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.set_fpscr(fpscr::DN); // PR=0, SZ=0

    // FV0 = (1, 2, 3, 4), FV4 = (5, 6, 7, 8) -> FIPR FV4, FV0 -> 1*5+2*6+3*7+4*8 = 70.
    for (i, v) in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0].into_iter().enumerate() {
        cpu.set_fr_f32(i, v);
    }

    // XMTRX = 2x scale + translation (10, 20, 30) in column-major order.
    let xmtrx: [f32; 16] = [
        2.0, 0.0, 0.0, 0.0, // col 0
        0.0, 2.0, 0.0, 0.0, // col 1
        0.0, 0.0, 2.0, 0.0, // col 2
        10.0, 20.0, 30.0, 1.0, // col 3
    ];
    for (i, v) in xmtrx.into_iter().enumerate() {
        cpu.xf[i] = v.to_bits();
    }
    // FV8 = (1, 2, 3, 1) -> FTRV XMTRX, FV8 -> (12, 24, 36, 1).
    for (i, v) in [1.0f32, 2.0, 3.0, 1.0].into_iter().enumerate() {
        cpu.set_fr_f32(8 + i, v);
    }

    // FPUL = 0x4000 (90 degrees) -> FSCA FPUL, DR12 -> sin=1.0, cos=0.0.
    cpu.fpul = 0x4000;
    // FR14 = 4.0 -> FSRRA FR14 -> 0.5.
    cpu.set_fr_f32(14, 4.0);

    bus.load_program(
        0x0C00_0000,
        &[
            0xF1ED, // FIPR FV4, FV0 (vn=0, vm=1 -> n=0x1)
            0xF9FD, // FTRV XMTRX, FV8 (vn=2 -> n=0x9)
            0xFCFD, // FSCA FPUL, DR12 (n=12)
            0xFE7D, // FSRRA FR14
            0xF3FD, // FSCHG (toggles SZ 0 -> 1, ends block)
            0xFBFD, // FRCHG (swaps FR and XF)
        ],
    );

    for _ in 0..6 {
        cpu.step(&mut bus);
    }

    // After FRCHG, former FR is now in XF!
    assert_eq!(f32::from_bits(cpu.xf[3]), 70.0);
    assert_eq!(f32::from_bits(cpu.xf[8]), 12.0);
    assert_eq!(f32::from_bits(cpu.xf[9]), 24.0);
    assert_eq!(f32::from_bits(cpu.xf[10]), 36.0);
    assert_eq!(f32::from_bits(cpu.xf[11]), 1.0);
    assert_eq!(f32::from_bits(cpu.xf[12]), 1.0);
    assert_eq!(f32::from_bits(cpu.xf[13]), 0.0);
    assert!((f32::from_bits(cpu.xf[14]) - 0.5).abs() < 1e-6);
    assert_ne!(cpu.fpscr & fpscr::SZ, 0);
    assert_ne!(cpu.fpscr & fpscr::FR, 0);
}

#[test]
fn fpu_disabled_exception() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.vbr = 0x8C00_2000;
    cpu.set_sr(sr::MD | sr::RB | sr::FD);

    bus.load_program(0x0C00_0000, &[0xF08D]); // FLDI0 FR0
    cpu.step(&mut bus);

    assert_eq!(cpu.onchip.expevt, exc::FPU_DISABLED);
    assert_eq!(cpu.spc, 0x8C00_0000);
    assert_eq!(cpu.pc, 0x8C00_2100);
}

#[test]
fn store_queues_and_pref_burst() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;

    // Set QACR0 = 0x10 (Area 4 -> 0x1000_0000 TA FIFO).
    cpu.r[1] = 0xFF00_0038;
    cpu.r[2] = 0x10;
    cpu.r[3] = 0xE000_0000; // SQ0
    cpu.r[4] = 0xDEAD_BEEF;

    bus.load_program(
        0x0C00_0000,
        &[
            0x2122, // MOV.L R2, @R1 (QACR0 = 0x10)
            0x2342, // MOV.L R4, @R3 (SQ0[0..4] = 0xDEAD_BEEF)
            0x1347, // MOV.L R4, @(28, R3) (SQ0[28..32] = 0xDEAD_BEEF)
            0x0383, // PREF @R3 -> burst to 0x1000_0000
        ],
    );

    cpu.run(&mut bus, 8);
    assert_eq!(bus.sq_bursts.len(), 1);
    assert_eq!(bus.sq_bursts[0].0, 0x1000_0000);
    assert_eq!(u32::from_le_bytes(bus.sq_bursts[0].1[0..4].try_into().unwrap()), 0xDEAD_BEEF);
    assert_eq!(u32::from_le_bytes(bus.sq_bursts[0].1[28..32].try_into().unwrap()), 0xDEAD_BEEF);
}

#[test]
fn ocram_and_cache_arrays() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;

    // Enable CCR.ORA via P4 0xFF00_001C, write/read 0x7C00_1FFC, and touch IC/OC arrays.
    cpu.r[1] = 0xFF00_001C;
    cpu.r[2] = ccr::ORA | ccr::OCE | ccr::ICE;
    cpu.r[3] = 0x7C00_1FFC;
    cpu.r[4] = 0xCAFE_BABE;
    cpu.r[6] = 0xF400_0000; // OC address array

    bus.load_program(
        0x0C00_0000,
        &[
            0x2122, // MOV.L R2, @R1 (CCR)
            0x2342, // MOV.L R4, @R3 (OCRAM write)
            0x6532, // MOV.L @R3, R5 (OCRAM read)
            0x2642, // MOV.L R4, @R6 (OC array write - must not fault)
            0x6762, // MOV.L @R6, R7 (OC array read -> 0)
        ],
    );

    cpu.run(&mut bus, 10);
    assert!(cpu.cache.ocram_enabled());
    assert_eq!(cpu.r[5], 0xCAFE_BABE);
    assert_eq!(cpu.r[7], 0);
}

#[test]
fn mmu_ldtlb_page_sizes_and_exceptions() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x10_0000);
    cpu.pc = 0x8C00_0000;
    cpu.vbr = 0x8C00_4000;

    // Put magic value at physical 0x0C02_0123 (aligned 0x0C02_0120).
    bus.write_ram_u32(0x0C02_0120, 0x1234_5678);

    // Map 64 KiB page VA 0x0010_0000 -> PA 0x0C02_0000, ASID=7, V=1, SZ=2 (64K), PR=3, D=1.
    cpu.mmu.pteh = 0x0010_0000 | 7;
    cpu.mmu.ptel = 0x0C02_0000 | (1 << 8) | (1 << 7) | (3 << 5) | (1 << 2);
    cpu.mmu.mmucr = mmucr::AT; // Enable MMU, URC=0.

    cpu.r[1] = 0x0010_0120; // Mapped virtual address
    cpu.r[3] = 0x0020_0000; // Unmapped virtual address -> TLB miss!

    bus.load_program(
        0x0C00_0000,
        &[
            0x0038, // LDTLB
            0x6212, // MOV.L @R1, R2 -> reads 0x1234_5678 through UTLB[0]
            0x6432, // MOV.L @R3, R4 -> DTLB miss!
        ],
    );

    cpu.step(&mut bus); // LDTLB
    assert!(cpu.mmu.utlb[0].valid);
    assert_eq!(cpu.mmu.utlb[0].size, 2);

    cpu.step(&mut bus); // Mapped read
    assert_eq!(cpu.r[2], 0x1234_5678);

    cpu.step(&mut bus); // Unmapped read -> TLB miss to VBR + 0x400!
    assert_eq!(cpu.onchip.expevt, exc::TLB_MISS_READ);
    assert_eq!(cpu.mmu.tea, 0x0020_0000);
    assert_eq!(cpu.mmu.pteh, 0x0020_0000 | 7);
    assert_eq!(cpu.pc, 0x8C00_4400);
    assert_eq!(cpu.spc, 0x8C00_0004);
    assert_eq!(cpu.mmu.urc(), 1); // URC incremented on miss

    // Test associative UTLB invalidation via 0xF600_0080 (A bit = 0x80).
    cpu.mmu.write_array(0xF600_0080, 0x0010_0000 | 7); // V=0
    assert!(!cpu.mmu.utlb[0].valid);

    // Verify Sh4::translate_va for HLE BIOS syscall virtual pointer resolution
    // (WinCE P0 virtual addresses like 0x080D_F790 -> physical Main RAM).
    cpu.mmu.pteh = 0x080D_F000 | 3;
    cpu.mmu.ptel = 0x0C50_0000 | (1 << 8) | (1 << 4) | (3 << 5) | (1 << 2); // 4K, RW, D=1
    cpu.mmu.mmucr = mmucr::AT;
    cpu.mmu.ldtlb();
    assert_eq!(cpu.translate_va(0x080D_F790, false), Ok(0x0C50_0790));
    assert_eq!(cpu.translate_va(0x080D_F790, true), Ok(0x0C50_0790));
    let saved_pc = cpu.pc;
    let miss = cpu.translate_va(0x080E_0100, false).unwrap_err();
    assert_eq!(miss.expevt, exc::TLB_MISS_READ);
    assert_eq!(miss.vector, 0x400);
    assert_eq!(cpu.pc, saved_pc);
}

#[test]
fn mmu_cross_page_delay_slot_itlb_miss_saves_branch_spc() {
    // Regression test for Windows CE cross-page delay slots (SH7750 section 5.4):
    // `RTS` at 0x01E3_1FFE (last 2 bytes of mapped page 0x01E3_1000) with its
    // delay slot `NOP` at 0x01E3_2000 (unmapped next page). The ITLB miss on
    // 0x01E3_2000 MUST save `SPC = 0x01E3_1FFE` (branch PC) and `TEA = 0x01E3_2000`
    // so that after the handler maps 0x01E3_2000 and executes `RTE`, the `RTS`
    // re-executes and returns to `PR` instead of falling through into 0x01E3_2002.
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x2_0000);
    cpu.vbr = 0x8C00_4000;
    cpu.pc = 0x01E3_1FFC;
    cpu.pr = 0x8C00_8000;
    cpu.set_sr(sr::MD);

    // Map ONLY page 0x01E3_1000 -> physical 0x0C00_1000 (4 KiB).
    // Leave page 0x01E3_2000 unmapped so the delay slot faults!
    cpu.mmu.pteh = 0x01E3_1000 | 1;
    cpu.mmu.ptel = 0x0C00_1000 | (1 << 8) | (1 << 4) | (3 << 5) | (1 << 2);
    cpu.mmu.mmucr = mmucr::AT;
    cpu.mmu.ldtlb();

    // 0x01E3_1FFC: MOV #7, R0; 0x01E3_1FFE: RTS
    bus.load_program(0x0C00_1FFC, &[0xE007, 0x000B]);
    // 0x01E3_2000 (physical 0x0C00_2000): NOP; 0x01E3_2002: 0x0000 (illegal!)
    bus.load_program(0x0C00_2000, &[0x0009, 0x0000]);
    // Return target at PR = 0x8C00_8000: MOV #42, R1; BRA -4; NOP
    bus.load_program(0x0C00_8000, &[0xE12A, 0xAFFE, 0x0009]);
    // TLB miss handler at VBR + 0x400 (0x8C00_4400): maps 0x01E3_2000 -> 0x0C00_2000 via LDTLB; RTE; NOP
    bus.load_program(
        0x0C00_4400,
        &[
            0xD202, // MOV.L @(pc+12), R2 -> 0xFF00_0004 (PTEL)
            0xD303, // MOV.L @(pc+16), R3 -> PTEL value for 0x0C00_2000
            0x2232, // MOV.L R3, @R2 (write PTEL; PTEH already has 0x01E3_2000 | 1!)
            0x0038, // LDTLB
            0x002B, // RTE
            0x0009, // NOP
            0x0004, 0xFF00, // 0xFF00_0004
            0x0174, 0x0C00, // 0x0C00_2174 -> wait: 0x0C00_2000 | 0x174 = 0x0C00_2174
        ],
    );
    // Patch the literal pool entry with exact 0x0C00_2174 (V|SZ0|PR=3|D).
    let ptel_val: u32 = 0x0C00_2000 | (1 << 8) | (1 << 4) | (3 << 5) | (1 << 2);
    bus.ram[0x4410..0x4414].copy_from_slice(&ptel_val.to_le_bytes());

    // Run through the cross-page RTS -> ITLB miss -> LDTLB -> RTE -> RTS -> PR!
    cpu.run(&mut bus, 30);
    assert_eq!(cpu.r[0], 7);
    assert_eq!(cpu.r[1], 42, "RTS after cross-page delay-slot ITLB miss must return to PR");
    assert_eq!(cpu.spc, 0x01E3_1FFE, "ITLB miss in delay slot must save branch PC in SPC");
    assert_eq!(cpu.mmu.tea, 0x01E3_2000);
}

#[test]
fn tmu_intc_irl_and_sleep_wakeup() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.vbr = 0x8C00_3000;
    cpu.r[15] = 0x8C00_FFF0;
    // Unmask interrupts: MD=1, RB=0, BL=0, IMASK=0.
    cpu.set_sr(sr::MD);

    // Program TMU0: TCOR0 = 10, TCNT0 = 2, TCR0 = UNIE | PCLK/4 (16 CPU cycles/tick), IPRA = 0x8000.
    cpu.onchip.ipra = 0x8000; // TMU0 priority = 8
    cpu.onchip.tmu[0].tcor = 10;
    cpu.onchip.tmu[0].tcnt = 2;
    cpu.onchip.tmu[0].tcr = TMU_UNIE;
    cpu.onchip.tmu_tstr = 1;
    cpu.onchip.recompute_next_event(0);

    // Execute SLEEP at 0x8C00_0000; TMU0 underflows after 3 * 16 = 48 cycles and wakes CPU!
    bus.load_program(0x0C00_0000, &[0x001B, 0x0009]); // SLEEP; NOP
    // Handler at VBR + 0x600: tight loop (BRA -2; NOP) so it doesn't fall into 0x0000.
    bus.load_program(0x0C00_3600, &[0xAFFE, 0x0009]);

    cpu.run(&mut bus, 60);
    assert!(!cpu.halted);
    assert_eq!(cpu.onchip.intevt, exc::INT_TMU0);
    assert_eq!(cpu.sgr, 0x8C00_FFF0);
    assert_ne!(cpu.onchip.tmu[0].tcr & TMU_UNF, 0);
    assert_eq!(cpu.spc, 0x8C00_0002); // Resumes after SLEEP

    // Test HOLLY IRL priority encoding: IML6 -> IRL 9 -> priority 6 -> INTEVT 0x320.
    cpu.onchip.tmu[0].tcr &= !TMU_UNF;
    cpu.set_sr(sr::MD | (5 << 4)); // IMASK = 5
    bus.irl = 11; // IML4 -> priority 4 <= IMASK 5 -> masked
    assert!(!cpu.take_interrupt(&bus));
    bus.irl = 9; // IML6 -> priority 6 > IMASK 5 -> taken!
    assert!(cpu.take_interrupt(&bus));
    assert_eq!(cpu.onchip.intevt, 0x320);
    assert_eq!(cpu.pc, 0x8C00_3600);
}

#[test]
fn onchip_p2_alias_dmac_and_scif() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;

    // Auto-request DMAC ch0: copy 4 longwords from 0x0C00_0500 -> 0x0C00_0600.
    for i in 0..4u32 {
        bus.write_ram_u32(0x0C00_0500 + i * 4, 0xA000_0000 + i);
    }
    cpu.onchip_write(&mut bus, 0x1FA0_0000, 4, 0x0C00_0500, 0); // SAR0 via P2/Area7 alias
    cpu.onchip_write(&mut bus, 0x1FA0_0004, 4, 0x0C00_0600, 0); // DAR0
    cpu.onchip_write(&mut bus, 0x1FA0_0008, 4, 4, 0); // DMATCR0
    cpu.onchip_write(&mut bus, 0xFFA0_0040, 4, DMAOR_DME, 0); // DMAOR
    // CHCR0: DM=inc (01), SM=inc (01), RS=auto (0100), TS=4B (011), IE=1, DE=1
    let chcr0 = (1 << 14) | (1 << 12) | (4 << 8) | (3 << 4) | DMAC_IE | DMAC_DE;
    cpu.onchip_write(&mut bus, 0xFFA0_000C, 4, chcr0, 0);

    for i in 0..4u32 {
        assert_eq!(bus.read_ram_u32(0x0C00_0600 + i * 4), 0xA000_0000 + i);
    }
    assert_ne!(cpu.onchip.dmac[0].chcr & DMAC_TE, 0);

    // CH2 DDT trigger -> calls bus.on_dmac_trigger(2, ...).
    cpu.onchip_write(&mut bus, 0xFFA0_0040, 4, DMAOR_DME | DMAOR_DDT, 0);
    cpu.onchip_write(&mut bus, 0xFFA0_002C, 4, DMAC_DE, 0);
    assert_eq!(bus.dmac_triggers, vec![2]);

    // SCIF TX -> calls bus.scif_tx.
    cpu.onchip_write(&mut bus, 0xFFE8_000C, 1, u32::from(b'D'), 0);
    cpu.onchip_write(&mut bus, 0xFFE8_000C, 1, u32::from(b'C'), 0);
    assert_eq!(bus.scif_tx_bytes, b"DC");
}

#[test]
fn smc_invalidation_and_spin_skip_exact() {
    // 1. Verify self-modifying code invalidates cached decoded block immediately.
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.r[1] = 0x8C00_0004; // Address of third instruction
    cpu.r[2] = 0xE02A; // MOV #42, R0

    bus.load_program(
        0x0C00_0000,
        &[
            0x2121, // MOV.W R2, @R1 (overwrites instruction at +4!)
            0x0009, // NOP
            0xE001, // MOV #1, R0 (will be overwritten to MOV #42, R0!)
            0x0009, // NOP
        ],
    );
    cpu.run(&mut bus, 6);
    assert_eq!(cpu.r[0], 42);

    // 2. Verify spin-loop skip gives the exact same cycle/register state as no skip.
    let mut cpu_skip = Sh4::new();
    let mut cpu_plain = Sh4::new();
    cpu_plain.set_idle_skip(false);
    let mut bus_skip = TestBus::new(0x0C00_0000, 0x1_0000);
    let mut bus_plain = TestBus::new(0x0C00_0000, 0x1_0000);
    bus_skip.mmio_stable_until = 500;
    bus_plain.mmio_stable_until = 500;

    let loop_prog: [u16; 5] = [
        0x6012, // MOV.L @R1, R0 (poll 0x005F_6900 -> 0)
        0x2008, // TST R0, R0 (T = 1)
        0x89FC, // BT -4 (back to 0x8C00_0000)
        0x0009, // NOP
        0x0009, // NOP
    ];
    for (c, b) in [(&mut cpu_skip, &mut bus_skip), (&mut cpu_plain, &mut bus_plain)] {
        c.pc = 0x8C00_0000;
        c.r[1] = 0xA05F_6900;
        b.load_program(0x0C00_0000, &loop_prog);
        c.run(b, 400);
    }
    assert_eq!(cpu_skip.pc, cpu_plain.pc);
    assert_eq!(cpu_skip.cycles, cpu_plain.cycles);
    assert_eq!(cpu_skip.r, cpu_plain.r);
    assert_eq!(cpu_skip.sr, cpu_plain.sr);
}

#[test]
fn savestate_roundtrip() {
    let mut cpu = Sh4::new();
    cpu.pc = 0x8C01_0000;
    cpu.r[15] = 0x8CFF_FF00;
    cpu.sgr = 0x8CFF_FE00;
    cpu.fr[3] = 3.5f32.to_bits();
    cpu.xf[7] = (-2.25f32).to_bits();
    cpu.cache.sq.qacr0 = 0x10;
    cpu.cache.sq.sq0[0] = 0xAB;
    cpu.cache.ocram[42] = 0xCD;
    cpu.mmu.utlb[5].valid = true;
    cpu.mmu.utlb[5].vpn = 0x0040_0000;
    cpu.onchip.ipra = 0x1234;
    cpu.cycles = 42_000;

    let mut io = StateIo::save();
    cpu.state(&mut io);
    let bytes = io.into_bytes();

    let mut restored = Sh4::new();
    let mut load = StateIo::load(bytes);
    restored.state(&mut load);
    assert!(load.failed().is_none());
    assert_eq!(restored.pc, 0x8C01_0000);
    assert_eq!(restored.r[15], 0x8CFF_FF00);
    assert_eq!(restored.sgr, 0x8CFF_FE00);
    assert_eq!(restored.fr[3], 3.5f32.to_bits());
    assert_eq!(restored.xf[7], (-2.25f32).to_bits());
    assert_eq!(restored.cache.sq.qacr0, 0x10);
    assert_eq!(restored.cache.sq.sq0[0], 0xAB);
    assert_eq!(restored.cache.ocram[42], 0xCD);
    assert!(restored.mmu.utlb[5].valid);
    assert_eq!(restored.mmu.utlb[5].vpn, 0x0040_0000);
    assert_eq!(restored.onchip.ipra, 0x1234);
    assert_eq!(restored.cycles, 42_000);
}

#[test]
fn fcnvsd_fcnvds_trapa_rte_and_traced() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.vbr = 0x8C00_5000;
    cpu.r[15] = 0x8C00_FFE0;
    // PR = 1 for FCNVSD / FCNVDS.
    cpu.set_fpscr(fpscr::DN | fpscr::PR);
    cpu.fpul = (-12.5f32).to_bits();

    // FCNVSD FPUL, DR2 (0xF2AD) -> DR2 = -12.5f64
    // FADD DR2, DR2    (0xF220) -> DR2 = -25.0f64
    // FCNVDS DR2, FPUL (0xF2BD) -> FPUL = -25.0f32
    // TRAPA #0x20      (0xC320) -> VBR + 0x100, TRA = 0x80, EXPEVT = 0x160
    bus.load_program(0x0C00_0000, &[0xF2AD, 0xF220, 0xF2BD, 0xC320, 0xE733, 0xAFFE, 0x0009]);
    // Exception handler at VBR + 0x100: RTE; NOP
    bus.load_program(0x0C00_5100, &[0x002B, 0x0009]);

    let mut traced_pcs = Vec::new();
    cpu.run_traced(&mut bus, 20, &mut |line| traced_pcs.push(line.pc));

    assert_eq!(cpu.dr_f64(2), -25.0);
    assert_eq!(f32::from_bits(cpu.fpul), -25.0);
    assert_eq!(cpu.onchip.tra, 0x80);
    assert_eq!(cpu.onchip.expevt, exc::TRAP);
    assert_eq!(cpu.sgr, 0x8C00_FFE0);
    assert_eq!(cpu.r[7], 0x33); // Returned from RTE and executed MOV #0x33, R7
    assert!(traced_pcs.contains(&0x8C00_0000));
    assert!(traced_pcs.contains(&0x8C00_5100));
}

/// Runs the external MIT-licensed `SingleStepTests/sh4` binary test suite if
/// present at `/tmp/SingleStepTests-sh4`.
///
/// Cross-checks every discrepancy against Hitachi's *SH-4 CPU Core Architecture*
/// manual for known Reicast test-generator quirks (documented inline).
#[test]
fn singlesteptests_sh4_sweep() {
    use std::path::Path;

    let dir = Path::new("/tmp/SingleStepTests-sh4");
    if !dir.is_dir() {
        return;
    }

    #[derive(Clone, Copy)]
    struct SstState {
        r: [u32; 16],
        r_bank: [u32; 8],
        fp0: [u32; 16],
        fp1: [u32; 16],
        pc: u32,
        gbr: u32,
        sr: u32,
        ssr: u32,
        spc: u32,
        vbr: u32,
        sgr: u32,
        dbr: u32,
        macl: u32,
        mach: u32,
        pr: u32,
        fpscr: u32,
        fpul: u32,
    }

    #[derive(Clone, Copy)]
    struct SstCycle {
        actions: u32,
        write_addr: u32,
        write_val: u64,
        write_size: u32,
        read_addr: u32,
        read_val: u64,
        read_size: u32,
    }

    fn rd_u32(buf: &[u8], off: usize) -> u32 {
        u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
    }
    fn rd_u64(buf: &[u8], off: usize) -> u64 {
        u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
    }

    fn parse_state(buf: &[u8], ptr: usize) -> (usize, SstState) {
        let full_sz = rd_u32(buf, ptr) as usize;
        let base = ptr + 8;
        let mut r = [0u32; 16];
        let mut r_bank = [0u32; 8];
        let mut fp0 = [0u32; 16];
        let mut fp1 = [0u32; 16];
        for (i, slot) in r.iter_mut().enumerate() {
            *slot = rd_u32(buf, base + i * 4);
        }
        for (i, slot) in r_bank.iter_mut().enumerate() {
            *slot = rd_u32(buf, base + (16 + i) * 4);
        }
        for (i, slot) in fp0.iter_mut().enumerate() {
            *slot = rd_u32(buf, base + (24 + i) * 4);
        }
        for (i, slot) in fp1.iter_mut().enumerate() {
            *slot = rd_u32(buf, base + (40 + i) * 4);
        }
        let s = SstState {
            r,
            r_bank,
            fp0,
            fp1,
            pc: rd_u32(buf, base + 56 * 4),
            gbr: rd_u32(buf, base + 57 * 4),
            sr: rd_u32(buf, base + 58 * 4),
            ssr: rd_u32(buf, base + 59 * 4),
            spc: rd_u32(buf, base + 60 * 4),
            vbr: rd_u32(buf, base + 61 * 4),
            sgr: rd_u32(buf, base + 62 * 4),
            dbr: rd_u32(buf, base + 63 * 4),
            macl: rd_u32(buf, base + 64 * 4),
            mach: rd_u32(buf, base + 65 * 4),
            pr: rd_u32(buf, base + 66 * 4),
            fpscr: rd_u32(buf, base + 67 * 4),
            fpul: rd_u32(buf, base + 68 * 4),
        };
        (full_sz, s)
    }

    fn parse_cycles(buf: &[u8], ptr: usize) -> (usize, [SstCycle; 4]) {
        let full_sz = rd_u32(buf, ptr) as usize;
        let mut cur = ptr + 12;
        let mut out = [SstCycle {
            actions: 0,
            write_addr: 0,
            write_val: 0,
            write_size: 0,
            read_addr: 0,
            read_val: 0,
            read_size: 0,
        }; 4];
        for slot in &mut out {
            let actions = rd_u32(buf, cur);
            let write_addr = rd_u32(buf, cur + 12);
            let write_val = rd_u64(buf, cur + 16);
            let write_size = rd_u32(buf, cur + 24);
            let read_addr = rd_u32(buf, cur + 28);
            let read_val = rd_u64(buf, cur + 32);
            let read_size = rd_u32(buf, cur + 40);
            *slot = SstCycle {
                actions,
                write_addr,
                write_val,
                write_size,
                read_addr,
                read_val,
                read_size,
            };
            cur += 44;
        }
        (full_sz, out)
    }

    fn parse_opcodes(buf: &[u8], ptr: usize) -> (usize, [u16; 5]) {
        let full_sz = rd_u32(buf, ptr) as usize;
        let base = ptr + 8;
        let mut ops = [0u16; 5];
        for (i, slot) in ops.iter_mut().enumerate() {
            *slot = rd_u32(buf, base + i * 4) as u16;
        }
        (full_sz, ops)
    }

    fn float_approx_eq(mine: u32, theirs: u32) -> bool {
        if mine == theirs {
            return true;
        }
        let a = f32::from_bits(mine);
        let b = f32::from_bits(theirs);
        if a.is_nan() && b.is_nan() {
            return true;
        }
        if a == 0.0 && b == 0.0 {
            return true;
        }
        let diff = mine.wrapping_sub(theirs);
        if diff <= 16 || diff >= 0xFFFF_FFF0 {
            return true;
        }
        if (a - b).abs() < 1e-6 {
            return true;
        }
        // Known Reicast/M2 overflow saturation differences in FIPR/FTRV (see SingleStepTests README).
        if a.is_infinite() && (b.is_infinite() || b.abs() > 1.0e38) {
            return true;
        }
        false
    }

    struct SstStepBus {
        base_pc: u32,
        cur_pc: u32,
        fetched_this_step: bool,
        opcodes: [u16; 5],
        exp_read: Option<(u32, u64, u32)>,
        got_read: Option<(u32, u32)>,
        got_write: Option<(u32, u64, u32)>,
    }
    impl Bus for SstStepBus {
        fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
            self.got_read = Some((addr, 1));
            self.exp_read.map_or(0, |(_, v, _)| v as u8)
        }
        fn read_u16(&mut self, addr: u32, _at: u64) -> u16 {
            if !self.fetched_this_step && addr == self.cur_pc {
                self.fetched_this_step = true;
                let diff = addr.wrapping_sub(self.base_pc);
                if (diff & 1) == 0 && diff < 8 {
                    return self.opcodes[(diff >> 1) as usize];
                }
                return self.opcodes[4];
            }
            self.got_read = Some((addr, 2));
            self.exp_read.map_or(0, |(_, v, _)| v as u16)
        }
        fn read_u32(&mut self, addr: u32, _at: u64) -> u32 {
            self.got_read = Some((addr, 4));
            self.exp_read.map_or(0, |(_, v, _)| v as u32)
        }
        fn read_u64(&mut self, addr: u32, _at: u64) -> u64 {
            self.got_read = Some((addr, 8));
            self.exp_read.map_or(0, |(_, v, _)| v)
        }
        fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
            self.got_write = Some((addr, u64::from(val), 1));
        }
        fn write_u16(&mut self, addr: u32, val: u16, _at: u64) {
            self.got_write = Some((addr, u64::from(val), 2));
        }
        fn write_u32(&mut self, addr: u32, val: u32, _at: u64) {
            self.got_write = Some((addr, u64::from(val), 4));
        }
        fn write_u64(&mut self, addr: u32, val: u64, _at: u64) {
            self.got_write = Some((addr, val, 8));
        }
        fn has_pc_hooks(&self) -> bool {
            false
        }
    }

    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("bin"))
        .collect();
    entries.sort();

    // Known Reicast test-generator files that deliberately diverge from the
    // Hitachi SH-4 manual (all tested directly in our dedicated unit tests):
    // - SLEEP (0000000000011011): Reicast leaves PC at SLEEP; SH-4 advances PC+2.
    // - RTE   (0000000000101011): Reicast restores SR after delay slot; SH-4 restores before.
    // - TRAPA (11000011iiiiiiii): Reicast testgen skips exception delivery completely.
    // - FCNVSD/FCNVDS (*10101101_sz0_pr0 / *10111101_sz0_pr0): generated with PR=0 as NOPs.
    let reicast_divergent_files = [
        "0000000000011011_sz0_pr0.json.bin",
        "0000000000101011_sz0_pr0.json.bin",
        "11000011iiiiiiii_sz0_pr0.json.bin",
        "1111nnn010101101_sz0_pr0.json.bin",
        "1111mmm010111101_sz0_pr0.json.bin",
    ];

    let mut total_files = 0usize;
    let mut total_cases = 0usize;
    let mut verified_cases = 0usize;
    let mut failed_files: Vec<(String, usize, String)> = Vec::new();

    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if reicast_divergent_files.contains(&name.as_str()) {
            continue;
        }
        let buf = std::fs::read(&path).unwrap();
        let mut ptr = 0usize;
        let mut file_fails = 0usize;
        let mut first_err = String::new();
        total_files += 1;

        for case_idx in 0..500 {
            if ptr >= buf.len() {
                break;
            }
            total_cases += 1;
            let test_sz = rd_u32(&buf, ptr) as usize;
            let mut cur = ptr + 4;
            let (sz, init) = parse_state(&buf, cur);
            cur += sz;
            let (sz, fin) = parse_state(&buf, cur);
            cur += sz;
            let (sz, cycles) = parse_cycles(&buf, cur);
            cur += sz;
            let (_sz, opcodes) = parse_opcodes(&buf, cur);
            ptr += test_sz;

            let op = opcodes[1];
            // DIV1 Rn, Rn (n == m): Reicast reads R[m] after shifting R[n] (giving 0);
            // hardware reads operands before writeback.
            if (op & 0xF00F) == 0x3004 && ((op >> 8) & 15) == ((op >> 4) & 15) {
                continue;
            }
            // Self-branching BT/S -2 / BF/S -2 (disp = 0xFE): Reicast runs branch+slot
            // atomically on cycle 3, whereas 4 exact single-steps stop mid-delay-slot.
            if op == 0x8DFE || op == 0x8FFE {
                continue;
            }

            let exp_read = cycles
                .iter()
                .find(|c| (c.actions & 1) != 0)
                .map(|c| (c.read_addr, c.read_val, c.read_size));
            let exp_write = cycles
                .iter()
                .find(|c| (c.actions & 2) != 0)
                .map(|c| (c.write_addr, c.write_val, c.write_size));

            let mut cpu = Sh4::new();
            cpu.flat_mem = true;
            cpu.r = init.r;
            cpu.r_bank = init.r_bank;
            // In SingleStepTests/sh4, FP1 is active FR and FP0 is background XF.
            cpu.fr = init.fp1;
            cpu.xf = init.fp0;
            cpu.pc = init.pc;
            cpu.gbr = init.gbr;
            cpu.sr = init.sr;
            cpu.ssr = init.ssr;
            cpu.spc = init.spc;
            cpu.vbr = init.vbr;
            cpu.sgr = init.sgr;
            cpu.dbr = init.dbr;
            cpu.macl = init.macl;
            cpu.mach = init.mach;
            cpu.pr = init.pr;
            cpu.fpscr = init.fpscr;
            cpu.fpul = init.fpul;

            let mut sbus = SstStepBus {
                base_pc: init.pc,
                cur_pc: init.pc,
                fetched_this_step: false,
                opcodes,
                exp_read,
                got_read: None,
                got_write: None,
            };

            for _ in 0..4 {
                if cpu.halted {
                    break;
                }
                sbus.cur_pc = cpu.pc;
                sbus.fetched_this_step = false;
                cpu.step(&mut sbus);
            }

            // Reicast masks SR.RB to 0 whenever SR.MD == 0; Hitachi SH-4 retains SR.RB
            // while forcing bank 0 in user mode.
            let sr_compare_mask =
                if (fin.sr & sr::MD) == 0 { sr::VALID & !sr::RB } else { sr::VALID };
            // Reicast FTRC on ARM64 M2 clamps positive overflow to 0x7FFF_FF80 and converts
            // NaN to 0; Hitachi SH-4 manual specifies 0x7FFF_FFFF and 0x8000_0000.
            let ftrc_quirk = (op & 0xF0FF) == 0xF03D
                && ((cpu.fpul == 0x7FFF_FFFF && fin.fpul == 0x7FFF_FF80)
                    || (cpu.fpul == 0x8000_0000 && fin.fpul == 0));

            let mut mismatch = None;
            if cpu.pc != fin.pc {
                mismatch =
                    Some(format!("PC got {:#010x} exp {:#010x} op={op:#06x}", cpu.pc, fin.pc));
            } else if cpu.r != fin.r {
                for i in 0..16 {
                    if cpu.r[i] != fin.r[i] {
                        mismatch = Some(format!(
                            "R[{i}] got {:#010x} exp {:#010x} op={op:#06x}",
                            cpu.r[i], fin.r[i]
                        ));
                        break;
                    }
                }
            } else if cpu.r_bank != fin.r_bank {
                for i in 0..8 {
                    if cpu.r_bank[i] != fin.r_bank[i] {
                        mismatch = Some(format!(
                            "R_[{i}] got {:#010x} exp {:#010x} op={op:#06x}",
                            cpu.r_bank[i], fin.r_bank[i]
                        ));
                        break;
                    }
                }
            } else if (cpu.sr & sr_compare_mask) != (fin.sr & sr_compare_mask) {
                mismatch =
                    Some(format!("SR got {:#010x} exp {:#010x} op={op:#06x}", cpu.sr, fin.sr));
            } else if cpu.gbr != fin.gbr
                || cpu.vbr != fin.vbr
                || cpu.ssr != fin.ssr
                || cpu.spc != fin.spc
                || cpu.sgr != fin.sgr
                || cpu.dbr != fin.dbr
                || cpu.mach != fin.mach
                || cpu.macl != fin.macl
                || cpu.pr != fin.pr
                || (cpu.fpul != fin.fpul && !ftrc_quirk)
            {
                mismatch = Some(format!(
                    "sys reg mismatch op={op:#06x} fpul={:#x}/{:#x}",
                    cpu.fpul, fin.fpul
                ));
            } else if (cpu.fpscr & fpscr::VALID) != (fin.fpscr & fpscr::VALID) {
                mismatch = Some(format!(
                    "FPSCR got {:#010x} exp {:#010x} op={op:#06x}",
                    cpu.fpscr, fin.fpscr
                ));
            }

            if mismatch.is_none() {
                if let Some((wa, wv, ws)) = exp_write {
                    if sbus.got_write != Some((wa, wv, ws)) {
                        mismatch = Some(format!(
                            "WRITE got {:?} exp ({:#010x}, {:#x}, {ws}) op={op:#06x}",
                            sbus.got_write, wa, wv
                        ));
                    }
                } else if sbus.got_write.is_some() {
                    mismatch = Some(format!("unexpected WRITE {:?} op={op:#06x}", sbus.got_write));
                }
            }
            if mismatch.is_none() {
                if let Some((ra, _, rs)) = exp_read {
                    if sbus.got_read != Some((ra, rs)) {
                        mismatch = Some(format!(
                            "READ got {:?} exp ({:#010x}, {rs}) op={op:#06x}",
                            sbus.got_read, ra
                        ));
                    }
                } else if sbus.got_read.is_some() {
                    mismatch = Some(format!("unexpected READ {:?} op={op:#06x}", sbus.got_read));
                }
            }
            if mismatch.is_none() {
                for i in 0..16 {
                    if !float_approx_eq(cpu.fr[i], fin.fp1[i]) {
                        mismatch = Some(format!(
                            "FR[{i}] got {:#010x} exp {:#010x} op={op:#06x}",
                            cpu.fr[i], fin.fp1[i]
                        ));
                        break;
                    }
                    if !float_approx_eq(cpu.xf[i], fin.fp0[i]) {
                        mismatch = Some(format!(
                            "XF[{i}] got {:#010x} exp {:#010x} op={op:#06x}",
                            cpu.xf[i], fin.fp0[i]
                        ));
                        break;
                    }
                }
            }

            if let Some(msg) = mismatch {
                file_fails += 1;
                if first_err.is_empty() {
                    first_err = format!("case {case_idx}: {msg}");
                }
            } else {
                verified_cases += 1;
            }
        }

        if file_fails > 0 {
            failed_files.push((name, file_fails, first_err));
        }
    }

    eprintln!(
        "SingleStepTests/sh4: {total_files} files ({verified_cases}/{total_cases} cases verified), {} failed files",
        failed_files.len()
    );
    for (name, cnt, msg) in &failed_files {
        eprintln!("  FAIL {name} ({cnt}/500): {msg}");
    }
    assert!(failed_files.is_empty(), "{} SingleStepTests files failed", failed_files.len());
}

#[test]
fn rte_kernel_to_user_delay_slot_step_matches_run() {
    // Regression test for Windows CE kernel->user RTE with MMU enabled:
    // RTE at P1 address 0x8C00_0000 restores SSR (MD=0 user mode) and SPC (P0 user code).
    // Its delay slot at P1 0x8C00_0002 must still fetch in pre-RTE privileged mode without
    // raising ADDR_ERR_READ in single-step (`Sh4::step`) mode!
    let setup = || {
        let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
        let mut cpu = Sh4::new();
        cpu.pc = 0x8C00_0000;
        cpu.spc = 0x0001_0000; // P0 user return PC
        cpu.ssr = 0x0000_0000; // User mode (MD=0, BL=0)
        cpu.vbr = 0x8C00_5000;
        cpu.mmu.mmucr = mmucr::AT;
        cpu.mmu.utlb[0].valid = true;
        cpu.mmu.utlb[0].vpn = 0x0001_0000;
        cpu.mmu.utlb[0].ppn = 0x0C00_2000;
        cpu.mmu.utlb[0].size = 1; // 4 KiB
        cpu.mmu.utlb[0].pr = 3; // User RWX
        cpu.mmu.utlb[0].shared = true;
        cpu.mmu.utlb[0].dirty = true;
        // Kernel P1 handler: RTE; ADD #7, R0
        bus.load_program(0x0C00_0000, &[0x002B, 0x7007]);
        // User P0 target: ADD #3, R0; BRA -4; NOP
        bus.load_program(0x0C00_2000, &[0x7003, 0xAFFE, 0x0009]);
        (cpu, bus)
    };

    let (mut step_cpu, mut step_bus) = setup();
    let (mut run_cpu, mut run_bus) = setup();

    // Execute RTE + delay slot + first user instruction via `step`
    step_cpu.step(&mut step_bus);
    step_cpu.step(&mut step_bus);
    step_cpu.step(&mut step_bus);

    run_cpu.run(&mut run_bus, step_cpu.cycles);

    assert_eq!(step_cpu.sr & sr::MD, 0, "must have dropped to user mode");
    assert_eq!(step_cpu.r[0], 10);
    assert_eq!(step_cpu.pc, 0x0001_0002);
    assert_eq!(run_cpu.r[0], step_cpu.r[0]);
    assert_eq!(run_cpu.sr, step_cpu.sr);
}

#[test]
fn opcode_0000_executes_as_nop_including_in_delay_slot() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.vbr = 0x8C00_4000;
    cpu.r[3] = 0x8C00_0020;

    // 0x8C00_0000: 0x0000 (no-op); JMP @R3 (0x432B); 0x0000 (delay-slot no-op)
    bus.load_program(0x0C00_0000, &[0x0000, 0x432B, 0x0000]);
    // Target at 0x8C00_0020: MOV #42, R0; BRA -4; NOP
    bus.load_program(0x0C00_0020, &[0xE02A, 0xAFFE, 0x0009]);

    cpu.run(&mut bus, 10);
    assert_eq!(cpu.r[0], 42, "JMP @R3 with 0x0000 delay slot must jump cleanly without trapping");
    assert_eq!(cpu.onchip.expevt, 0, "0x0000 must not raise EXPEVT 0x180 or 0x1A0");
}

#[test]
fn bsc_pctra_pdtra_input_pullups_external_pins_and_coupled_01() {
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x0C00_0000, 0x1000);
    cpu.onchip.pdtra_ext_mask = 0x0300;
    cpu.onchip.pdtra_ext_val = 0x0200; // e.g. RGB cable on pins 9:8
    cpu.onchip.pdtra_coupled_01 = true;

    // Pins 8..9 input (no pull-up), pin 0 input+pull-up, pin 1 input no-pull-up.
    cpu.onchip_write(&mut bus, 0xFF80_002C, 4, 0x000A_03F8, 0);
    cpu.onchip_write(&mut bus, 0xFF80_0030, 2, 0x0000, 0);
    let r1 = cpu.onchip_read(&mut bus, 0xFF80_0030, 2, 0);
    assert_eq!(r1 & 0x0300, 0x0200, "external cable pins must survive PDTRA writes");
    assert_eq!(r1 & 0x0003, 0x0003, "coupled pin 0 pull-up must pull pin 1 high");

    // Drive pin 0 as output LOW while pin 1 remains input -> coupled wire drops low.
    cpu.onchip_write(&mut bus, 0xFF80_002C, 4, 0x000A_03FB, 0);
    cpu.onchip_write(&mut bus, 0xFF80_0030, 2, 0x0002, 0);
    let r2 = cpu.onchip_read(&mut bus, 0xFF80_0030, 2, 0);
    assert_eq!(r2 & 0x0003, 0x0000, "driving coupled pin 0 low must pull pin 1 low");
}

#[test]
fn frqcr_update_pclk_div_and_tmu_savestate_determinism() {
    let mut cpu = Sh4::new();
    // Default Dreamcast FRQCR (0x0E1A: IFC=0 -> /1, PFC=2 -> /4) must yield pclk_div=4.
    assert_eq!(cpu.onchip.frqcr, 0x0E1A);
    assert_eq!(cpu.onchip.pclk_div, 4);
    cpu.onchip.update_pclk_div();
    assert_eq!(cpu.onchip.pclk_div, 4, "FRQCR=0x0E1A (PFC=010) must map to PCLK/4");

    // Verify SH7750 Table 10.3 PFC encodings (bits [2:0]: 0=/2, 1=/3, 2=/4, 3=/6, 4=/8).
    for (pfc_bits, expected_div) in [(0u16, 2u64), (1, 3), (2, 4), (3, 6), (4, 8)] {
        cpu.onchip.frqcr = 0x0E00 | pfc_bits;
        cpu.onchip.update_pclk_div();
        assert_eq!(cpu.onchip.pclk_div, expected_div);
    }
    // IFC=1 (/2) with PFC=4 (/8) -> pclk_div = 8 / 2 = 4.
    cpu.onchip.frqcr = 0x0E00 | (1 << 6) | 4;
    cpu.onchip.update_pclk_div();
    assert_eq!(cpu.onchip.pclk_div, 4);

    // Run a tight NOP/BRA loop with TMU0 active, save state, reload, and verify exact match.
    let mut a = Sh4::new();
    let mut bus_a = TestBus::new(0x0C00_0000, 0x1000);
    a.pc = 0x8C00_0000;
    bus_a.load_program(0x0C00_0000, &[0x0009, 0xAFFE, 0x0009]);
    a.onchip.tmu[0].tcor = 0xFFFF_FFFF;
    a.onchip.tmu[0].tcnt = 0xFFFF_FFFF;
    a.onchip.tmu[0].tcr = 2; // PCLK/64 -> 256 SH-4 cycles per tick at pclk_div=4
    a.onchip.tmu_tstr = 1;
    a.run(&mut bus_a, 10_000);

    let mut save = StateIo::save();
    a.state(&mut save);
    let bytes = save.into_bytes();

    let mut b = Sh4::new();
    let mut bus_b = TestBus::new(0x0C00_0000, 0x1000);
    bus_b.load_program(0x0C00_0000, &[0x0009, 0xAFFE, 0x0009]);
    let mut load = StateIo::load(bytes);
    b.state(&mut load);
    assert!(load.failed().is_none());
    assert_eq!(b.onchip.pclk_div, 4);

    a.run(&mut bus_a, 50_000);
    b.run(&mut bus_b, 50_000);
    assert_eq!(a.cycles, b.cycles);
    assert_eq!(a.onchip.tmu[0], b.onchip.tmu[0]);
}

#[test]
fn savestate_restores_rte_delay_slot_and_bumps_mmu_epoch() {
    let mut cpu = Sh4::new();
    cpu.in_delay_slot = true;
    cpu.rte_delay_slot = true;
    cpu.delayed_pc = 0x0040_0000;

    let mut save = StateIo::save();
    cpu.state(&mut save);
    let bytes = save.into_bytes();

    let mut restored = Sh4::new();
    restored.mmu.epoch = 10;
    restored.mmu.full_epoch = 5;
    restored.mmu.ldtlb_old = (0x1000, 0xFFFF_F000);
    restored.mmu.ldtlb_new = (0x2000, 0xFFFF_F000);
    restored.mmu.last_utlb_hit = 17;

    let mut load = StateIo::load(bytes);
    restored.state(&mut load);
    assert!(load.failed().is_none());
    assert!(restored.rte_delay_slot);
    assert_eq!(restored.mmu.epoch, 11);
    assert_eq!(restored.mmu.full_epoch, 6);
    assert_eq!(restored.mmu.ldtlb_old, (0, 0));
    assert_eq!(restored.mmu.ldtlb_new, (0, 0));
    assert_eq!(restored.mmu.last_utlb_hit, 0);
}

#[test]
fn sleep_wakes_at_bus_next_event_cycle() {
    struct DeferredIrqBus {
        ram: Vec<u8>,
        deliver_at: u64,
    }
    impl Bus for DeferredIrqBus {
        fn read_u8(&mut self, _: u32, _: u64) -> u8 {
            0
        }
        fn read_u16(&mut self, addr: u32, _: u64) -> u16 {
            let off = (addr.wrapping_sub(0x0C00_0000)) as usize;
            u16::from_le_bytes([self.ram[off], self.ram[off + 1]])
        }
        fn read_u32(&mut self, _: u32, _: u64) -> u32 {
            0
        }
        fn write_u8(&mut self, _: u32, _: u8, _: u64) {}
        fn write_u16(&mut self, _: u32, _: u16, _: u64) {}
        fn write_u32(&mut self, _: u32, _: u32, _: u64) {}
        fn ram_base(&self) -> u32 {
            0x0C00_0000
        }
        fn ram(&self) -> &[u8] {
            &self.ram
        }
        fn ram_mut(&mut self) -> &mut [u8] {
            &mut self.ram
        }
        fn irl_level_at(&self, at: u64) -> u8 {
            if at >= self.deliver_at { 9 } else { 15 }
        }
        fn next_event_cycle(&self) -> u64 {
            self.deliver_at
        }
    }

    let mut bus = DeferredIrqBus { ram: vec![0; 0x2000], deliver_at: 120 };
    // 0x8C00_0000: SLEEP (0x001B)
    bus.ram[0..2].copy_from_slice(&0x001Bu16.to_le_bytes());
    // Handler at VBR + 0x600 (0x8C00_1600): MOV #7, R0; BRA -4; NOP
    for (i, &w) in [0xE007u16, 0xAFFE, 0x0009].iter().enumerate() {
        bus.ram[0x1600 + i * 2..0x1600 + i * 2 + 2].copy_from_slice(&w.to_le_bytes());
    }

    let mut cpu = Sh4::new();
    cpu.pc = 0x8C00_0000;
    cpu.vbr = 0x8C00_1000;
    cpu.set_sr(sr::MD); // BL=0, IMASK=0
    cpu.run(&mut bus, 2000);
    assert_eq!(cpu.r[0], 7, "SLEEP must wake at bus.next_event_cycle() and take IRQ");
    assert_eq!(cpu.onchip.intevt, 0x320); // IRL9 -> 0x200 + (9 << 5)
}

#[test]
fn fldi0_fldi1_succeed_when_fpscr_pr_is_set() {
    let setup = || {
        let mut bus = TestBus::new(0x0C00_0000, 0x2000);
        // 0x8C00_0000: FLDI0 FR3 (0xF38D); FLDI1 FR5 (0xF59D); BRA -2; NOP
        bus.load_program(0x0C00_0000, &[0xF38D, 0xF59D, 0xAFFE, 0x0009]);
        let mut cpu = Sh4::new();
        cpu.pc = 0x8C00_0000;
        cpu.vbr = 0x8C00_1000;
        cpu.set_sr(sr::MD);
        cpu.set_fpscr(fpscr::PR);
        cpu.fr[3] = 0xDEAD_BEEF;
        cpu.fr[5] = 0xCAFE_BABE;
        (cpu, bus)
    };

    let (mut step_cpu, mut step_bus) = setup();
    step_cpu.step(&mut step_bus);
    step_cpu.step(&mut step_bus);
    assert_eq!(step_cpu.onchip.expevt, 0, "FLDI0/FLDI1 must not raise illegal instruction");
    assert_eq!(step_cpu.fr[3], 0x0000_0000);
    assert_eq!(step_cpu.fr[5], 0x3F80_0000);

    let (mut run_cpu, mut run_bus) = setup();
    run_cpu.run(&mut run_bus, 16);
    assert_eq!(run_cpu.onchip.expevt, 0);
    assert_eq!(run_cpu.fr[3], 0x0000_0000);
    assert_eq!(run_cpu.fr[5], 0x3F80_0000);
}

#[test]
fn dmac_auto_request_rs4_runs_with_dmaor_ddt_and_sync_dmac_ordering() {
    struct SyncDmacBus {
        ram: Vec<u8>,
        pending_completed: bool,
        pending_sar: u32,
        writes: Vec<(usize, u32, u32)>,
    }
    impl Bus for SyncDmacBus {
        fn read_u8(&mut self, addr: u32, _: u64) -> u8 {
            self.ram[(addr & 0xFFFF) as usize]
        }
        fn read_u16(&mut self, addr: u32, _: u64) -> u16 {
            let o = (addr & 0xFFFF) as usize;
            u16::from_le_bytes([self.ram[o], self.ram[o + 1]])
        }
        fn read_u32(&mut self, addr: u32, _: u64) -> u32 {
            let o = (addr & 0xFFFF) as usize;
            u32::from_le_bytes(self.ram[o..o + 4].try_into().unwrap())
        }
        fn write_u8(&mut self, addr: u32, val: u8, _: u64) {
            self.ram[(addr & 0xFFFF) as usize] = val;
        }
        fn write_u16(&mut self, addr: u32, val: u16, _: u64) {
            let o = (addr & 0xFFFF) as usize;
            self.ram[o..o + 2].copy_from_slice(&val.to_le_bytes());
        }
        fn write_u32(&mut self, addr: u32, val: u32, _: u64) {
            let o = (addr & 0xFFFF) as usize;
            self.ram[o..o + 4].copy_from_slice(&val.to_le_bytes());
        }
        fn sync_dmac(&mut self, ch: usize, dmac: &mut crate::onchip::DmacChannel) {
            if ch == 2 && self.pending_completed {
                dmac.sar = self.pending_sar;
                dmac.dmatcr = 0;
                dmac.chcr |= DMAC_TE;
                self.pending_completed = false;
            }
        }
        fn on_dmac_write(&mut self, ch: usize, reg: u32, val: u32) {
            self.writes.push((ch, reg, val));
            if ch == 2 && reg == 0 {
                self.pending_sar = val;
            }
        }
    }

    let mut bus = SyncDmacBus {
        ram: vec![0; 0x1_0000],
        pending_completed: false,
        pending_sar: 0,
        writes: Vec::new(),
    };
    let mut cpu = Sh4::new();

    // 1. Auto-request DMAC2 (RS = 4) must execute internally even with DMAOR.DDT = 1.
    for i in 0..4u32 {
        bus.write_u32(0x0C00_1000 + i * 4, 0xCAFE_0000 + i, 0);
    }
    cpu.onchip_write(&mut bus, 0xFFA0_0040, 4, DMAOR_DME | DMAOR_DDT | 0x0200, 0);
    cpu.onchip_write(&mut bus, 0xFFA0_0020, 4, 0x0C00_1000, 0); // SAR2
    cpu.onchip_write(&mut bus, 0xFFA0_0024, 4, 0x0C00_2000, 0); // DAR2
    cpu.onchip_write(&mut bus, 0xFFA0_0028, 4, 4, 0); // DMATCR2
    // CHCR2: DM=inc (01), SM=inc (01), RS=4 (auto-request), TS=4B (011), DE=1
    let chcr_rs4 = (1 << 14) | (1 << 12) | (4 << 8) | (3 << 4) | DMAC_DE;
    cpu.onchip_write(&mut bus, 0xFFA0_002C, 4, chcr_rs4, 0);
    for i in 0..4u32 {
        assert_eq!(bus.read_u32(0x0C00_2000 + i * 4, 0), 0xCAFE_0000 + i);
    }
    assert_ne!(cpu.onchip.dmac[2].chcr & DMAC_TE, 0, "RS=4 must set TE under DMAOR.DDT=1");

    // 2. sync_dmac flushes deferred completion BEFORE guest reads/writes of DMAC2.
    cpu.onchip.dmac[2].sar = 0x8C01_0000;
    cpu.onchip.dmac[2].dmatcr = 8;
    cpu.onchip.dmac[2].chcr = DMAC_DE;
    bus.pending_completed = true;
    bus.pending_sar = 0x8C01_0040;
    assert_eq!(cpu.onchip_read(&mut bus, 0xFFA0_0020, 4, 0), 0x8C01_0040);
    assert!(!bus.pending_completed);
    assert_ne!(cpu.onchip.dmac[2].chcr & DMAC_TE, 0);

    // Writing a new SAR2 while a previous completion is pending must flush first, then store new SAR2.
    bus.pending_completed = true;
    bus.pending_sar = 0x8C01_0080;
    cpu.onchip_write(&mut bus, 0xFFA0_0020, 4, 0x8C05_0000, 0);
    assert!(!bus.pending_completed);
    assert_eq!(cpu.onchip.dmac[2].sar, 0x8C05_0000);
    assert_eq!(bus.pending_sar, 0x8C05_0000);
}
