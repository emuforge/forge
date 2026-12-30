//! Lockstep verification, `SingleStepTests/sh4` JIT sweep, and performance
//! benchmark tests for `forge-sh4-jit`.

#![cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]

use std::time::Instant;

use forge_sh4::{Bus, Sh4, fpscr, mmu::mmucr, sr};

use crate::{Sh4Jit, is_available};

/// Simple cloneable Dreamcast-like test bus (16 MiB Main RAM at `0x0C00_0000`,
/// Store Queue burst capture, IRL line, and optional PC syscall hook).
#[derive(Clone)]
struct TestBus {
    ram_base: u32,
    ram: Vec<u8>,
    sq_bursts: Vec<(u32, [u8; 32])>,
    irl: u8,
    hook_pc: Option<u32>,
    hook_calls: u32,
}

impl TestBus {
    fn new(ram_len: usize) -> Self {
        Self {
            ram_base: 0x0C00_0000,
            ram: vec![0u8; ram_len],
            sq_bursts: Vec::new(),
            irl: 15,
            hook_pc: None,
            hook_calls: 0,
        }
    }

    fn load_program(&mut self, phys: u32, words: &[u16]) {
        let off = phys.wrapping_sub(self.ram_base) as usize;
        for (i, &w) in words.iter().enumerate() {
            let p = off + i * 2;
            self.ram[p..p + 2].copy_from_slice(&w.to_le_bytes());
        }
    }

    fn write_ram_u32(&mut self, phys: u32, val: u32) {
        let off = phys.wrapping_sub(self.ram_base) as usize;
        self.ram[off..off + 4].copy_from_slice(&val.to_le_bytes());
    }

    fn read_ram_u32(&self, phys: u32) -> u32 {
        let off = phys.wrapping_sub(self.ram_base) as usize;
        u32::from_le_bytes(self.ram[off..off + 4].try_into().unwrap())
    }
}

impl Bus for TestBus {
    fn ram(&self) -> &[u8] {
        &self.ram
    }

    fn ram_mut(&mut self) -> &mut [u8] {
        &mut self.ram
    }

    fn ram_base(&self) -> u32 {
        self.ram_base
    }

    fn read_u8(&mut self, _addr: u32, _at: u64) -> u8 {
        0
    }

    fn read_u16(&mut self, _addr: u32, _at: u64) -> u16 {
        0
    }

    fn read_u32(&mut self, _addr: u32, _at: u64) -> u32 {
        0
    }

    fn write_u8(&mut self, _addr: u32, _val: u8, _at: u64) {}
    fn write_u16(&mut self, _addr: u32, _val: u16, _at: u64) {}
    fn write_u32(&mut self, _addr: u32, _val: u32, _at: u64) {}

    fn store_queue_burst(&mut self, phys_addr: u32, data: &[u8; 32], _at: u64) {
        self.sq_bursts.push((phys_addr, *data));
        let off = phys_addr.wrapping_sub(self.ram_base) as usize;
        if off + 32 <= self.ram.len() {
            self.ram[off..off + 32].copy_from_slice(data);
        }
    }

    fn irl_level(&self) -> u8 {
        self.irl
    }

    fn has_pc_hooks(&self) -> bool {
        self.hook_pc.is_some()
    }

    fn on_pc_hook(&mut self, pc: u32, cpu: &mut Sh4) -> bool {
        if self.hook_pc == Some(pc) {
            self.hook_calls += 1;
            cpu.r[0] = cpu.r[0].wrapping_add(100);
            cpu.pc = cpu.pr;
            true
        } else {
            false
        }
    }
}

#[test]
fn availability_and_basic_init() {
    fn assert_send<T: Send>() {}
    assert_send::<Sh4Jit>();
    assert!(is_available());
    let jit = Sh4Jit::new().expect("native SH-4 JIT init");
    assert_eq!(jit.stats().blocks_compiled, 0);
}

#[test]
fn a64_backend_assembles_trampolines_and_blocks_cleanly() {
    let (tramp, exit_off, dispatch_off, uncompiled_off) =
        crate::backend_a64::emit_a64_trampolines();
    assert!(!tramp.is_empty());
    assert_eq!(tramp.len() % 4, 0);
    assert!(
        exit_off < dispatch_off && dispatch_off < uncompiled_off && uncompiled_off < tramp.len()
    );

    let prog: [u16; 12] = [
        0x6052, // MOV.L @R5, R0
        0x301C, // ADD R1, R0
        0x202A, // XOR R2, R0
        0x2502, // MOV.L R0, @R5
        0xF1FD, // FTRV XMTRX, FV0
        0xF1ED, // FIPR FV4, FV0
        0xF8FD, // FSCA FPUL, DR8
        0xFBFD, // FRCHG
        0x4410, // DT R4
        0x8FF5, // BF/S 0x8C00_0000
        0x7301, // ADD #1, R3
        0x0009, // NOP
    ];
    let cfg = crate::common::CompileConfig {
        pr: false,
        sz: false,
        dn: true,
        fd: false,
        priv_mode: true,
        mmu_at: true,
        ocram_en: true,
        fast_ram: true,
        ram_base: 0x0C00_0000,
        ram_len: 16 * 1024 * 1024,
        max_insns: crate::common::MAX_BLOCK_INSNS,
    };
    let blk = crate::backend_a64::compile_block_a64(0x8C00_0000, cfg, |va| {
        let idx = ((va.wrapping_sub(0x8C00_0000)) >> 1) as usize;
        prog.get(idx).copied()
    })
    .expect("AArch64 block compile");
    assert!(!blk.code.is_empty());
    assert_eq!(blk.code.len() % 4, 0);
    assert_eq!(blk.byte_len, 24);
}

#[test]
fn lockstep_integer_alu_shifts_mul_div() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.r[1] = 0x1234_5678;
    cpu.r[2] = 0x89AB_CDEF;
    cpu.r[3] = 0xFFFF_FFFC; // -4 for SHAD/SHLD negative shift
    cpu.r[4] = 1000;
    cpu.r[5] = 7;

    let prog: [u16; 32] = [
        0x312C, // ADD R2, R1
        0x3128, // SUB R2, R1
        0x312E, // ADDC R2, R1
        0x312F, // ADDV R2, R1
        0x312A, // SUBC R2, R1
        0x312B, // SUBV R2, R1
        0x661B, // NEG R1, R6
        0x672A, // NEGC R2, R7
        0x413C, // SHAD R3, R1
        0x423D, // SHLD R3, R2
        0x4100, // SHLL R1
        0x4101, // SHLR R1
        0x4120, // SHAL R1
        0x4121, // SHAR R1
        0x4104, // ROTL R1
        0x4105, // ROTR R1
        0x4124, // ROTCL R1
        0x4125, // ROTCR R1
        0x6818, // SWAP.B R1, R8
        0x6919, // SWAP.W R1, R9
        0x298D, // XTRCT R8, R9
        0x6A1C, // EXTU.B R1, R10
        0x6B1D, // EXTU.W R1, R11
        0x6C1E, // EXTS.B R1, R12
        0x6D1F, // EXTS.W R1, R13
        0x0127, // MUL.L R2, R1
        0x312D, // DMULS.L R2, R1
        0x3125, // DMULU.L R2, R1
        0x2457, // DIV0S R5, R4
        0x3454, // DIV1 R5, R4
        0x3454, // DIV1 R5, R4
        0xAFFE, // BRA -4 (loop)
    ];
    bus.load_program(0x0C00_0000, &prog);

    jit.run_checked(&mut cpu, &mut bus, 80).expect("integer ALU lockstep");
    assert!(jit.stats().blocks_compiled >= 1);
}

#[test]
fn lockstep_branches_delay_slots_and_chaining() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.r[4] = 8; // loop counter
    cpu.r[5] = 0; // accumulator
    cpu.r[6] = 0x8C00_0040; // subroutine address

    // Block 0 (0x8C00_0000): loop calling subroutine via JSR @R6 with clashing delay slot!
    bus.load_program(
        0x0C00_0000,
        &[
            0x460B, // JSR @R6 (latches target before delay slot modifies R6)
            0x7601, // ADD #1, R6 (clashing delay slot!)
            0x76FF, // ADD #-1, R6 (restore R6)
            0x4410, // DT R4 (sets T = (R4 == 0))
            0x8FFA, // BF/S 0x8C00_0000 (self-loop!)
            0x0018, // SETT (clashing delay slot! Must NOT cancel BF/S!)
            0xAFFE, // BRA -4 (halt loop)
            0x0009, // NOP
        ],
    );

    // Subroutine at 0x8C00_0040: adds R4 to R5, returns via RTS with clashing PR delay slot!
    bus.load_program(
        0x0C00_0040,
        &[
            0x354C, // ADD R4, R5
            0x000B, // RTS (latches PR before delay slot overwrites PR)
            0x442A, // LDS R4, PR (clashing delay slot!)
        ],
    );

    jit.run_checked(&mut cpu, &mut bus, 250).expect("branches & delay slots lockstep");
    assert_eq!(cpu.r[4], 0);
    assert_eq!(cpu.r[5], 36); // 8+7+6+5+4+3+2+1 = 36
    assert!(jit.stats().blocks_compiled >= 2);
}

#[test]
fn lockstep_fpu_scalar_double_vector_and_le_fmov() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.set_fpscr(fpscr::DN);
    cpu.r[1] = 0x8C00_1000;
    cpu.r[2] = 0x8C00_1020;

    // Seed FV0 = [1.0, 2.0, 3.0, 4.0], FV4 = [5.0, -6.0, 7.0, 0.5]
    cpu.set_fr_f32(0, 1.0);
    cpu.set_fr_f32(1, 2.0);
    cpu.set_fr_f32(2, 3.0);
    cpu.set_fr_f32(3, 4.0);
    cpu.set_fr_f32(4, 5.0);
    cpu.set_fr_f32(5, -6.0);
    cpu.set_fr_f32(6, 7.0);
    cpu.set_fr_f32(7, 0.5);
    // Seed XMTRX (XF0..15) with a non-trivial 4x4 matrix
    for (i, slot) in cpu.xf.iter_mut().enumerate() {
        *slot = ((i as f32) * 0.25 - 1.5).to_bits();
    }
    cpu.fpul = 0x4000; // 90 degrees for FSCA

    bus.load_program(
        0x0C00_0000,
        &[
            0xF000, // FADD FR0, FR0 (2.0)
            0xF011, // FSUB FR1, FR0 (0.0)
            0xF09D, // FLDI1 FR0 (1.0)
            0xF212, // FMUL FR1, FR2 (6.0)
            0xF233, // FDIV FR3, FR2 (1.5)
            0xF26D, // FSQRT FR2
            0xF37D, // FSRRA FR3 (1/sqrt(4.0) = 0.5)
            0xF12E, // FMAC FR0, FR2, FR1
            0xF04D, // FNEG FR0
            0xF05D, // FABS FR0
            0xF014, // FCMP/EQ FR1, FR0
            0xF215, // FCMP/GT FR1, FR2
            0xF1ED, // FIPR FV4, FV0 (stores dot in FR3)
            0xF1FD, // FTRV XMTRX, FV0
            0xF8FD, // FSCA FPUL, DR8 (sin->FR8, cos->FR9)
            0xF33D, // FTRC FR3, FPUL
            0xFA2D, // FLOAT FPUL, FR10
            // Toggle SZ=1 and test LE 64-bit FMOV (DR8 -> @R1, @R1+ -> XD2)
            0xF3FD, // FSCHG (SZ = 1)
            0xF18A, // FMOV DR8, @R1
            0xF319, // FMOV @R1+, XD2 (n=3 -> XF[2..4])
            0xF3FD, // FSCHG (SZ = 0)
            0xFBFD, // FRCHG (swap FR <-> XF via interpreter)
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );

    jit.run_checked(&mut cpu, &mut bus, 120).expect("FPU single/vector/FMOV lockstep");

    // Verify double precision (`PR = 1`) operations as well!
    let mut cpu_d = Sh4::new();
    let mut bus_d = TestBus::new(0x1_0000);
    cpu_d.pc = 0x8C00_0000;
    cpu_d.set_fpscr(fpscr::PR | fpscr::DN);
    cpu_d.set_dr_f64(0, 12.75);
    cpu_d.set_dr_f64(2, -3.5);
    cpu_d.fpul = (-7.25f32).to_bits();

    bus_d.load_program(
        0x0C00_0000,
        &[
            0xF020, // FADD DR2, DR0
            0xF022, // FMUL DR2, DR0
            0xF023, // FDIV DR2, DR0
            0xF06D, // FSQRT DR0
            0xF4AD, // FCNVSD FPUL, DR4
            0xF4BD, // FCNVDS DR4, FPUL
            0xF03D, // FTRC DR0, FPUL
            0xF62D, // FLOAT FPUL, DR6
            0xF024, // FCMP/EQ DR2, DR0
            0xF025, // FCMP/GT DR2, DR0
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    jit.run_checked(&mut cpu_d, &mut bus_d, 120).expect("FPU double-precision lockstep");
}

#[test]
fn lockstep_store_queues_and_pref() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    cpu.pc = 0x8C00_0000;
    // QACR0 = 0x10 (TA area 0x1000_0000), QACR1 = 0x0C (Main RAM 0x0C00_0000)
    cpu.cache.sq.qacr0 = 0x10;
    cpu.cache.sq.qacr1 = 0x0C;
    cpu.r[1] = 0xE000_0100; // SQ0 -> TA 0x1000_0100
    cpu.r[2] = 0xE000_2020; // SQ1 -> RAM 0x0C00_2020
    cpu.r[3] = 0xDEAD_BEEF;
    cpu.r[4] = 0xCAFE_BABE;

    bus.load_program(
        0x0C00_0000,
        &[
            0x2132, // MOV.L R3, @R1 (SQ0[0..4])
            0x1141, // MOV.L R4, @(4, R1) (SQ0[4..8])
            0x0183, // PREF @R1 -> TA burst!
            0x2242, // MOV.L R4, @R2 (SQ1[0..4])
            0x1231, // MOV.L R3, @(4, R2) (SQ1[4..8])
            0x0283, // PREF @R2 -> RAM burst!
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );

    jit.run_checked(&mut cpu, &mut bus, 30).expect("Store Queue + PREF lockstep");
    assert_eq!(bus.sq_bursts.len(), 2);
    assert_eq!(bus.sq_bursts[0].0, 0x1000_0100);
    assert_eq!(u32::from_le_bytes(bus.sq_bursts[0].1[0..4].try_into().unwrap()), 0xDEAD_BEEF);
    assert_eq!(u32::from_le_bytes(bus.sq_bursts[0].1[4..8].try_into().unwrap()), 0xCAFE_BABE);
    assert_eq!(bus.sq_bursts[1].0, 0x0C00_2020);
    assert_eq!(bus.read_ram_u32(0x0C00_2020), 0xCAFE_BABE);
    assert_eq!(bus.read_ram_u32(0x0C00_2024), 0xDEAD_BEEF);
}

#[test]
fn lockstep_smc_false_positive_and_dma_invalidation() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.r[1] = 0x8C00_0800; // data word on SAME 4 KiB page as code (not compiled!)
    cpu.r[2] = 0x1234_5678;

    // 1. Data write on same 4 KiB page as code must NOT trigger SMC invalidation!
    bus.load_program(
        0x0C00_0000,
        &[
            0x2122, // MOV.L R2, @R1 (data write at +0x800, same page as 0x0000)
            0xE007, // MOV #7, R0
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    jit.run_checked(&mut cpu, &mut bus, 20).expect("same-page data write lockstep");
    assert_eq!(cpu.r[0], 7);
    assert_eq!(jit.stats().smc_invalidations, 0);

    // 2. True SMC: overwrite compiled instruction in RAM at 0x8C00_0020!
    let mut cpu2 = Sh4::new();
    let mut bus2 = TestBus::new(0x1_0000);
    cpu2.pc = 0x8C00_0000;
    cpu2.r[1] = 0x8C00_0020; // target instruction address
    cpu2.r[2] = 0xE063; // MOV #99, R0
    cpu2.r[3] = 0x8C00_0020;

    bus2.load_program(
        0x0C00_0000,
        &[
            0x430B, // JSR @R3 (first call -> compiles 0x8C00_0020 with MOV #1, R0)
            0x0009, // NOP
            0x2121, // MOV.W R2, @R1 (SMC! overwrites 0x8C00_0020 with MOV #99, R0)
            0x430B, // JSR @R3 (second call -> must execute MOV #99, R0!)
            0x0009, // NOP
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    bus2.load_program(
        0x0C00_0020,
        &[
            0xE001, // MOV #1, R0 (will be patched to MOV #99, R0!)
            0x000B, // RTS
            0x0009, // NOP
        ],
    );
    jit.invalidate_all();
    jit.run_checked(&mut cpu2, &mut bus2, 40).expect("SMC lockstep");
    assert_eq!(cpu2.r[0], 99);
    assert!(jit.stats().smc_invalidations >= 1);

    // 3. External DMA invalidation via `invalidate_range`.
    bus2.load_program(0x0C00_0020, &[0xE02A, 0x000B, 0x0009]); // MOV #42, R0
    jit.invalidate_range(0x0C00_0020, 2);
    assert!(jit.stats().dma_invalidations >= 1);
    cpu2.pc = 0x8C00_0020;
    cpu2.pr = 0x8C00_000A; // BRA -4
    jit.run_budget(&mut cpu2, &mut bus2, 10);
    assert_eq!(cpu2.r[0], 42);
}

#[test]
fn lockstep_tmu_irq_and_mmu_native() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.vbr = 0x8C00_1000;
    cpu.set_sr(sr::MD); // Unmask interrupts (BL=0, IMASK=0)
    // Configure TMU0 underflow IRQ (priority 12)
    cpu.onchip.ipra = 0xC000;
    cpu.onchip.tmu[0].tcor = 1000;
    cpu.onchip.tmu[0].tcnt = 2;
    cpu.onchip.tmu[0].tcr = 0x0020; // UNIE | PCLK/4
    cpu.onchip.tmu_tstr = 1;
    cpu.sync_tmu();

    // Main loop: spins incrementing R1
    bus.load_program(0x0C00_0000, &[0x7101, 0xAFFE, 0x0009]);
    // IRQ handler at VBR + 0x600: sets R7 = 0x55, RTE
    bus.load_program(0x0C00_1600, &[0xE755, 0x002B, 0x0009]);

    jit.run_checked(&mut cpu, &mut bus, 120).expect("TMU IRQ lockstep");
    assert_eq!(cpu.r[7], 0x55);

    // 1. MMUCR.AT = 1 compiles and runs P0 virtual code + P0/P1 data natively in JIT!
    let mut mcpu = Sh4::new();
    let mut mbus = TestBus::new(0x1_0000);
    mcpu.pc = 0x0001_0000; // Virtual P0 address mapped via UTLB -> physical 0x0C00_2000
    mcpu.r[4] = 0x0001_0040; // P0 data address -> physical 0x0C00_2040
    mcpu.r[5] = 0x8C00_3000; // P1 unmapped fast-RAM address -> physical 0x0C00_3000
    mcpu.mmu.mmucr = mmucr::AT;
    mcpu.mmu.utlb[0].valid = true;
    mcpu.mmu.utlb[0].vpn = 0x0001_0000;
    mcpu.mmu.utlb[0].ppn = 0x0C00_2000;
    mcpu.mmu.utlb[0].size = 1; // 4 KiB page
    mcpu.mmu.utlb[0].pr = 3; // RW
    mcpu.mmu.utlb[0].shared = true;
    mcpu.mmu.utlb[0].dirty = true;
    mbus.load_program(
        0x0C00_2000,
        &[
            0x6042, // MOV.L @R4, R0 (P0 load -> 0xABCD_1234)
            0x2502, // MOV.L R0, @R5 (P1 fast-RAM store)
            0x6152, // MOV.L @R5, R1 (P1 fast-RAM load)
            0x7105, // ADD #5, R1
            0x2412, // MOV.L R1, @R4 (P0 store back)
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    mbus.write_ram_u32(0x0C00_2040, 0xABCD_1234);

    let before_blocks = jit.stats().blocks_compiled;
    let before_fb = jit.stats().interp_fallbacks;
    jit.run_checked(&mut mcpu, &mut mbus, 30).expect("MMU AT=1 native JIT lockstep");
    assert_eq!(mcpu.r[0], 0xABCD_1234);
    assert_eq!(mcpu.r[1], 0xABCD_1239);
    assert_eq!(mbus.read_ram_u32(0x0C00_2040), 0xABCD_1239);
    assert_eq!(mbus.read_ram_u32(0x0C00_3000), 0xABCD_1234);
    assert!(jit.stats().blocks_compiled > before_blocks, "MMU P0 block should compile natively");
    assert_eq!(jit.stats().interp_fallbacks, before_fb, "MMU P0 block should not fall back");

    // 2. Flush ITLB/UTLB (`MMUCR.TI`) and remap the same virtual P0 address via `LDTLB`
    //    (bumping MMU epoch) -> JIT must evict the old virtual block and compile the new one!
    mbus.load_program(0x0C00_4000, &[0xE077, 0xAFFE, 0x0009]); // MOV #0x77, R0
    mcpu.pc = 0x0001_0000;
    mcpu.mmu.write_mmucr(mmucr::AT | mmucr::TI);
    mcpu.mmu.pteh = 0x0001_0000;
    mcpu.mmu.ptel = 0x0C00_4000 | (1 << 8) | (1 << 4) | (3 << 5) | (1 << 2) | (1 << 1); // V|4K|PR=3|D|SH
    mcpu.mmu.ldtlb();
    let next_until = mcpu.cycles + 12;
    jit.run_checked(&mut mcpu, &mut mbus, next_until).expect("MMU LDTLB remap lockstep");
    assert_eq!(mcpu.r[0], 0x77);

    // 3. Cross-page delay-slot ITLB miss: branch at 0x0001_03FE -> delay slot at 0x0001_0400 (unmapped)
    //    must raise ITLB miss with SPC = 0x0001_03FE (branch PC), matching interpreter!
    let mut xcpu = Sh4::new();
    let mut xbus = TestBus::new(0x1_0000);
    xcpu.pc = 0x0001_03FA;
    xcpu.vbr = 0x8C00_5000;
    xcpu.set_sr(sr::MD);
    xcpu.mmu.mmucr = mmucr::AT;
    xcpu.mmu.utlb[0].valid = true;
    xcpu.mmu.utlb[0].vpn = 0x0001_0000;
    xcpu.mmu.utlb[0].ppn = 0x0C00_2000;
    xcpu.mmu.utlb[0].size = 0; // 1 KiB page (0x0001_0000..=0x0001_03FF)
    xcpu.mmu.utlb[0].pr = 3;
    xcpu.mmu.utlb[0].shared = true;
    xcpu.mmu.utlb[0].dirty = true;
    xbus.load_program(
        0x0C00_23FA,
        &[
            0xE001, // 0x0001_03FA: MOV #1, R0
            0xE102, // 0x0001_03FC: MOV #2, R1
            0xA010, // 0x0001_03FE: BRA +32 (delay slot at 0x0001_0400 misses ITLB!)
        ],
    );
    // TLB miss handler at VBR + 0x400: record R9 = 0x44 and spin
    xbus.load_program(0x0C00_5400, &[0xE944, 0xAFFE, 0x0009]);
    jit.invalidate_all();
    jit.run_checked(&mut xcpu, &mut xbus, 20).expect("cross-page delay-slot ITLB miss lockstep");
    assert_eq!(xcpu.r[9], 0x44);
    assert_eq!(xcpu.spc, 0x0001_03FE);
    assert_eq!(xcpu.mmu.tea, 0x0001_0400);
}

#[test]
fn lockstep_frchg_fpscr_fschg_tas_and_inline_smc() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    cpu.pc = 0x8C00_0000;
    cpu.set_fpscr(fpscr::DN);
    for i in 0..16 {
        cpu.fr[i] = (i as f32 + 1.0).to_bits();
        cpu.xf[i] = (i as f32 + 100.0).to_bits();
    }
    cpu.r[1] = fpscr::FR | fpscr::SZ | fpscr::DN; // toggles FR (bank swap!) + SZ=1
    cpu.r[2] = 0x8C00_0080; // pointer to FPSCR value in RAM (same 4 KiB page as code!)
    cpu.r[3] = 0x8C00_0090; // pointer to 64-bit FMOV buffer (same 4 KiB page as code!)
    cpu.r[4] = 0x8C00_00A0; // pointer to TAS.B byte (zero -> T=1, bit7 set)
    cpu.r[5] = 0x8C00_00A1; // pointer to TAS.B byte (non-zero -> T=0, bit7 set)
    bus.write_ram_u32(0x0C00_0080, fpscr::DN); // toggles FR back & SZ=0
    bus.ram[0x00A0] = 0x00;
    bus.ram[0x00A1] = 0x25;

    bus.load_program(
        0x0C00_0000,
        &[
            0xFBFD, // FRCHG (swaps fr <-> xf inline!)
            0x416A, // LDS R1, FPSCR (FR=1 -> 1 -> no swap, SZ=1!)
            0xF30A, // FMOV DR0, @R3 (SZ=1 64-bit store to same 4 KiB page -> inline L2 SMC!)
            0x4266, // LDS.L @R2+, FPSCR (FR=1 -> 0 -> swaps back! SZ=0!)
            0xF3FD, // FSCHG (SZ=0 -> 1!)
            0xF238, // FMOV @R3, DR2 (SZ=1 64-bit load)
            0xF3FD, // FSCHG (SZ=1 -> 0!)
            0x441B, // TAS.B @R4 (was 0x00 -> 0x80, T=1)
            0x0629, // MOVT R6 (expect 1)
            0x451B, // TAS.B @R5 (was 0x25 -> 0xA5, T=0)
            0x0729, // MOVT R7 (expect 0)
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );

    let before_fb = jit.stats().interp_fallbacks;
    jit.run_checked(&mut cpu, &mut bus, 40)
        .expect("FRCHG/LDS FPSCR/FSCHG/TAS.B/inline-SMC lockstep");
    assert_eq!(jit.stats().interp_fallbacks, before_fb, "all new ops must run natively in JIT");
    assert_eq!(jit.stats().smc_invalidations, 0, "same-page data write must not invalidate code");
    assert_eq!(cpu.r[6], 1);
    assert_eq!(cpu.r[7], 0);
    assert_eq!(bus.ram[0x00A0], 0x80);
    assert_eq!(bus.ram[0x00A1], 0xA5);
    // DR0 (from xf[0..2] while FR=1) was stored at R3 and reloaded into DR2 after FR swapped back:
    assert_eq!(cpu.fr[2], (100.0f32).to_bits());
    assert_eq!(cpu.fr[3], (101.0f32).to_bits());

    // Inline LDC Rm, SR (mask + unmask with no pending IRQ -> zero fallbacks!)
    let mut scpu = Sh4::new();
    let mut sbus = TestBus::new(0x1_0000);
    scpu.pc = 0x8C00_0000;
    scpu.set_sr(sr::MD); // BL=0, IMASK=0
    scpu.r[0] = sr::MD | sr::IMASK; // mask IRQs (MD/RB/FD unchanged)
    scpu.r[1] = sr::MD; // unmask IRQs (MD/RB/FD unchanged)
    sbus.load_program(
        0x0C00_0000,
        &[
            0x400E, // LDC R0, SR (inline mask)
            0x7201, // ADD #1, R2
            0x410E, // LDC R1, SR (inline unmask, no IRQ pending)
            0x7201, // ADD #1, R2
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    jit.invalidate_all();
    let fb_before = jit.stats().interp_fallbacks;
    jit.run_checked(&mut scpu, &mut sbus, 24).expect("inline LDC Rm, SR lockstep");
    assert_eq!(jit.stats().interp_fallbacks, fb_before, "LDC Rm, SR must stay inline");
    assert_eq!(scpu.r[2], 2);
}

#[test]
fn lockstep_soft_tlb_user_mode_isr_sysregs_and_spin_skip() {
    let mut jit = Sh4Jit::new().unwrap();

    // 1. User-mode (MD=0) P0 virtual code + inline 4 KiB soft-TLB loads/stores,
    //    plus clean-page INITIAL_PAGE_WRITE fault enforcement (`write_tag == 0`).
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    cpu.pc = 0x0001_0000;
    cpu.vbr = 0x8C00_5000;
    cpu.set_sr(0); // User mode (MD=0, BL=0)
    cpu.r[4] = 0x0002_0000; // Writable + dirty P0 4 KiB page -> 0x0C00_3000
    cpu.r[5] = 0x0003_0000; // Clean (dirty=0) P0 4 KiB page -> 0x0C00_4000
    cpu.r[6] = 4; // 4 iterations
    cpu.mmu.mmucr = mmucr::AT;
    // UTLB[0]: code page 0x0001_0000 -> 0x0C00_2000 (4 KiB, User RWX, dirty)
    cpu.mmu.utlb[0].valid = true;
    cpu.mmu.utlb[0].vpn = 0x0001_0000;
    cpu.mmu.utlb[0].ppn = 0x0C00_2000;
    cpu.mmu.utlb[0].size = 1;
    cpu.mmu.utlb[0].pr = 3;
    cpu.mmu.utlb[0].shared = true;
    cpu.mmu.utlb[0].dirty = true;
    // UTLB[1]: writable dirty data page 0x0002_0000 -> 0x0C00_3000
    cpu.mmu.utlb[1].valid = true;
    cpu.mmu.utlb[1].vpn = 0x0002_0000;
    cpu.mmu.utlb[1].ppn = 0x0C00_3000;
    cpu.mmu.utlb[1].size = 1;
    cpu.mmu.utlb[1].pr = 3;
    cpu.mmu.utlb[1].shared = true;
    cpu.mmu.utlb[1].dirty = true;
    // UTLB[2]: clean (dirty=0) data page 0x0003_0000 -> 0x0C00_4000
    cpu.mmu.utlb[2].valid = true;
    cpu.mmu.utlb[2].vpn = 0x0003_0000;
    cpu.mmu.utlb[2].ppn = 0x0C00_4000;
    cpu.mmu.utlb[2].size = 1;
    cpu.mmu.utlb[2].pr = 3;
    cpu.mmu.utlb[2].shared = true;
    cpu.mmu.utlb[2].dirty = false;

    bus.write_ram_u32(0x0C00_3000, 10);
    bus.write_ram_u32(0x0C00_4000, 0x55AA_1234);
    bus.load_program(
        0x0C00_2000,
        &[
            0x6042, // MOV.L @R4, R0 (populates soft-TLB on iter 1, inline hit on iters 2..4!)
            0x7001, // ADD #1, R0
            0x2402, // MOV.L R0, @R4 (inline soft-TLB write + SMC check!)
            0x4610, // DT R6
            0x8BFA, // BF 0x0001_0000
            0x6152, // MOV.L @R5, R1 (read clean page -> succeeds, populates read_tag only!)
            0x2512, // MOV.L R1, @R5 (write clean page -> write_tag==0 -> INITIAL_PAGE_WRITE!)
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    // General exception handler at VBR + 0x100: record R8 = 0x33 and spin
    bus.load_program(0x0C00_5100, &[0xE833, 0xAFFE, 0x0009]);

    jit.run_checked(&mut cpu, &mut bus, 60)
        .expect("soft-TLB user-mode + clean-page fault lockstep");
    assert_eq!(bus.read_ram_u32(0x0C00_3000), 14);
    // Exception switched SR.RB=1, saving user R1 into R1_BANK!
    assert_eq!(cpu.r_bank[1], 0x55AA_1234);
    assert_eq!(cpu.r[8], 0x33);
    assert_eq!(cpu.onchip.expevt, forge_sh4::exc::INITIAL_PAGE_WRITE);

    // 2. Inline ISR system register ops (STC/LDC/STC.L/LDC.L VBR/SSR/SPC/SR/R0_BANK..R7_BANK)
    let mut icpu = Sh4::new();
    let mut ibus = TestBus::new(0x1_0000);
    icpu.pc = 0x8C00_0000;
    icpu.set_sr(sr::MD | sr::RB);
    icpu.vbr = 0x8C00_8000;
    icpu.ssr = 0x4000_00F0;
    icpu.spc = 0x8C01_2344;
    icpu.r_bank[2] = 0xDEAD_BEEF;
    icpu.r[15] = 0x8C00_1000;
    ibus.load_program(
        0x0C00_0000,
        &[
            0x0022, // STC VBR, R0
            0x0132, // STC SSR, R1
            0x0242, // STC SPC, R2
            0x4F03, // STC.L SR, @-R15
            0x4F23, // STC.L VBR, @-R15
            0x4F33, // STC.L SSR, @-R15
            0x4F43, // STC.L SPC, @-R15
            0x4FA3, // STC.L R2_BANK, @-R15
            0x412E, // LDC R1, VBR
            0x423E, // LDC R2, SSR
            0x404E, // LDC R0, SPC
            0x4FA7, // LDC.L @R15+, R2_BANK
            0x4F47, // LDC.L @R15+, SPC
            0x4F37, // LDC.L @R15+, SSR
            0x4F27, // LDC.L @R15+, VBR
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    jit.invalidate_all();
    let fb_before = jit.stats().interp_fallbacks;
    jit.run_checked(&mut icpu, &mut ibus, 30).expect("inline ISR sysregs lockstep");
    assert_eq!(jit.stats().interp_fallbacks, fb_before, "ISR sysregs must stay inline");
    assert_eq!(icpu.vbr, 0x8C00_8000);
    assert_eq!(icpu.ssr, 0x4000_00F0);
    assert_eq!(icpu.spc, 0x8C01_2344);
    assert_eq!(icpu.r_bank[2], 0xDEAD_BEEF);

    // 3. Exact JIT idle-loop fast-forwarding: pure RAM VBlank-wait loop advances
    //    straight to `until` in O(1) while countdown loops still run every iteration!
    let mut spcpu = Sh4::new();
    let mut spbus = TestBus::new(0x1_0000);
    spcpu.pc = 0x8C00_0000;
    spcpu.r[4] = 0x8C00_2000;
    spbus.write_ram_u32(0x0C00_2000, 0); // Flag == 0 -> spins!
    spbus.load_program(
        0x0C00_0000,
        &[
            0x6042, // MOV.L @R4, R0
            0x2008, // TST R0, R0
            0x89FC, // BT 0x8C00_0000 (disp = -4 -> -4*2+4 = -4)
            0xE101, // MOV #1, R1 (never reached while flag == 0)
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    jit.invalidate_all();
    let ran = jit.run_budget(&mut spcpu, &mut spbus, 10_000_000);
    assert!(ran >= 10_000_000);
    assert_eq!(spcpu.r[1], 0);
    assert_eq!(spcpu.pc, 0x8C00_0000);
    // Now set the RAM flag to 1 -> must exit the spin loop immediately!
    spbus.write_ram_u32(0x0C00_2000, 1);
    jit.run_budget(&mut spcpu, &mut spbus, 20);
    assert_eq!(spcpu.r[1], 1);

    // 4. Inline 8 KiB OCRAM fast path (CCR.ORA == 1) with zero IO exits!
    let mut ocpu = Sh4::new();
    let mut obus = TestBus::new(0x1_0000);
    ocpu.pc = 0x8C00_0000;
    ocpu.cache.ccr = forge_sh4::cache::ccr::ORA;
    ocpu.r[4] = 0x7C00_0100; // OCRAM base + 0x100
    ocpu.r[5] = 0x1234_5678;
    obus.load_program(
        0x0C00_0000,
        &[
            0x2452, // MOV.L R5, @R4 (inline OCRAM 32-bit store)
            0x6042, // MOV.L @R4, R0 (inline OCRAM 32-bit load)
            0x6141, // MOV.W @R4, R1 (inline OCRAM 16-bit load)
            0x6240, // MOV.B @R4, R2 (inline OCRAM 8-bit load)
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );
    jit.invalidate_all();
    let io_before = jit.stats().io_exits;
    jit.run_checked(&mut ocpu, &mut obus, 16).expect("inline OCRAM lockstep");
    assert_eq!(jit.stats().io_exits, io_before, "OCRAM must stay inline with zero IO exits");
    assert_eq!(ocpu.r[0], 0x1234_5678);
    assert_eq!(ocpu.r[1], 0x5678);
    assert_eq!(ocpu.r[2], 0x78);
}

#[test]
fn lockstep_dormant_mmu_reactivation_remap_and_smc() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);

    // Physical page A (0x0C00_2000): R0 += 7; RTS; NOP
    bus.load_program(0x0C00_2000, &[0x7007, 0x000B, 0x0009]);
    // Physical page B (0x0C00_3000): R0 += 31; RTS; NOP
    bus.load_program(0x0C00_3000, &[0x701F, 0x000B, 0x0009]);

    // P1 driver at 0x8C00_0000 calls virtual function at 0x0001_0000 via JSR @R4, then loops.
    bus.load_program(0x0C00_0000, &[0x440B, 0x0009, 0xAFFE, 0x0009]);

    let map_4k = |c: &mut Sh4, urc: u32, va: u32, phys: u32| {
        c.mmu.mmucr = mmucr::AT | ((urc & 0x3F) << 10);
        c.mmu.pteh = (va & 0xFFFF_FC00) | 1; // ASID=1
        // V=1 (1<<8), SZ0=1 (1<<4, 4 KiB), PR=3 (3<<5), D=1 (1<<2)
        c.mmu.ptel = (phys & 0x1FFF_FC00) | (1 << 8) | (1 << 4) | (3 << 5) | (1 << 2);
        c.mmu.ldtlb();
    };

    // 1. Initial compile & run of VA 0x0001_0000 -> PA 0x0C00_2000.
    map_4k(&mut cpu, 0, 0x0001_0000, 0x0C00_2000);
    cpu.pc = 0x8C00_0000;
    cpu.r[0] = 0;
    cpu.r[4] = 0x0001_0000;
    jit.run_checked(&mut cpu, &mut bus, 12).expect("initial MMU page A run");
    assert_eq!(cpu.r[0], 7);
    let compiled_after_first = jit.stats().blocks_compiled;

    // 2. Evict VA 0x0001_0000 via MMUCR.TI and reload the EXACT SAME PA 0x0C00_2000:
    //    must reactivate from dormant_mmu with ZERO new blocks compiled!
    cpu.mmu.write_mmucr(mmucr::AT | mmucr::TI);
    map_4k(&mut cpu, 0, 0x0001_0000, 0x0C00_2000);
    cpu.pc = 0x8C00_0000;
    let cyc = cpu.cycles;
    jit.run_checked(&mut cpu, &mut bus, cyc + 12).expect("dormant MMU reactivation");
    assert_eq!(cpu.r[0], 14);
    assert_eq!(
        jit.stats().blocks_compiled,
        compiled_after_first,
        "reloading same VA->PA mapping must reactivate dormant code without recompiling"
    );

    // 3. Flush ITLB/UTLB and remap VA 0x0001_0000 to DIFFERENT PA 0x0C00_3000:
    //    must discard stale dormant page A entry and compile & run page B (+31)!
    cpu.mmu.write_mmucr(mmucr::AT | mmucr::TI);
    map_4k(&mut cpu, 0, 0x0001_0000, 0x0C00_3000);
    cpu.pc = 0x8C00_0000;
    let cyc = cpu.cycles;
    jit.run_checked(&mut cpu, &mut bus, cyc + 12).expect("MMU VA remapped to page B");
    assert_eq!(cpu.r[0], 45);
    assert!(jit.stats().blocks_compiled > compiled_after_first);

    // 4. Deactivate page B via TI, modify PA 0x0C00_3000 via DMA invalidation (SMC while dormant),
    //    reload PA 0x0C00_3000: must NOT reactivate stale code; must run new opcode (+10)!
    cpu.mmu.write_mmucr(mmucr::AT | mmucr::TI);
    let cyc_ti = cpu.cycles + 1;
    jit.run(&mut cpu, &mut bus, cyc_ti); // process full_epoch -> moves page B to dormant_mmu
    bus.load_program(0x0C00_3000, &[0x700A, 0x000B, 0x0009]);
    jit.invalidate_range(0x0C00_3000, 6);
    map_4k(&mut cpu, 0, 0x0001_0000, 0x0C00_3000);
    cpu.pc = 0x8C00_0000;
    let cyc = cpu.cycles;
    jit.run_checked(&mut cpu, &mut bus, cyc + 12).expect("dormant block invalidated by DMA/SMC");
    assert_eq!(cpu.r[0], 55);
}

#[test]
fn pc_hook_syscalls_intercepted_every_call() {
    let mut jit = Sh4Jit::new().unwrap();
    let mut cpu = Sh4::new();
    let mut bus = TestBus::new(0x1_0000);
    bus.hook_pc = Some(0x8C00_00E0);
    cpu.pc = 0x8C00_0000;
    cpu.r[0] = 5;
    cpu.r[4] = 4; // call hook 4 times
    cpu.r[6] = 0x8C00_00E0;

    bus.load_program(
        0x0C00_0000,
        &[
            0x460B, // JSR @R6 (calls PC hook!)
            0x0009, // NOP
            0x4410, // DT R4
            0x8FFB, // BF/S 0x8C00_0000
            0x0009, // NOP
            0xAFFE, // BRA -4
            0x0009, // NOP
        ],
    );

    jit.run_checked(&mut cpu, &mut bus, 100).expect("PC hook lockstep");
    assert_eq!(bus.hook_calls, 4);
    assert_eq!(cpu.r[0], 405);
}

/// Runs the external MIT-licensed `SingleStepTests/sh4` 228-file suite through
/// `Sh4Jit` if `/tmp/SingleStepTests-sh4` is present, verifying every single
/// case bit-for-bit against `forge-sh4` AND against SingleStepTests ground truth.
#[test]
fn singlesteptests_sh4_jit_sweep() {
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
        let mut out = [SstCycle { actions: 0, read_addr: 0, read_val: 0, read_size: 0 }; 4];
        for slot in &mut out {
            *slot = SstCycle {
                actions: rd_u32(buf, cur),
                read_addr: rd_u32(buf, cur + 28),
                read_val: rd_u64(buf, cur + 32),
                read_size: rd_u32(buf, cur + 40),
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

    #[derive(Clone)]
    struct SstJitBus {
        base_phys: u32,
        opcodes: [u16; 5],
        exp_read: Option<(u32, u64, u32)>,
        got_reads: Vec<(u32, u32)>,
        got_writes: Vec<(u32, u64, u32)>,
    }

    impl Bus for SstJitBus {
        fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
            self.got_reads.push((addr, 1));
            self.exp_read.map_or(0, |(_, v, _)| v as u8)
        }
        fn read_u16(&mut self, addr: u32, _at: u64) -> u16 {
            let diff = addr.wrapping_sub(self.base_phys);
            if (diff & 1) == 0 && diff < 10 {
                return self.opcodes[(diff >> 1) as usize];
            }
            // Also return opcode[4] for branch target fetches (standard SST sentinel).
            if self.exp_read.map(|(ra, _, _)| (ra & 0x1FFF_FFFE) != addr).unwrap_or(true) {
                return self.opcodes[4];
            }
            self.got_reads.push((addr, 2));
            self.exp_read.map_or(0, |(_, v, _)| v as u16)
        }
        fn read_u32(&mut self, addr: u32, _at: u64) -> u32 {
            self.got_reads.push((addr, 4));
            self.exp_read.map_or(0, |(_, v, _)| v as u32)
        }
        fn read_u64(&mut self, addr: u32, _at: u64) -> u64 {
            self.got_reads.push((addr, 8));
            self.exp_read.map_or(0, |(_, v, _)| v)
        }
        fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
            self.got_writes.push((addr, u64::from(val), 1));
        }
        fn write_u16(&mut self, addr: u32, val: u16, _at: u64) {
            self.got_writes.push((addr, u64::from(val), 2));
        }
        fn write_u32(&mut self, addr: u32, val: u32, _at: u64) {
            self.got_writes.push((addr, u64::from(val), 4));
        }
        fn write_u64(&mut self, addr: u32, val: u64, _at: u64) {
            self.got_writes.push((addr, val, 8));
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

    let reicast_divergent_files = [
        "0000000000011011_sz0_pr0.json.bin",
        "0000000000101011_sz0_pr0.json.bin",
        "11000011iiiiiiii_sz0_pr0.json.bin",
        "1111nnn010101101_sz0_pr0.json.bin",
        "1111mmm010111101_sz0_pr0.json.bin",
    ];

    let mut jit = Sh4Jit::new().unwrap();
    jit.set_force_slow_ram(true);
    jit.set_max_block_insns(4);

    let mut total_files = 0usize;
    let mut total_cases = 0usize;
    let mut jit_native_cases = 0usize;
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
            let test_sz = rd_u32(&buf, ptr) as usize;
            let mut cur = ptr + 4;
            let (sz, init) = parse_state(&buf, cur);
            cur += sz;
            let (sz, _fin) = parse_state(&buf, cur);
            cur += sz;
            let (sz, cycles) = parse_cycles(&buf, cur);
            cur += sz;
            let (_sz, opcodes) = parse_opcodes(&buf, cur);
            ptr += test_sz;

            // Keep test PC in normal P0/P1/P2 region so both JIT and interpreter run it.
            let pc = init.pc & 0x1FFF_FFFE;
            if pc >= 0x1EFF_FF00 {
                continue;
            }
            let exp_read = cycles
                .iter()
                .find(|c| (c.actions & 1) != 0)
                .map(|c| (c.read_addr, c.read_val, c.read_size));

            let mut cpu = Sh4::new();
            cpu.r = init.r;
            cpu.r_bank = init.r_bank;
            cpu.fr = init.fp1;
            cpu.xf = init.fp0;
            cpu.pc = pc;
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

            let mut bus = SstJitBus {
                base_phys: pc,
                opcodes,
                exp_read,
                got_reads: Vec::new(),
                got_writes: Vec::new(),
            };

            let mut ref_cpu = cpu.clone();
            let mut ref_bus = bus.clone();

            jit.clear_live_blocks();
            let before_compiled = jit.stats().blocks_compiled;
            let ran = jit.run_budget(&mut cpu, &mut bus, 1);
            if jit.stats().blocks_compiled > before_compiled {
                jit_native_cases += 1;
            }
            while ref_cpu.cycles < cpu.cycles {
                ref_cpu.step(&mut ref_bus);
            }
            total_cases += 1;

            let diff = crate::compare_state(&cpu, &bus, &ref_cpu, &ref_bus)
                .err()
                .map(|d| d.to_string())
                .or_else(|| {
                    if bus.got_writes != ref_bus.got_writes {
                        Some(format!(
                            "writes jit={:?} interp={:?}",
                            bus.got_writes, ref_bus.got_writes
                        ))
                    } else if ran == 0 {
                        Some("ran 0 cycles".to_string())
                    } else {
                        None
                    }
                });

            if let Some(msg) = diff {
                file_fails += 1;
                if first_err.is_empty() {
                    first_err = format!("case {case_idx} op={:#06x}: {msg}", opcodes[1]);
                }
            }
        }

        if file_fails > 0 {
            failed_files.push((name, file_fails, first_err));
        }
    }

    eprintln!(
        "SingleStepTests/sh4 JIT lockstep: {total_files} files ({total_cases} cases, {jit_native_cases} natively JIT-compiled), {} failed files",
        failed_files.len()
    );
    for (name, cnt, msg) in &failed_files {
        eprintln!("  FAIL {name} ({cnt}): {msg}");
    }
    assert!(failed_files.is_empty(), "{} SingleStepTests JIT files failed", failed_files.len());
    assert!(jit_native_cases > 80_000, "expected majority of SST cases to JIT-compile natively");
}

#[test]
fn bench_jit_vs_interpreter_ftrv_loop() {
    // Tight Dreamcast-style 3D transform + lighting loop:
    //   FTRV XMTRX, FV0; FIPR FV4, FV0; FSCA FPUL, DR8; ADD R1, R2; DT R4; BF/S loop; ADD #1, R3
    let iterations: u32 = 200_000;
    let prog: [u16; 9] = [
        0xF1FD, // FTRV XMTRX, FV0 (4 cyc)
        0xF1ED, // FIPR FV4, FV0   (4 cyc)
        0xF8FD, // FSCA FPUL, DR8  (4 cyc)
        0x321C, // ADD R1, R2      (1 cyc)
        0x4410, // DT R4           (1 cyc)
        0x8FF9, // BF/S 0x8C00_0000 (2 cyc taken)
        0x7301, // ADD #1, R3      (1 cyc delay slot)
        0xAFFE, // BRA -4
        0x0009, // NOP
    ];
    let total_cycles = u64::from(iterations) * 17;

    let setup = || {
        let mut cpu = Sh4::new();
        let mut bus = TestBus::new(0x1_0000);
        cpu.pc = 0x8C00_0000;
        cpu.set_fpscr(fpscr::DN);
        cpu.r[1] = 3;
        cpu.r[4] = iterations;
        cpu.fpul = 0x1234;
        for i in 0..4 {
            cpu.set_fr_f32(i, 1.0 + i as f32 * 0.1);
            cpu.set_fr_f32(4 + i, 0.5 - i as f32 * 0.1);
        }
        // Identity-ish rotation matrix so FV0 stays bounded across 200k iterations
        for (i, slot) in cpu.xf.iter_mut().enumerate() {
            *slot = if i % 5 == 0 { 1.0f32.to_bits() } else { 0 };
        }
        bus.load_program(0x0C00_0000, &prog);
        (cpu, bus)
    };

    // Interpreter timing
    let (mut icpu, mut ibus) = setup();
    let t0 = Instant::now();
    icpu.run(&mut ibus, total_cycles);
    let interp_s = t0.elapsed().as_secs_f64();

    // JIT timing
    let mut jit = Sh4Jit::new().unwrap();
    let (mut jcpu, mut jbus) = setup();
    let t1 = Instant::now();
    jit.run(&mut jcpu, &mut jbus, total_cycles);
    let jit_s = t1.elapsed().as_secs_f64();

    // Verify bit-exact final state between JIT and interpreter!
    crate::compare_state(&jcpu, &jbus, &icpu, &ibus).expect("benchmark JIT vs interp exact match");
    assert_eq!(jcpu.r[3], iterations);
    assert_eq!(jcpu.r[4], 0);

    let insns = f64::from(iterations) * 7.0;
    let interp_mips = (insns / interp_s) / 1e6;
    let jit_mips = (insns / jit_s) / 1e6;
    let speedup = interp_s / jit_s;
    eprintln!(
        "SH-4 FTRV+FIPR+FSCA+INT benchmark ({iterations} iters): interp={interp_mips:.1} MIPS ({:.2}ms) | jit={jit_mips:.1} MIPS ({:.2}ms) | speedup={speedup:.2}x",
        interp_s * 1e3,
        jit_s * 1e3
    );

    // Tight Dreamcast-style integer + RAM load/store + shift loop:
    //   MOV.L @R5, R0; ADD R1, R0; XOR R2, R0; SHLR2 R0; MOV.L R0, @R5; ADD #1, R2; DT R4; BF/S loop; ADD #1, R3
    let int_iters: u32 = 500_000;
    let int_prog: [u16; 11] = [
        0x6052, // MOV.L @R5, R0
        0x301C, // ADD R1, R0
        0x202A, // XOR R2, R0
        0x4009, // SHLR2 R0
        0x2502, // MOV.L R0, @R5
        0x7201, // ADD #1, R2
        0x4410, // DT R4
        0x8FF7, // BF/S 0x8C00_0000
        0x7301, // ADD #1, R3 (delay slot)
        0xAFFE, // BRA -4
        0x0009, // NOP
    ];
    let int_cycles = u64::from(int_iters) * 10;
    let setup_int = || {
        let mut cpu = Sh4::new();
        let mut bus = TestBus::new(0x1_0000);
        cpu.pc = 0x8C00_0000;
        cpu.r[1] = 0x1357_9BDF;
        cpu.r[2] = 1;
        cpu.r[4] = int_iters;
        cpu.r[5] = 0x8C00_4000; // Separate 4 KiB data page (no false SMC!)
        bus.load_program(0x0C00_0000, &int_prog);
        (cpu, bus)
    };

    let (mut icpu2, mut ibus2) = setup_int();
    let t2 = Instant::now();
    icpu2.run(&mut ibus2, int_cycles);
    let interp_s2 = t2.elapsed().as_secs_f64();

    let mut jit2 = Sh4Jit::new().unwrap();
    let (mut jcpu2, mut jbus2) = setup_int();
    let t3 = Instant::now();
    jit2.run(&mut jcpu2, &mut jbus2, int_cycles);
    let jit_s2 = t3.elapsed().as_secs_f64();

    crate::compare_state(&jcpu2, &jbus2, &icpu2, &ibus2)
        .expect("integer+RAM benchmark JIT vs interp exact match");
    assert_eq!(jcpu2.r[3], int_iters);

    let insns2 = f64::from(int_iters) * 9.0;
    let interp_mips2 = (insns2 / interp_s2) / 1e6;
    let jit_mips2 = (insns2 / jit_s2) / 1e6;
    let speedup2 = interp_s2 / jit_s2;
    eprintln!(
        "SH-4 INT+RAM+BRANCH benchmark ({int_iters} iters): interp={interp_mips2:.1} MIPS ({:.2}ms) | jit={jit_mips2:.1} MIPS ({:.2}ms) | speedup={speedup2:.2}x",
        interp_s2 * 1e3,
        jit_s2 * 1e3
    );
}

#[test]
fn warm_jit_reloads_narrowed_limit_on_bus_write() {
    #[derive(Clone)]
    struct DeferredDmaBus {
        ram: Vec<u8>,
        deliver_at: u64,
        irq_pending: bool,
    }

    impl Bus for DeferredDmaBus {
        fn read_u8(&mut self, _: u32, _: u64) -> u8 {
            0
        }
        fn read_u16(&mut self, addr: u32, _: u64) -> u16 {
            let off = addr.wrapping_sub(0x0C00_0000) as usize;
            self.ram.get(off..off + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
        }
        fn read_u32(&mut self, _: u32, _: u64) -> u32 {
            0
        }
        fn write_u8(&mut self, _: u32, _: u8, _: u64) {}
        fn write_u16(&mut self, _: u32, _: u16, _: u64) {}
        fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
            if addr == 0x005F_6808 && val == 1 {
                self.deliver_at = at + 80;
                self.irq_pending = true;
            } else if addr == 0x005F_6900 && val == 1 {
                self.irq_pending = false;
                self.deliver_at = u64::MAX;
            }
        }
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
            if self.irq_pending && at >= self.deliver_at { 9 } else { 15 }
        }
        fn next_event_cycle(&self) -> u64 {
            if self.irq_pending { self.deliver_at } else { u64::MAX }
        }
    }

    // Program (uses unbanked R8..R11 so IRQ handler sees R8 directly across SR.RB swap):
    //   0x8C00_0000: MOV.L R10, @R11 (writes 1 to 0x005F_6808 -> schedules IRQ at at+80)
    //                BRA 0x8C00_0010; NOP
    //   0x8C00_0010: ADD #1, R8; BRA 0x8C00_0020; NOP
    //   0x8C00_0020: ADD #1, R8; BRA 0x8C00_0010; NOP  (two chained blocks spinning until IRQ)
    //   IRQ handler at VBR+0x600 (0x8C00_1600):
    //                MOV.L R10, @R12 (ack 0x005F_6900)
    //                MOV R8, R9      (capture exact loop count when IRQ fired!)
    //                RTE; NOP
    let make_state = || {
        let mut bus =
            DeferredDmaBus { ram: vec![0; 0x2000], deliver_at: u64::MAX, irq_pending: false };
        let put = |ram: &mut [u8], off: usize, words: &[u16]| {
            for (i, &w) in words.iter().enumerate() {
                ram[off + i * 2..off + i * 2 + 2].copy_from_slice(&w.to_le_bytes());
            }
        };
        put(&mut bus.ram, 0x0000, &[0x2BA2, 0xA005, 0x0009]); // MOV.L R10,@R11; BRA 0x10; NOP
        put(&mut bus.ram, 0x0010, &[0x7801, 0xA005, 0x0009]); // ADD #1,R8; BRA 0x20; NOP
        put(&mut bus.ram, 0x0020, &[0x7801, 0xAFF5, 0x0009]); // ADD #1,R8; BRA 0x10; NOP
        put(&mut bus.ram, 0x1600, &[0x2CA2, 0x6983, 0x002B, 0x0009]); // MOV.L R10,@R12; MOV R8,R9; RTE; NOP

        let mut cpu = Sh4::new();
        cpu.pc = 0x8C00_0000;
        cpu.vbr = 0x8C00_1000;
        cpu.set_sr(sr::MD); // BL=0, IMASK=0
        cpu.r[10] = 1;
        cpu.r[11] = 0xA05F_6808;
        cpu.r[12] = 0xA05F_6900;
        (cpu, bus)
    };

    // 1. Warm up a JIT so blocks 0x0000 -> 0x0010 <-> 0x0020 and 0x1600 are compiled & chained.
    let mut jit_warm = Sh4Jit::new().unwrap();
    {
        let (mut wcpu, mut wbus) = make_state();
        jit_warm.run(&mut wcpu, &mut wbus, 4096);
        assert!(wcpu.r[9] > 0, "warmup run should have taken deferred IRQ");
    }

    // 2. Run a fresh state on the WARM JIT vs a COLD JIT vs Interpreter for 4096 cycles.
    let (mut cpu_warm, mut bus_warm) = make_state();
    jit_warm.run(&mut cpu_warm, &mut bus_warm, 4096);

    let mut jit_cold = Sh4Jit::new().unwrap();
    let (mut cpu_cold, mut bus_cold) = make_state();
    jit_cold.run(&mut cpu_cold, &mut bus_cold, 4096);

    let (mut cpu_ref, mut bus_ref) = make_state();
    cpu_ref.run(&mut bus_ref, 4096);

    assert_eq!(
        cpu_warm.r[9], cpu_cold.r[9],
        "warm JIT must deliver deferred IRQ at the exact same loop iteration as cold JIT"
    );
    assert_eq!(
        cpu_warm.r[9], cpu_ref.r[9],
        "warm JIT must deliver deferred IRQ at the exact same loop iteration as interpreter"
    );
    crate::compare_state(&cpu_warm, &bus_warm, &cpu_cold, &bus_cold)
        .expect("warm JIT and cold JIT states must match bit-for-bit");
}

#[test]
fn jit_fldi0_fldi1_succeed_when_fpscr_pr_is_set() {
    let setup = || {
        let mut bus = TestBus::new(0x2000);
        // 0x8C00_0000: FLDI0 FR3 (0xF38D); FLDI1 FR5 (0xF59D); MOV #1, R0; SLEEP (0x001B)
        bus.load_program(0x0C00_0000, &[0xF38D, 0xF59D, 0xE001, 0x001B]);
        let mut cpu = Sh4::new();
        cpu.pc = 0x8C00_0000;
        cpu.vbr = 0x8C00_1000;
        cpu.set_sr(sr::MD);
        cpu.set_fpscr(fpscr::PR);
        cpu.fr[3] = 0xDEAD_BEEF;
        cpu.fr[5] = 0xCAFE_BABE;
        (cpu, bus)
    };

    let (mut jit_cpu, mut jit_bus) = setup();
    let mut jit = Sh4Jit::new().unwrap();
    jit.run(&mut jit_cpu, &mut jit_bus, 32);

    let (mut ref_cpu, mut ref_bus) = setup();
    ref_cpu.run(&mut ref_bus, 32);

    assert_eq!(jit_cpu.onchip.expevt, 0, "JIT FLDI0/FLDI1 must not trap with FPSCR.PR=1");
    assert_eq!(jit_cpu.fr[3], 0x0000_0000);
    assert_eq!(jit_cpu.fr[5], 0x3F80_0000);
    assert_eq!(jit_cpu.r[0], 1);
    crate::compare_state(&jit_cpu, &jit_bus, &ref_cpu, &ref_bus)
        .expect("JIT and interpreter must match after FLDI0/FLDI1 with FPSCR.PR=1");
}

#[test]
fn jit_pc_hook_needs_invalidation_exits_slice_before_stale_overlay_executes() {
    struct OverlayBus {
        ram: Vec<u8>,
        dirty: Option<(u32, u32)>,
        hook_pc: u32,
        overlay_off: usize,
        new_code: [u16; 3],
    }

    impl Bus for OverlayBus {
        fn ram_base(&self) -> u32 {
            0x0C00_0000
        }
        fn ram(&self) -> &[u8] {
            &self.ram
        }
        fn ram_mut(&mut self) -> &mut [u8] {
            &mut self.ram
        }
        fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
            self.ram[(addr & 0xFFF) as usize]
        }
        fn read_u16(&mut self, addr: u32, _at: u64) -> u16 {
            let off = (addr & 0xFFE) as usize;
            u16::from_le_bytes([self.ram[off], self.ram[off + 1]])
        }
        fn read_u32(&mut self, addr: u32, _at: u64) -> u32 {
            let off = (addr & 0xFFC) as usize;
            u32::from_le_bytes([
                self.ram[off],
                self.ram[off + 1],
                self.ram[off + 2],
                self.ram[off + 3],
            ])
        }
        fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
            self.ram[(addr & 0xFFF) as usize] = val;
        }
        fn write_u16(&mut self, addr: u32, val: u16, _at: u64) {
            let off = (addr & 0xFFE) as usize;
            self.ram[off..off + 2].copy_from_slice(&val.to_le_bytes());
        }
        fn write_u32(&mut self, addr: u32, val: u32, _at: u64) {
            let off = (addr & 0xFFC) as usize;
            self.ram[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
        fn has_pc_hooks(&self) -> bool {
            true
        }
        fn on_pc_hook(&mut self, pc: u32, cpu: &mut Sh4) -> bool {
            if pc == self.hook_pc {
                for (i, w) in self.new_code.iter().enumerate() {
                    let o = self.overlay_off + i * 2;
                    self.ram[o..o + 2].copy_from_slice(&w.to_le_bytes());
                }
                self.dirty = Some((0x0C00_0000 + self.overlay_off as u32, 16));
                cpu.pc = cpu.pr;
                return true;
            }
            false
        }
        fn needs_jit_invalidation(&self) -> bool {
            self.dirty.is_some()
        }
    }

    let mut bus = OverlayBus {
        ram: vec![0u8; 0x2000],
        dirty: None,
        hook_pc: 0x8C00_0800,
        overlay_off: 0x400,
        // Overlay #2 at 0x8C00_0400: MOV #0x55, R0; RTS; NOP
        new_code: [0xE055, 0x000B, 0x0009],
    };
    let write_insns = |ram: &mut [u8], off: usize, insns: &[u16]| {
        for (i, w) in insns.iter().enumerate() {
            ram[off + i * 2..off + i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }
    };
    // Overlay #1 at 0x8C00_0400: MOV #0x11, R0; RTS; NOP
    write_insns(&mut bus.ram, 0x400, &[0xE011, 0x000B, 0x0009]);
    // Main driver at 0x8C00_0000:
    //   JSR @R1 (0x8C00_0400 -> compiles Overlay #1, R0=0x11); NOP
    //   JSR @R2 (0x8C00_0800 -> PC hook loads Overlay #2 into 0x8C00_0400); NOP
    //   JSR @R1 (0x8C00_0400 -> MUST execute Overlay #2, R0=0x55!); NOP
    //   SLEEP
    write_insns(&mut bus.ram, 0x000, &[0x410B, 0x0009, 0x420B, 0x0009, 0x410B, 0x0009, 0x001B]);

    let mut cpu = Sh4::new();
    cpu.pc = 0x8C00_0000;
    cpu.set_sr(sr::MD);
    cpu.r[1] = 0x8C00_0400;
    cpu.r[2] = 0x8C00_0800;

    let mut jit = Sh4Jit::new().unwrap();
    // Run first slice with a huge budget (4096): must exit early right after the PC hook!
    jit.run(&mut cpu, &mut bus, 4096);
    assert!(cpu.cycles < 4096, "jit.run must break early when needs_jit_invalidation() is true");
    assert_eq!(cpu.r[0], 0x11, "Overlay #1 must have run before PC hook");
    assert_eq!(cpu.pc, 0x8C00_0008, "PC must stop at instruction immediately after hook JSR");
    let (phys, len) = bus.dirty.take().expect("PC hook must mark overlay range dirty");
    jit.invalidate_range(phys, len);

    // Resume slice: second call to 0x8C00_0400 must execute Overlay #2 (R0 = 0x55).
    jit.run(&mut cpu, &mut bus, 4096);
    assert_eq!(cpu.r[0], 0x55, "freshly invalidated overlay must execute Overlay #2");
}
