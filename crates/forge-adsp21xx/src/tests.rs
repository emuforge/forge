//! Comprehensive unit tests for [`Adsp21xx`].

use std::collections::VecDeque;

use forge_state::{StateIo, Stateful};

use crate::{Adsp21xx, Bus, astat, icntl, imask, mmio, mstat};

struct TestDspBus {
    pm: [u32; 0x4000],
    dm: [u16; 0x4000],
    tx1_out: Vec<u16>,
    rx1_in: VecDeque<u16>,
    flags_log: Vec<u8>,
}

impl TestDspBus {
    fn new() -> Self {
        Self {
            pm: [0; 0x4000],
            dm: [0; 0x4000],
            tx1_out: Vec::new(),
            rx1_in: VecDeque::new(),
            flags_log: Vec::new(),
        }
    }

    fn load_pm(&mut self, base: u16, ops: &[u32]) {
        for (idx, &op) in ops.iter().enumerate() {
            self.pm[(base as usize + idx) & 0x3FFF] = op & 0x00FF_FFFF;
        }
    }
}

impl Bus for TestDspBus {
    fn read_pm(&mut self, addr: u16) -> u32 {
        self.pm[(addr & 0x3FFF) as usize]
    }

    fn write_pm(&mut self, addr: u16, val: u32) {
        self.pm[(addr & 0x3FFF) as usize] = val & 0x00FF_FFFF;
    }

    fn read_dm(&mut self, addr: u16) -> u16 {
        self.dm[(addr & 0x3FFF) as usize]
    }

    fn write_dm(&mut self, addr: u16, val: u16) {
        self.dm[(addr & 0x3FFF) as usize] = val;
    }

    fn sport1_tx(&mut self, word: u16) {
        self.tx1_out.push(word);
    }

    fn sport1_rx(&mut self) -> Option<u16> {
        self.rx1_in.pop_front()
    }

    fn flag_out(&mut self, flags: u8) {
        self.flags_log.push(flags);
    }
}

/// Helper: Type 6 load dreg immediate (`dreg = imm16`).
const fn op_load_dreg(dreg: u8, imm: u16) -> u32 {
    0x40_0000 | ((imm as u32) << 4) | (dreg as u32 & 0xF)
}

/// Helper: Type 7 load non-dreg immediate (`grp:reg = imm14`).
const fn op_load_reg(grp: u8, reg: u8, imm: u16) -> u32 {
    0x30_0000 | (((grp as u32) & 3) << 18) | (((imm as u32) & 0x3FFF) << 4) | (reg as u32 & 0xF)
}

/// Helper: Type 9 conditional ALU/MAC (`IF cond op`).
const fn op_alu_mac(z_fb: bool, amf: u8, yop: u8, xop: u8, cond: u8) -> u32 {
    0x20_0000
        | ((z_fb as u32) << 18)
        | (((amf as u32) & 0x1F) << 13)
        | (((yop as u32) & 3) << 11)
        | (((xop as u32) & 7) << 8)
        | ((cond as u32) & 0xF)
}

/// Helper: Type 11 `DO end_addr UNTIL term`.
const fn op_do_until(end_addr: u16, term: u8) -> u32 {
    0x14_0000 | (((end_addr as u32) & 0x3FFF) << 4) | ((term as u32) & 0xF)
}

/// Helper: Type 18 Mode Control (`ENA`/`DIS`).
const fn op_mode(ti: u8, mm: u8, asat: u8, ol: u8, br: u8, sr: u8, gm: u8) -> u32 {
    0x0C_0000
        | (((ti as u32) & 3) << 14)
        | (((mm as u32) & 3) << 12)
        | (((asat as u32) & 3) << 10)
        | (((ol as u32) & 3) << 8)
        | (((br as u32) & 3) << 6)
        | (((sr as u32) & 3) << 4)
        | (((gm as u32) & 3) << 2)
}

/// Helper: Type 3 direct DM write (`DM(addr) = grp:reg`).
const fn op_dm_write_dir(addr: u16, grp: u8, reg: u8) -> u32 {
    0x90_0000 | (((grp as u32) & 3) << 18) | (((addr as u32) & 0x3FFF) << 4) | ((reg as u32) & 0xF)
}

#[test]
fn alu_saturation_av_latch_and_signed_division() {
    let mut bus = TestDspBus::new();
    // 0: ENA AR_SAT, ENA AV_LATCH
    // 1: AX0 = 0x7000
    // 2: AY0 = 0x2000
    // 3: AR = AX0 + AY0 (overflow -> saturates to 0x7FFF, AV=1, AN=1)
    // 4: AX0 = 1
    // 5: AR = AX0 + 0 (PASS X; AV stays 1 because AV_LATCH=1!)
    // 6: DIS AR_SAT, DIS AV_LATCH
    // 7: AX0 = -123 (0xFF85), AR = ABS AX0 -> +123, AS=1
    let mut prog = vec![
        op_mode(0, 0, 3, 3, 0, 0, 0),
        op_load_dreg(0x0, 0x7000),
        op_load_dreg(0x4, 0x2000),
        op_alu_mac(false, 0x13, 0, 0, 0xF),
        op_load_dreg(0x0, 1),
        op_alu_mac(false, 0x13, 3, 0, 0xF),
        op_mode(0, 0, 2, 2, 0, 0, 0),
        op_load_dreg(0x0, (-123i16) as u16),
        op_alu_mac(false, 0x1F, 0, 0, 0xF),
    ];

    // Signed integer division on ADSP-2100 (1.31 / 1.15 -> 1.15): shift dividend left by 1 bit.
    // 100 / 7 = 14 -> AY1 = 0, AY0 = 100 << 1 = 200, AX0 = 7.
    prog.push(op_load_dreg(0x5, 0)); // AY1 = 0
    prog.push(op_load_dreg(0x4, 100 << 1)); // AY0 = 200
    prog.push(op_load_dreg(0x0, 7)); // AX0 = 7
    // DIVS AY1, AX0 (0x06_0000 | (yop=1 << 11) | (xop=0 << 8))
    prog.push(0x06_0000 | (1 << 11));
    // 15x DIVQ AX0 (0x07_1000 | (xop=0 << 8))
    prog.extend(std::iter::repeat_n(0x07_1000, 15));

    // Signed fractional division: (+0.5) / (+1.0 - eps) = 0x4000_0000 / 0x7FFF = 0x4000 (+0.5).
    prog.push(op_load_dreg(0x5, 0x4000)); // AY1 = 0x4000
    prog.push(op_load_dreg(0x4, 0x0000)); // AY0 = 0x0000
    prog.push(op_load_dreg(0x0, 0x7FFF)); // AX0 = 0x7FFF
    prog.push(0x06_0000 | (1 << 11));
    prog.extend(std::iter::repeat_n(0x07_1000, 15));

    bus.load_pm(0, &prog);
    let mut cpu = Adsp21xx::new();

    cpu.run(&mut bus, 4);
    assert_eq!(cpu.regs().ar, 0x7FFF); // saturated!
    assert_ne!(cpu.astat & astat::AV, 0);

    cpu.run(&mut bus, 2);
    assert_eq!(cpu.regs().ar, 1);
    assert_ne!(cpu.astat & astat::AV, 0); // latched!

    cpu.run(&mut bus, 3);
    assert_eq!(cpu.regs().ar, 123);
    assert_ne!(cpu.astat & astat::AS, 0);
    assert_eq!(cpu.astat & astat::AV, 0); // latch disabled

    // Run 3 loads + 1 DIVS + 15 DIVQ = 19 cycles (integer 100 / 7 = 14)
    cpu.run(&mut bus, 19);
    assert_eq!(cpu.regs().ay0, 14);

    // Run 3 loads + 1 DIVS + 15 DIVQ = 19 cycles (fractional 0.5 / 1.0 = 0.5)
    cpu.run(&mut bus, 19);
    assert_eq!(cpu.regs().ay0, 0x4000);
}

#[test]
fn mac_fractional_integer_rounding_and_sat_mr() {
    let mut bus = TestDspBus::new();
    // Fractional mode (M_MODE = 0 at reset):
    // 0: MX0 = 0x4000 (+0.5), MY0 = 0x4000 (+0.5)
    // 2: MR = MX0 * MY0 (SS) -> 0x4000 * 0x4000 << 1 = 0x2000_0000 (+0.25 -> MR1 = 0x2000)
    // 3: MX0 = 0x8000 (-1.0), MY0 = 0x8000 (-1.0)
    // 5: MR = MX0 * MY0 (SS) -> 0x00_8000_0000 -> MV=1!
    // 6: IF MV SAT MR -> clamps to 0x00_7FFF_FFFF!
    // 7: ENA M_MODE (integer mode!)
    // 8: MX0 = 100, MY0 = 200
    // 10: MR = MX0 * MY0 (SS) -> 20000 (no left shift!)
    // 11: MR = MR + MX0 * MY0 (SS) -> 40000
    // 12: MX0 = 1, MY0 = 0x8000 -> test RND in integer mode: MR = 0x0001_8000 (odd tie -> rounds to 0x0002_0000!)
    bus.load_pm(
        0,
        &[
            op_load_dreg(0x2, 0x4000),
            op_load_dreg(0x6, 0x4000),
            op_alu_mac(false, 0x04, 0, 0, 0xF),
            op_load_dreg(0x2, 0x8000),
            op_load_dreg(0x6, 0x8000),
            op_alu_mac(false, 0x04, 0, 0, 0xF),
            0x05_0000, // IF MV SAT MR
            op_mode(0, 3, 0, 0, 0, 0, 0),
            op_load_dreg(0x2, 100),
            op_load_dreg(0x6, 200),
            op_alu_mac(false, 0x04, 0, 0, 0xF),
            op_alu_mac(false, 0x08, 0, 0, 0xF),
            op_load_dreg(0xC, 0x0001),          // MR1 = 1
            op_load_dreg(0xB, 0x8000),          // MR0 = 0x8000 (exact halfway to even 2)
            op_load_dreg(0xD, 0x0000),          // MR2 = 0
            op_alu_mac(false, 0x02, 3, 0, 0xF), // MR = MR (RND)
        ],
    );

    let mut cpu = Adsp21xx::new();
    cpu.run(&mut bus, 3);
    assert_eq!(cpu.regs().mr1, 0x2000);
    assert_eq!(cpu.regs().mr0, 0x0000);
    assert_eq!(cpu.astat & astat::MV, 0);

    cpu.run(&mut bus, 3);
    assert_ne!(cpu.astat & astat::MV, 0);
    assert_eq!(cpu.regs().mr_i64(), 0x00_8000_0000);

    cpu.step(&mut bus); // SAT MR
    assert_eq!(cpu.regs().mr_i64(), 0x00_7FFF_FFFF);

    cpu.run(&mut bus, 5);
    assert_eq!(cpu.regs().mr_i64(), 40000);

    cpu.run(&mut bus, 4);
    assert_eq!(cpu.regs().mr1, 0x0002); // rounded to even!
}

#[test]
fn shifter_exp_norm_and_secondary_bank() {
    let mut bus = TestDspBus::new();
    // 0: SI = 0x0400 (bit 10 -> 4 redundant sign bits -> EXP (HI) = -4)
    // 1: SE = EXP SI (HI)      (Type 16: 0x0E_0000 | (0xC << 11) | (0 << 8) | 0xF)
    // 2: SR = NORM SI (HI)     (Type 16: 0x0E_0000 | (0x8 << 11) | (0 << 8) | 0xF) -> 0x4000_0000
    // 3: SR = SR OR LSHIFT SI (LO) BY 0 (Type 15: 0x0F_0000 | (0x3 << 11) | (0 << 8) | 0) -> 0x4000_0400
    // 4: ENA SEC_REG           (switch to secondary bank)
    // 5: AX0 = 0xBEEF
    // 6: DIS SEC_REG           (back to primary bank)
    bus.load_pm(
        0,
        &[
            op_load_dreg(0x8, 0x0400),
            0x0E_0000 | (0xC << 11) | 0xF,
            0x0E_0000 | (0x8 << 11) | 0xF,
            0x0F_0000 | (0x3 << 11),
            op_mode(0, 0, 0, 0, 0, 3, 0),
            op_load_dreg(0x0, 0xBEEF),
            op_mode(0, 0, 0, 0, 0, 2, 0),
        ],
    );

    let mut cpu = Adsp21xx::new();
    cpu.run(&mut bus, 4);
    assert_eq!(cpu.regs().se, -4);
    assert_eq!(cpu.regs().sr1, 0x4000);
    assert_eq!(cpu.regs().sr0, 0x0400);

    cpu.run(&mut bus, 2);
    assert_eq!(cpu.regs().ax0, 0xBEEF);
    assert_eq!(cpu.banks[0].ax0, 0x0000);

    cpu.step(&mut bus);
    assert_eq!(cpu.regs().ax0, 0x0000);
    assert_eq!(cpu.banks[1].ax0, 0xBEEF);
}

#[test]
fn dag_circular_modulo_bitrev_and_nested_do_until_fir() {
    let mut bus = TestDspBus::new();
    // Circular buffer at DM 0x0010..0x0014 (L0 = 5 -> block alignment 8 -> base 0x0010, range [0x10..0x15))
    bus.dm[0x0010] = 2;
    bus.dm[0x0011] = 3;
    bus.dm[0x0012] = 4;
    bus.dm[0x0013] = 5;
    bus.dm[0x0014] = 6;
    // Coefficients in PM at 0x0100..0x0104 (upper 16 bits hold coeff!)
    bus.pm[0x0100] = 10 << 8;
    bus.pm[0x0101] = 20 << 8;
    bus.pm[0x0102] = 30 << 8;
    bus.pm[0x0103] = 40 << 8;
    bus.pm[0x0104] = 50 << 8;

    // Type 1: MR = MR + MX0 * MY0 (SS), MX0 = DM(I0, M0), MY0 = PM(I4, M4)
    // bits 23..22=11, Ddm=2(MX0), Dpm=2(MY0), AMF=0x08, Y=0(MY0), X=0(MX0), Ipm=0(I4), Mpm=0(M4), Idm=0(I0), Mdm=0(M0)
    let op_fir_mac: u32 = 0xC0_0000 | (2 << 20) | (2 << 18) | (0x08 << 13);

    // Program:
    // 0: ENA M_MODE (integer mode)
    // 1: I0 = 0x0010, M0 = 1, L0 = 5
    // 4: I4 = 0x0100, M4 = 1, L4 = 5
    // 7: MR = 0 (AMF=0x01, Y=3)
    // 8: MX0 = DM(I0, M0) (Type 4: 0x60_0000 | dreg=2(MX0)<<4 | i=0 | m=0)
    // 9: MY0 = PM(I4, M4) (Type 5: 0x50_0000 | dreg=6(MY0)<<4 | i=0 | m=0)
    // 10: CNTR = 5
    // 11: DO 12 UNTIL CE
    // 12: op_fir_mac (runs 5 times! computes 2*10 + 3*20 + 4*30 + 5*40 + 6*50 = 20+60+120+200+300 = 700)
    // 13: Test nested DO loops sharing end address 17 (outer 2x, inner 3x -> AR += 1 six times):
    // 13: AR = 0, AY0 = 1
    // 15: CNTR = 2
    // 16: DO 19 UNTIL CE
    // 17: CNTR = 3
    // 18: DO 19 UNTIL CE
    // 19: AR = AR + AY0 (Xop=2(AR), Yop=0(AY0), AMF=0x13)
    bus.load_pm(
        0,
        &[
            op_mode(0, 3, 0, 0, 0, 0, 0),
            op_load_reg(1, 0, 0x0010), // I0
            op_load_reg(1, 4, 1),      // M0
            op_load_reg(1, 8, 5),      // L0
            op_load_reg(2, 0, 0x0100), // I4
            op_load_reg(2, 4, 1),      // M4
            op_load_reg(2, 8, 5),      // L4
            op_alu_mac(false, 0x01, 3, 0, 0xF),
            0x60_0000 | (2 << 4),
            0x50_0000 | (6 << 4),
            op_load_reg(3, 5, 5), // CNTR = 5
            op_do_until(12, 0xE), // DO 12 UNTIL CE
            op_fir_mac,
            op_load_dreg(0xA, 0), // AR = 0
            op_load_dreg(0x4, 1), // AY0 = 1
            op_load_reg(3, 5, 2), // outer CNTR = 2
            op_do_until(19, 0xE), // outer DO 19 UNTIL CE
            op_load_reg(3, 5, 3), // inner CNTR = 3
            op_do_until(19, 0xE), // inner DO 19 UNTIL CE
            op_alu_mac(false, 0x13, 0, 2, 0xF),
        ],
    );

    let mut cpu = Adsp21xx::new();
    // 12 setup instructions + 5 loop iterations = 17 cycles
    cpu.run(&mut bus, 17);
    assert_eq!(cpu.pc, 13);
    assert_eq!(cpu.regs().mr_i64(), 700);
    // Circular buffer wrapped cleanly: 1 pre-read + 5 loop reads = 6 steps mod 5 => offset +1 (0x0011)
    assert_eq!(cpu.i[0], 0x0011);
    assert_eq!(cpu.i[4], 0x0101);
    assert_eq!(cpu.loop_sp, 0);

    // Run nested loops: 4 setup (13..16) + 2 * (2 inner setup + 3 body) = 14 cycles
    cpu.run(&mut bus, 14);
    assert_eq!(cpu.pc, 20);
    assert_eq!(cpu.regs().ar, 6);
    assert_eq!(cpu.loop_sp, 0);
    assert_eq!(cpu.pc_sp, 0);

    // Verify BIT_REV on DAG1 (I0 = 0x0001 -> reversed 14-bit = 0x2000)
    cpu.i[0] = 0x0001;
    cpu.mstat |= mstat::BIT_REV;
    assert_eq!(cpu.dag_effective_addr(0), 0x2000);
}

#[test]
fn sport1_autobuffer_dma_timer_idle_fastforward_and_savestate() {
    let mut bus = TestDspBus::new();
    // 4-sample circular audio buffer at DM 0x0200..0x0203
    bus.dm[0x0200] = 0x1111;
    bus.dm[0x0201] = 0x2222;
    bus.dm[0x0202] = 0x3333;
    bus.dm[0x0203] = 0x4444;
    // Queue 2 RX samples
    bus.rx1_in.push_back(0xAAAA);
    bus.rx1_in.push_back(0xBBBB);

    // Vector 0x0010 (SPORT1 TX IRQ): increment AX1, RTI
    bus.load_pm(
        0x0010,
        &[
            op_alu_mac(false, 0x11, 0, 0, 0xF), // AR = AY0 + 1
            0x0D_004A,                          // AY0 = AR (Type 17: grp 0->0, dst=0x4, src=0xA)
            0x0A_001F,                          // RTI (Type 20: T=1, cond=TRUE)
        ],
    );
    // Vector 0x0018 (TIMER IRQ): increment AX0 (via AY1 + 1 -> AR -> AY1), RTI
    bus.load_pm(
        0x0018,
        &[
            op_alu_mac(false, 0x11, 1, 0, 0xF), // AR = AY1 + 1
            0x0D_005A,                          // AY1 = AR (Type 17: grp 0->0, dst=0x5, src=0xA)
            0x0A_001F,                          // RTI
        ],
    );

    // Main program at 0x0020:
    // Setup SPORT1:
    //   I1 = 0x0200, M1 = 1, L1 = 4 (TX autobuffer circular buffer)
    //   I2 = 0x0300, M2 = 1, L2 = 4 (RX autobuffer buffer)
    //   SPORT1_CTRL (0x3FF2) = ISCLK (0x4000) | SLEN=15 (0x000F) => 16 bits * 2*(SCLKDIV+1)
    //   SPORT1_SCLKDIV (0x3FF1) = 0 => 32 cycles per word!
    //   SPORT1_AUTOBUF (0x3FEF) = TX_EN (bit 1) | RX_EN (bit 0) | RMREG=2 (2<<2) | RIREG=2 (2<<4) | TMREG=1 (1<<7) | TIREG=1 (1<<9)
    //   SYSCTRL (0x3FFF) = 0x0800 (enable SPORT1)
    // Setup Timer:
    //   TSCALE = 1 (prescale 2), TPERIOD = 50, TCOUNT = 50 (fires every 100 cycles)
    //   IMASK = SPORT1_TX | TIMER
    //   ENA TIMER
    //   IDLE loop: JUMP 0x0020+end
    let autobuf_val: u16 = 0x0003 | (2 << 2) | (2 << 4) | (1 << 7) | (1 << 9);
    bus.load_pm(
        0x0000,
        &[0x18_020F], // JUMP 0x0020 (TRUE)
    );
    bus.load_pm(
        0x0020,
        &[
            op_load_reg(1, 1, 0x0200), // I1 = 0x0200
            op_load_reg(1, 5, 1),      // M1 = 1
            op_load_reg(1, 9, 4),      // L1 = 4
            op_load_reg(1, 2, 0x0300), // I2 = 0x0300
            op_load_reg(1, 6, 1),      // M2 = 1
            op_load_reg(1, 10, 4),     // L2 = 4
            op_load_dreg(0x0, 0x400F), // AX0 = SPORT1_CTRL
            op_dm_write_dir(mmio::SPORT1_CTRL, 0, 0),
            op_load_dreg(0x0, 0x0000), // SCLKDIV = 0 -> 32 cyc/word
            op_dm_write_dir(mmio::SPORT1_SCLKDIV, 0, 0),
            op_load_dreg(0x0, autobuf_val),
            op_dm_write_dir(mmio::SPORT1_AUTOBUF, 0, 0),
            op_load_dreg(0x0, 0x0800), // SYSCTRL = SPORT1 enable
            op_dm_write_dir(mmio::SYSCTRL, 0, 0),
            op_load_dreg(0x0, 1), // TSCALE = 1
            op_dm_write_dir(mmio::TSCALE, 0, 0),
            op_load_dreg(0x0, 50), // TPERIOD = 50
            op_dm_write_dir(mmio::TPERIOD, 0, 0),
            op_dm_write_dir(mmio::TCOUNT, 0, 0),
            op_load_reg(3, 3, u16::from(imask::SPORT1_TX_IRQ1 | imask::TIMER)),
            op_mode(3, 0, 0, 0, 0, 0, 0), // ENA TIMER
            0x02_8000,                    // IDLE (at 0x0035)
            0x18_035F,                    // JUMP 0x0035 (loop back to IDLE!)
        ],
    );

    let mut cpu = Adsp21xx::new();
    cpu.icntl = icntl::NEST;
    // Run 300 cycles (setup ~22 cycles + IDLE fast-forward across ~8 SPORT1 words and ~2 timer IRQs)
    cpu.run(&mut bus, 300);

    // At least 8 SPORT1 TX words streamed in exact circular order (2 full 4-word wraps)!
    assert!(bus.tx1_out.len() >= 8, "tx1_out len = {}", bus.tx1_out.len());
    assert_eq!(
        &bus.tx1_out[0..8],
        &[0x1111, 0x2222, 0x3333, 0x4444, 0x1111, 0x2222, 0x3333, 0x4444]
    );
    // SPORT1 RX autobuffer wrote the 2 queued samples to DM 0x0300..0x0301!
    assert_eq!(bus.dm[0x0300], 0xAAAA);
    assert_eq!(bus.dm[0x0301], 0xBBBB);
    // SPORT1 TX wrap ISR ran at least twice (AY0 >= 2) and Timer ISR ran at least twice (AY1 >= 2)!
    assert!(cpu.regs().ay0 >= 2, "SPORT1 TX IRQ count = {}", cpu.regs().ay0);
    assert!(cpu.regs().ay1 >= 2, "Timer IRQ count = {}", cpu.regs().ay1);

    // Savestate roundtrip verification
    let mut save_io = StateIo::save();
    cpu.state(&mut save_io);
    let bytes = save_io.into_bytes();

    let mut restored = Adsp21xx::new();
    let mut load_io = StateIo::load(bytes);
    restored.state(&mut load_io);
    assert!(load_io.failed().is_none());
    assert_eq!(restored, cpu);
}

#[test]
fn call_rts_indirect_jump_ifc_and_flag_out() {
    let mut bus = TestDspBus::new();
    // 0: CALL 0x0010 (TRUE)
    // 1: I4 = 0x0020
    // 2: JUMP (I4) (TRUE)
    // 0x0010: AX0 = 0x1234, RTS (TRUE)
    // 0x0020: SET FL0 & FL2 (0x02_0033), IFC = force IRQ2 (0x2000), TRAP
    bus.load_pm(
        0x0000,
        &[
            0x1C_010F,                 // CALL 0x0010 (TRUE)
            op_load_reg(2, 0, 0x0020), // I4 = 0x0020
            0x0B_000F,                 // JUMP (I4) (TRUE)
        ],
    );
    bus.load_pm(
        0x0010,
        &[
            op_load_dreg(0x0, 0x1234),
            0x0A_000F, // RTS (TRUE)
        ],
    );
    bus.load_pm(
        0x0020,
        &[
            0x02_0033,                  // SET FL2, SET FL0
            op_load_reg(3, 12, 0x2000), // IFC = force bit 5 (IRQ2)
            0x03_0000,                  // TRAP
        ],
    );

    let mut cpu = Adsp21xx::new();
    cpu.run(&mut bus, 8);
    assert_eq!(cpu.regs().ax0, 0x1234);
    assert_eq!(cpu.flag_pins, 0b101);
    assert_eq!(bus.flags_log, vec![0b101]);
    assert_ne!(cpu.irq_latch & imask::IRQ2, 0);
    assert!(cpu.trapped);
}

#[test]
fn type1_type8_type14_type17_owrcntr_and_norm_lo() {
    let mut bus = TestDspBus::new();
    bus.dm[0x0100] = 0x1234;
    bus.pm[0x0200] = 0x0056_7800; // PM word (high 16 bits = 0x5678)

    // Test Type 1 dual data move (0xC0..=0xFF): bits 21..18 = dreg_dm (AX0=0), bits 17..16 = dreg_pm (AY0=0)
    //   dreg_dm = AX0 (0), dreg_pm = AY0 (0), i1 = I0 (0), m1 = M0 (0), i2 = I4 (0), m2 = M4 (0), alu = NOP (0)
    //   0xC0_0000: AX0 = DM(I0, M0), AY0 = PM(I4, M4)
    // Test Type 8 register move with ALU (0x0D_xxxx): dst in bits 7..4, src in bits 3..0
    //   0x0D_0010: AX1 = AX0 (dst=1, src=0)
    // Test Type 14 (non-data reg to/from reg): grp3 reg 13 (OWRCNTR) = AX0 without pushing CNTR stack
    //   First load CNTR = 5 via reg load (grp=3, reg=2), then OWRCNTR = AX1 (Type 17: 0x0D_30D1 -> dst_grp=3, src_grp=0, dst=13, src=1)
    // Test NORM (LO) (sf=0xA, HI=0 -> logical shift of SR0/SI)
    bus.load_pm(
        0x0000,
        &[
            op_load_reg(1, 0, 0x0100), // I0 = 0x0100
            op_load_reg(1, 4, 1),      // M0 = 1
            op_load_reg(2, 0, 0x0200), // I4 = 0x0200
            op_load_reg(2, 4, 1),      // M4 = 1
            0xC0_0000,                 // Type 1: AX0 = DM(I0, M0), AY0 = PM(I4, M4)
            0x0D_0010,                 // Type 17: AX1 = AX0 (dst=1, src=0)
            op_load_reg(3, 2, 0x0005), // CNTR = 5 (pushes old CNTR)
            0x0D_0CD1,                 // Type 17: OWRCNTR = AX1 (dgp=3<<10=0x0C00, dst=13, src=1)
            // Type 16 conditional NORM (LO): 0x0E_0000 | (sf << 11) | (xop << 8) | cond
            //   sf = 0xA (NORM LO, no OR), xop = 0 (SI), cond = 0xF (TRUE)
            op_load_dreg(0x8, 0x8000), // SI = 0x8000
            op_load_dreg(0x9, 0x0004), // SE = +4 => NORM shifts by -SE = -4 (logical right shift 4)
            0x0E_500F, // SR = NORM SI (LO) -> logical 0x8000 >> 4 => SR0 = 0x0800, SR1 = 0
        ],
    );

    let mut cpu = Adsp21xx::new();
    cpu.run(&mut bus, 11);

    assert_eq!(cpu.regs().ax0, 0x1234);
    assert_eq!(cpu.regs().ay0, 0x5678);
    assert_eq!(cpu.regs().ax1, 0x1234);
    assert_eq!(cpu.cntr, 0x1234);
    assert_eq!(cpu.regs().sr0, 0x0800);
    assert_eq!(cpu.regs().sr1, 0x0000);
}

/// A program with a polling loop (`AR = I1; AF = AR - AY0; IF LT JUMP`) that a SPORT1
/// autobuffer and the timer break, and a one-instruction `NOP` delay loop after it.
fn poll_and_delay_program(bus: &mut TestDspBus) {
    bus.load_pm(0x0000, &[0x18_020F]); // JUMP 0x0020
    // Vector 0x0018 (TIMER): AR = AY1 + 1, AY1 = AR, RTI.
    bus.load_pm(0x0018, &[op_alu_mac(false, 0x11, 1, 0, 0xF), 0x0D_005A, 0x0A_001F]);
    let autobuf_val: u16 = 0x0002 | (1 << 7) | (1 << 9);
    bus.load_pm(
        0x0020,
        &[
            op_load_reg(1, 1, 0x0200), // I1 = 0x0200
            op_load_reg(1, 5, 1),      // M1 = 1
            op_load_reg(1, 9, 0),      // L1 = 0
            op_load_dreg(0x0, 0x400F),
            op_dm_write_dir(mmio::SPORT1_CTRL, 0, 0),
            op_load_dreg(0x0, 0x0003),
            op_dm_write_dir(mmio::SPORT1_SCLKDIV, 0, 0),
            op_load_dreg(0x0, autobuf_val),
            op_dm_write_dir(mmio::SPORT1_AUTOBUF, 0, 0),
            op_load_dreg(0x0, 0x0800),
            op_dm_write_dir(mmio::SYSCTRL, 0, 0),
            op_load_dreg(0x0, 3),
            op_dm_write_dir(mmio::TSCALE, 0, 0),
            op_load_dreg(0x0, 97),
            op_dm_write_dir(mmio::TPERIOD, 0, 0),
            op_dm_write_dir(mmio::TCOUNT, 0, 0),
            op_load_reg(3, 3, u16::from(imask::TIMER)),
            op_mode(3, 0, 0, 0, 0, 0, 0),      // ENA TIMER
            op_load_dreg(0x4, 0x0208),         // AY0 = 0x0208 (0x0032)
            0x0D_01A1,                         // AR = I1 (Type 17: grp 1 -> 0) (0x0033)
            op_alu_mac(true, 0x17, 0, 2, 0xF), // AF = AR - AY0
            0x18_0334,                         // IF LT JUMP 0x0033
            0x3C_0055,                         // CNTR = 5 (0x0036)
            op_do_until(0x0038, 0xE),          // DO 0x0038 UNTIL CE
            0x00_0000,                         // NOP (0x0038)
            op_load_dreg(0x1, 0x1234),         // AX1 = 0x1234
            0x18_036F,                         // JUMP 0x0036
        ],
    );
}

#[test]
fn polling_and_nop_loops_run_ahead_to_the_same_state_as_single_steps() {
    let mut a_bus = TestDspBus::new();
    poll_and_delay_program(&mut a_bus);
    let mut b_bus = TestDspBus::new();
    poll_and_delay_program(&mut b_bus);
    let mut a = Adsp21xx::new();
    let mut b = Adsp21xx::new();
    for chunk in [1u32, 7, 64, 300, 1000, 4096] {
        a.run(&mut a_bus, chunk);
        for _ in 0..chunk {
            b.step(&mut b_bus);
        }
        assert_eq!(a, b, "after a run of {chunk}");
        assert_eq!(a_bus.tx1_out, b_bus.tx1_out);
    }
    assert!(a.regs().ay1 > 0, "the timer interrupted the loops");
    assert_eq!(a.regs().ax1, 0x1234, "the polling loop ended and the delay loop ran");
}
