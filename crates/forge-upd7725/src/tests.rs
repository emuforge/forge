//! Unit tests for the NEC uPD7725 / uPD96050 DSP core.

use forge_state::{StateIo, Stateful};

use crate::{Flags, Model, Upd7725, sr};

/// Helper to assemble an `OP` (`ret = false`) or `RT` (`ret = true`) 24-bit instruction.
#[allow(clippy::too_many_arguments)]
const fn op(
    is_ret: bool,
    p: u32,
    alu: u32,
    asl: u32,
    dpl: u32,
    dphm: u32,
    rpdcr: u32,
    src: u32,
    dst: u32,
) -> u32 {
    ((is_ret as u32) << 22)
        | ((p & 3) << 20)
        | ((alu & 0xF) << 16)
        | ((asl & 1) << 15)
        | ((dpl & 3) << 13)
        | ((dphm & 0xF) << 9)
        | ((rpdcr & 1) << 8)
        | ((src & 0xF) << 4)
        | (dst & 0xF)
}

/// Helper to assemble a `JP` 24-bit instruction.
const fn jp(brch: u32, na: u16, bank: u8) -> u32 {
    (2 << 22) | ((brch & 0x1FF) << 13) | (((na as u32) & 0x7FF) << 2) | ((bank as u32) & 3)
}

/// Helper to assemble a `LD` 24-bit instruction.
const fn ld(imm: u16, dst: u32) -> u32 {
    (3 << 22) | ((imm as u32) << 6) | (dst & 0xF)
}

#[test]
fn model_capacities_and_reset_defaults() {
    let d7725 = Upd7725::new();
    assert_eq!(d7725.model(), Model::Upd7725);
    assert_eq!(d7725.prg().len(), 2048);
    assert_eq!(d7725.drom().len(), 1024);
    assert_eq!(d7725.ram().len(), 256);
    assert_eq!(d7725.rp, 0x03FF);
    assert_eq!(d7725.pc, 0);

    let d96050 = Upd7725::upd96050();
    assert_eq!(d96050.model(), Model::Upd96050);
    assert_eq!(d96050.prg().len(), 16_384);
    assert_eq!(d96050.drom().len(), 2048);
    assert_eq!(d96050.ram().len(), 2048);
    assert_eq!(d96050.rp, 0x07FF);
    assert_eq!(d96050.pc, 0);
}

#[test]
fn ld_and_op_alu_operations_and_cross_carry() {
    let mut dsp = Upd7725::new();
    dsp.load_prg(&[
        // 0: LD A, 0x1234
        ld(0x1234, 1),
        // 1: LD B, 0xFFFF
        ld(0xFFFF, 2),
        // 2: OP B = B + 1 (INC B -> B=0, Z=1, C=1)
        op(false, 0, 9, 1, 0, 0, 0, 0, 0),
        // 3: OP A = A + IDB(=0x0000 from TRB) + flagb.c(=1) via ADC -> 0x1235
        op(false, 1, 7, 0, 0, 0, 0, 0, 0),
        // 4: OP A = XCHG(A) -> 0x3512
        op(false, 0, 15, 0, 0, 0, 0, 0, 0),
        // 5: OP A = SHL2(A) -> (0x3512 << 2) | 3 = 0xD44B
        op(false, 0, 13, 0, 0, 0, 0, 0, 0),
        // 6: OP A = SHL4(A) -> (0xD44B << 4) | 0xF = 0x44BF
        op(false, 0, 14, 0, 0, 0, 0, 0, 0),
        // 7: OP A = CMP(A) -> !0x44BF = 0xBB40
        op(false, 0, 10, 0, 0, 0, 0, 0, 0),
        // 8: OP A = SHR1(A) -> arithmetic right shift 0xBB40 -> 0xDDA0, C=0
        op(false, 0, 11, 0, 0, 0, 0, 0, 0),
        // 9: OP A = SHL1(A) with flagb.c(=1) shifted into bit 0 -> 0xBB41, C=1
        op(false, 0, 12, 0, 0, 0, 0, 0, 0),
    ]);

    assert_eq!(dsp.run(10), 10);
    assert_eq!(dsp.b, 0x0000);
    assert!(dsp.flagb.z && dsp.flagb.c);
    assert_eq!(dsp.a, 0xBB41);
    assert!(dsp.flaga.c && dsp.flaga.s0 && !dsp.flaga.z);
    assert_eq!(dsp.cycles(), 10);
}

#[test]
fn overflow_ov0_ov1_s1_and_sgn_saturation() {
    let mut dsp = Upd7725::new();
    dsp.load_prg(&[
        // 0: LD A, 0x7FFF (+32767)
        ld(0x7FFF, 1),
        // 1: LD TR, 0x0001
        ld(0x0001, 3),
        // 2: ADD A, IDB(TR) -> 0x8000, ov0=1, ov1=1, s0=1, s1=0 (true sign positive)
        op(false, 1, 5, 0, 0, 0, 0, 3, 0),
        // 3: MOV TRB, SGN -> should read 0x7FFF (positive saturation because s1=0)
        op(false, 0, 0, 0, 0, 0, 0, 7, 14),
        // 4: SUB A, IDB(TR) -> 0x7FFF, ov0=1, s0=0 == s1 -> ov1 clears back to 0!
        op(false, 1, 4, 0, 0, 0, 0, 3, 0),
        // 5: LD A, 0x8000 (-32768)
        ld(0x8000, 1),
        // 6: DEC A -> 0x7FFF, ov0=1, ov1=1, s0=0, s1=1 (true sign negative)
        op(false, 0, 8, 0, 0, 0, 0, 0, 0),
        // 7: MOV B, SGN -> should read 0x8000 (negative saturation because s1=1)
        op(false, 0, 0, 0, 0, 0, 0, 7, 2),
    ]);

    dsp.run(4);
    assert_eq!(dsp.a, 0x8000);
    assert!(dsp.flaga.ov0 && dsp.flaga.ov1 && dsp.flaga.s0 && !dsp.flaga.s1);
    assert_eq!(dsp.trb, 0x7FFF);

    dsp.step();
    assert_eq!(dsp.a, 0x7FFF);
    assert!(dsp.flaga.ov0 && !dsp.flaga.ov1 && !dsp.flaga.s0 && !dsp.flaga.s1);

    dsp.run(3);
    assert_eq!(dsp.a, 0x7FFF);
    assert!(dsp.flaga.ov0 && dsp.flaga.ov1 && !dsp.flaga.s0 && dsp.flaga.s1);
    assert_eq!(dsp.b, 0x8000);
}

#[test]
fn signed_multiplier_pipeline_and_klr_klm() {
    let mut dsp = Upd7725::new();
    dsp.load_drom(&[0x4000, 0x8000]);
    dsp.write_ram(0x42, 0xFFFF); // -1 at DP | 0x40 when DP = 0x02

    dsp.load_prg(&[
        // 0: LD RP, 0
        ld(0x0000, 5),
        // 1: LD KLR, 0x4000 -> K = 0x4000 (+0.5), L = DROM[0] = 0x4000 (+0.5)
        ld(0x4000, 11),
        // 2: OP A = A | M (A starts 0, M = +0.25 = 0x2000)
        op(false, 2, 1, 0, 0, 0, 0, 0, 0),
        // 3: LD DP, 0x02
        ld(0x0002, 4),
        // 4: LD KLM, 0x0001 -> K = RAM[0x42] = -1, L = 1 -> prod = -1 -> M=0xFFFF, N=0xFFFE
        ld(0x0001, 12),
        // 5: OP B = B | N -> 0xFFFE
        op(false, 3, 1, 1, 0, 0, 0, 0, 0),
        // 6: LD K, 0x8000 (-32768)
        ld(0x8000, 10),
        // 7: LD L, 0x8000 (-32768) -> prod = +0x4000_0000 -> M=0x8000, N=0x0000
        ld(0x8000, 13),
    ]);

    dsp.run(3);
    assert_eq!(dsp.a, 0x2000);
    assert_eq!(dsp.m, 0x2000);
    assert_eq!(dsp.n, 0x0000);

    dsp.run(3);
    assert_eq!(dsp.m, 0xFFFF);
    assert_eq!(dsp.n, 0xFFFE);
    assert_eq!(dsp.b, 0xFFFE);

    dsp.run(2);
    assert_eq!(dsp.m, 0x8000);
    assert_eq!(dsp.n, 0x0000);
}

#[test]
fn pointer_modifications_dpl_dphm_rpdcr() {
    let mut dsp = Upd7725::new();
    dsp.load_prg(&[
        // 0: LD DP, 0x1F
        ld(0x001F, 4),
        // 1: OP with DPL=INC (wraps 0xF->0x0 within low nibble) and DPHM=0x3 (0x1 ^ 0x3 = 0x2 -> 0x20)
        op(false, 0, 0, 0, 1, 0x3, 0, 0, 0),
        // 2: OP with DPL=DEC (wraps 0x0->0xF -> 0x2F)
        op(false, 0, 0, 0, 2, 0, 0, 0, 0),
        // 3: OP with DPL=CLR (-> 0x20) and RPDCR=1 (RP: 0x3FF -> 0x3FE)
        op(false, 0, 0, 0, 3, 0, 1, 0, 0),
        // 4: OP with DST=DP (0x20 from SRC=DP) and DPL=INC -> DST=DP suppresses DPL!
        op(false, 0, 0, 0, 1, 0x5, 0, 4, 4),
    ]);

    dsp.run(2);
    assert_eq!(dsp.dp, 0x20);
    dsp.step();
    assert_eq!(dsp.dp, 0x2F);
    dsp.step();
    assert_eq!(dsp.dp, 0x20);
    assert_eq!(dsp.rp, 0x03FE);
    dsp.step();
    assert_eq!(dsp.dp, 0x20);
}

#[test]
fn host_dr_sr_handshake_8bit_and_16bit_and_fast_idle() {
    let mut dsp = Upd7725::new();
    dsp.load_prg(&[
        // 0: LD SR, 0x0000 (16-bit host mode: DRC=0)
        ld(0x0000, 7),
        // 1: LD DR, 0xABCD -> sets RQM=1
        ld(0xABCD, 6),
        // 2: JRQM 2 (spin while RQM == 1 waiting for host to read DR)
        jp(0x0BE, 2, 0),
        // 3: OP A = DRNF (read DR without setting RQM) -> A=0xABCD, RQM stays 0
        op(false, 0, 0, 0, 0, 0, 0, 9, 1),
        // 4: LD SR, DRC | USF0 (8-bit mode + USF0)
        ld(sr::DRC | sr::USF0, 7),
        // 5: OP TR = DR (reads DR and sets RQM=1 for host write)
        op(false, 0, 0, 0, 0, 0, 0, 8, 3),
        // 6: JRQM 6 (spin while RQM == 1 waiting for host 8-bit write)
        jp(0x0BE, 6, 0),
        // 7: OP B = DRNF (read newly written host byte)
        op(false, 0, 0, 0, 0, 0, 0, 9, 2),
        // 8: JMP 8 (idle halt)
        jp(0x100, 8, 0),
    ]);

    // Run 1000 cycles: hits JRQM 2 and fast-forwards cleanly!
    assert_eq!(dsp.run(1000), 1000);
    assert_eq!(dsp.pc, 2);
    assert_eq!(dsp.cycles(), 1000);
    assert_ne!(dsp.read_status() & 0x80, 0); // RQM=1

    // 16-bit host read: first byte returns 0xCD and sets DRS=1 (RQM stays 1)
    assert_eq!(dsp.read_data(), 0xCD);
    assert_ne!(dsp.read_status() & 0x80, 0); // RQM still 1
    assert_ne!(dsp.read_status() & 0x10, 0); // DRS=1

    // Second byte returns 0xAB and clears DRS=0, RQM=0
    assert_eq!(dsp.read_data(), 0xAB);
    assert_eq!(dsp.read_status() & 0x90, 0); // RQM=0, DRS=0

    // Advance into 8-bit mode and spin at pc=6
    dsp.run(50);
    assert_eq!(dsp.pc, 6);
    assert_eq!(dsp.a, 0xABCD);
    assert_ne!(dsp.read_status() & 0x20, 0); // USF0=1
    assert_ne!(dsp.read_status() & 0x04, 0); // DRC=1
    assert_ne!(dsp.read_status() & 0x80, 0); // RQM=1

    // 8-bit host write clears RQM in a single byte
    dsp.write_data(0x5A);
    assert_eq!(dsp.read_status() & 0x80, 0); // RQM=0

    dsp.run(10);
    assert_eq!(dsp.b, 0xAB5A);
    assert_eq!(dsp.pc, 8);

    // 16-bit direct host helper
    dsp.sr |= sr::RQM;
    dsp.write_data_u16(0x4242);
    assert_eq!(dsp.sr & (sr::RQM | sr::DRS), 0);
    assert_eq!(dsp.read_data_u16(), 0x4242);
}

#[test]
fn upd96050_large_rom_hcall_hjump_8level_stack_and_host_ram() {
    let mut dsp = Upd7725::upd96050();
    let mut prg = vec![0u32; 16_384];

    // 0x0000: HCALL to 0x2805 (upper 8K: 0x2000 | (bank=1 << 11) | 0x005)
    prg[0x0000] = jp(0x141, 0x005, 1);
    // 0x0001: JMP 0x0001
    prg[0x0001] = jp(0x100, 0x001, 0);

    // 0x2805: LD DP, 0x07FF (top word of 2K DRAM)
    prg[0x2805] = ld(0x07FF, 4);
    // 0x2806: LD RP, 0x07FE (near top of 2K DROM)
    prg[0x2806] = ld(0x07FE, 5);
    // 0x2807: OP MEM = RO (copy DROM[0x7FE] -> DRAM[0x7FF]), then RT back to 0x0001
    prg[0x2807] = op(true, 0, 0, 0, 0, 0, 0, 6, 15);

    dsp.load_prg(&prg);
    let mut drom = vec![0u16; 2048];
    drom[0x07FE] = 0xBEEF;
    dsp.load_drom(&drom);

    dsp.run(6);
    assert_eq!(dsp.pc, 0x0001);
    assert_eq!(dsp.read_ram(0x07FF), 0xBEEF);
    assert_eq!(dsp.read_ram_u8(0x0FFE), 0xEF);
    assert_eq!(dsp.read_ram_u8(0x0FFF), 0xBE);

    dsp.write_ram_u8(0x0FFE, 0x11);
    assert_eq!(dsp.read_ram(0x07FF), 0xBE11);

    // Verify 8-level stack depth on uPD96050
    let mut stack_prg = vec![0u32; 16_384];
    for i in 0..7u16 {
        stack_prg[usize::from(i)] = jp(0x140, i + 1, 0);
    }
    stack_prg[7] = op(true, 0, 0, 0, 0, 0, 0, 0, 0); // RT
    dsp.reset();
    dsp.load_prg(&stack_prg);
    dsp.run(7);
    assert_eq!(dsp.sp, 7);
    assert_eq!(dsp.pc, 7);
    dsp.step();
    assert_eq!(dsp.sp, 6);
    assert_eq!(dsp.pc, 7); // return address of call at 6 is 7
}

#[test]
fn rom_image_loaders_and_savestate_roundtrip() {
    let mut dsp = Upd7725::upd96050();
    let mut image = vec![0u8; 16_384 * 3 + 2048 * 2];
    // Instruction 0: LD A, 0x1357 -> (3<<22) | (0x1357<<6) | 1 = 0xC4D5C1
    let ins0: u32 = ld(0x1357, 1);
    image[0] = (ins0 & 0xFF) as u8;
    image[1] = ((ins0 >> 8) & 0xFF) as u8;
    image[2] = ((ins0 >> 16) & 0xFF) as u8;
    // DROM[0] = 0x2468
    let drom_off = 16_384 * 3;
    image[drom_off] = 0x68;
    image[drom_off + 1] = 0x24;

    dsp.load_rom_image_le(&image);
    dsp.step();
    assert_eq!(dsp.a, 0x1357);
    assert_eq!(dsp.drom()[0], 0x2468);

    // Populate diverse state and roundtrip through forge-state
    dsp.b = 0x9876;
    dsp.flaga = Flags { ov0: true, ov1: true, z: false, c: true, s0: false, s1: true };
    dsp.flagb = Flags { ov0: false, ov1: false, z: true, c: false, s0: true, s1: false };
    dsp.dp = 0x0555;
    dsp.rp = 0x0444;
    dsp.tr = 0x1111;
    dsp.trb = 0x2222;
    dsp.k = 0x3333;
    dsp.l = 0x4444;
    dsp.m = 0x5555;
    dsp.n = 0x6666;
    dsp.dr = 0x7777;
    dsp.sr = sr::RQM | sr::USF1 | sr::DRC;
    dsp.si = 0x8888;
    dsp.so = 0x9999;
    dsp.siack = true;
    dsp.write_ram(0x0555, 0xCAFE);

    let mut save_io = StateIo::save();
    dsp.state(&mut save_io);
    assert_eq!(save_io.failed(), None);
    let bytes = save_io.into_bytes();

    let mut loaded = Upd7725::upd96050();
    loaded.load_rom_image_le(&image);
    let mut load_io = StateIo::load(bytes);
    loaded.state(&mut load_io);
    assert_eq!(load_io.failed(), None);

    assert_eq!(loaded.pc, dsp.pc);
    assert_eq!(loaded.a, dsp.a);
    assert_eq!(loaded.b, dsp.b);
    assert_eq!(loaded.flaga, dsp.flaga);
    assert_eq!(loaded.flagb, dsp.flagb);
    assert_eq!(loaded.dp, dsp.dp);
    assert_eq!(loaded.rp, dsp.rp);
    assert_eq!(loaded.tr, dsp.tr);
    assert_eq!(loaded.trb, dsp.trb);
    assert_eq!(loaded.k, dsp.k);
    assert_eq!(loaded.l, dsp.l);
    assert_eq!(loaded.m, dsp.m);
    assert_eq!(loaded.n, dsp.n);
    assert_eq!(loaded.dr, dsp.dr);
    assert_eq!(loaded.sr, dsp.sr);
    assert_eq!(loaded.si, dsp.si);
    assert_eq!(loaded.so, dsp.so);
    assert_eq!(loaded.siack, dsp.siack);
    assert_eq!(loaded.cycles(), dsp.cycles());
    assert_eq!(loaded.read_ram(0x0555), 0xCAFE);
    // Immutable PRG/DROM preserved across load
    assert_eq!(loaded.prg()[0], ins0);
    assert_eq!(loaded.drom()[0], 0x2468);
}

#[test]
fn conditional_jumps_dpl_flags_and_jmpso() {
    let mut dsp = Upd7725::new();
    dsp.load_prg(&[
        // 0: LD DP, 0x00
        ld(0x0000, 4),
        // 1: JDPL0 -> 4 (taken since DPL==0)
        jp(0x0B0, 4, 0),
        // 2: LD A, 0xDEAD (skipped)
        ld(0xDEAD, 1),
        // 3: JMP 3
        jp(0x100, 3, 0),
        // 4: LD DP, 0x0F
        ld(0x000F, 4),
        // 5: JDPLF -> 7 (taken since DPL==0xF)
        jp(0x0B2, 7, 0),
        // 6: LD A, 0xDEAD (skipped)
        ld(0xDEAD, 1),
        // 7: LD A, 0x0000
        ld(0x0000, 1),
        // 8: OP A = A ^ A (sets Z=1)
        op(false, 1, 3, 0, 0, 0, 0, 1, 0),
        // 9: JZA -> 11 (taken)
        jp(0x08A, 11, 0),
        // 10: LD A, 0xDEAD (skipped)
        ld(0xDEAD, 1),
        // 11: LD A, 0x0042
        ld(0x0042, 1),
        // 12: JMPSO -> jumps back to PC=0
        jp(0x000, 0, 0),
    ]);

    dsp.run(9);
    assert_eq!(dsp.a, 0x0042);
    assert_eq!(dsp.pc, 0);
}

#[test]
fn big_endian_rom_loader_works() {
    let mut dsp = Upd7725::new();
    let ins0 = ld(0x55AA, 1);
    let mut image = vec![0u8; 2048 * 3 + 1024 * 2];
    image[0] = ((ins0 >> 16) & 0xFF) as u8;
    image[1] = ((ins0 >> 8) & 0xFF) as u8;
    image[2] = (ins0 & 0xFF) as u8;
    let drom_off = 2048 * 3;
    image[drom_off] = 0x12;
    image[drom_off + 1] = 0x34;

    dsp.load_rom_image_be(&image);
    dsp.step();
    assert_eq!(dsp.a, 0x55AA);
    assert_eq!(dsp.drom()[0], 0x1234);
}
