//! Instruction decoder and execution engine for [`Upd7725`].

use crate::{Upd7725, sr};

impl Upd7725 {
    /// Execute one instruction and return `true` if it is a self-looping wait
    /// (such as `JRQM self`, `JNRQM self`, or `JMP self`) that cannot make
    /// internal progress without host interaction.
    pub(crate) fn step_inner(&mut self) -> bool {
        let pc_mask = self.model.pc_mask();
        let cur_pc = self.pc & pc_mask;
        let opcode = self.prg[usize::from(cur_pc)];
        self.pc = cur_pc.wrapping_add(1) & pc_mask;

        match (opcode >> 22) & 0x3 {
            0 => {
                self.exec_op_rt(opcode, false);
                false
            }
            1 => {
                self.exec_op_rt(opcode, true);
                false
            }
            2 => self.exec_jp(opcode, cur_pc),
            _ => {
                self.exec_ld(opcode);
                false
            }
        }
    }

    /// Execute an `OP` (`is_ret == false`) or `RT` (`is_ret == true`) instruction.
    fn exec_op_rt(&mut self, opcode: u32, is_ret: bool) {
        let p_sel = (opcode >> 20) & 0x3;
        let alu_op = (opcode >> 16) & 0xF;
        let asl = (opcode >> 15) & 0x1;
        let dpl = (opcode >> 13) & 0x3;
        let dphm = ((opcode >> 9) & 0xF) as u16;
        let rpdcr = (opcode >> 8) & 0x1;
        let src = (opcode >> 4) & 0xF;
        let dst = opcode & 0xF;

        let dp_mask = self.model.dp_mask();
        let rp_mask = self.model.rp_mask();

        // 1. Place source register onto the Internal Data Bus (IDB).
        let idb = self.read_src(src);

        // 2. Select ALU P input before any DST/pointer updates.
        let p = match p_sel {
            0 => self.dram[usize::from(self.dp & dp_mask)],
            1 => idb,
            2 => self.m,
            _ => self.n,
        };

        // 3. Execute ALU operation (alu_op == 0 is NOP and leaves flags untouched).
        if alu_op != 0 {
            self.exec_alu(alu_op, asl != 0, p);
        }

        // 4. Write IDB to destination (overrides ALU register write if targeting same acc).
        self.write_dst(dst, idb);

        // 5. Update DP (unless DST loaded DP directly) and RP (unless DST loaded RP directly).
        if dst != 4 {
            let low = match dpl {
                0 => self.dp & 0x000F,
                1 => self.dp.wrapping_add(1) & 0x000F,
                2 => self.dp.wrapping_sub(1) & 0x000F,
                _ => 0,
            };
            self.dp = ((self.dp & !0x000F) | low) ^ (dphm << 4);
            self.dp &= dp_mask;
        }
        if dst != 5 && rpdcr != 0 {
            self.rp = self.rp.wrapping_sub(1) & rp_mask;
        }

        // 6. Latch pipelined 16x16 -> 31-bit signed multiplier result for the next cycle.
        self.update_mul();

        // 7. Return from subroutine on `RT`.
        if is_ret {
            let sp_mask = self.model.sp_mask();
            self.sp = self.sp.wrapping_sub(1) & sp_mask;
            self.pc = self.stack[usize::from(self.sp)] & self.model.pc_mask();
        }
    }

    /// Execute a `LD` (load 16-bit immediate) instruction.
    fn exec_ld(&mut self, opcode: u32) {
        let imm = ((opcode >> 6) & 0xFFFF) as u16;
        let dst = opcode & 0xF;
        self.write_dst(dst, imm);
        self.update_mul();
    }

    /// Execute a `JP` (conditional/unconditional jump or subroutine call) instruction.
    fn exec_jp(&mut self, opcode: u32, cur_pc: u16) -> bool {
        let brch = (opcode >> 13) & 0x1FF;
        let na = ((opcode >> 2) & 0x7FF) as u16;
        let bank = (opcode & 0x3) as u16;
        let pc_mask = self.model.pc_mask();

        let jpl = ((bank << 11) | na) & pc_mask;
        let jps = ((self.pc & 0x2000) | jpl) & pc_mask;

        match brch {
            // JMPSO: jump to program origin 0.
            0x000 => {
                self.pc = 0;
                false
            }
            // JMP (lower 8K on uPD96050, full 2K on uPD7725).
            0x100 => {
                self.pc = jpl;
                self.pc == cur_pc
            }
            // HJMP (upper 8K on uPD96050).
            0x101 => {
                self.pc = (0x2000 | jpl) & pc_mask;
                self.pc == cur_pc
            }
            // CALL (lower 8K on uPD96050, full 2K on uPD7725).
            0x140 => {
                let sp_mask = self.model.sp_mask();
                let idx = usize::from(self.sp & sp_mask);
                self.stack[idx] = self.pc;
                self.sp = self.sp.wrapping_add(1) & sp_mask;
                self.pc = jpl;
                false
            }
            // HCALL (upper 8K on uPD96050).
            0x141 => {
                let sp_mask = self.model.sp_mask();
                let idx = usize::from(self.sp & sp_mask);
                self.stack[idx] = self.pc;
                self.sp = self.sp.wrapping_add(1) & sp_mask;
                self.pc = (0x2000 | jpl) & pc_mask;
                false
            }
            _ => {
                let taken = match brch {
                    0x080 => !self.flaga.c,
                    0x082 => self.flaga.c,
                    0x084 => !self.flagb.c,
                    0x086 => self.flagb.c,
                    0x088 => !self.flaga.z,
                    0x08A => self.flaga.z,
                    0x08C => !self.flagb.z,
                    0x08E => self.flagb.z,
                    0x090 => !self.flaga.ov0,
                    0x092 => self.flaga.ov0,
                    0x094 => !self.flagb.ov0,
                    0x096 => self.flagb.ov0,
                    0x098 => !self.flaga.ov1,
                    0x09A => self.flaga.ov1,
                    0x09C => !self.flagb.ov1,
                    0x09E => self.flagb.ov1,
                    0x0A0 => !self.flaga.s0,
                    0x0A2 => self.flaga.s0,
                    0x0A4 => !self.flagb.s0,
                    0x0A6 => self.flagb.s0,
                    0x0A8 => !self.flaga.s1,
                    0x0AA => self.flaga.s1,
                    0x0AC => !self.flagb.s1,
                    0x0AE => self.flagb.s1,
                    0x0B0 => (self.dp & 0x000F) == 0,
                    0x0B1 => (self.dp & 0x000F) != 0,
                    0x0B2 => (self.dp & 0x000F) == 0x000F,
                    0x0B3 => (self.dp & 0x000F) != 0x000F,
                    0x0B4 => !self.siack,
                    0x0B6 => self.siack,
                    0x0B8 => !self.soack,
                    0x0BA => self.soack,
                    0x0BC => (self.sr & sr::RQM) == 0,
                    0x0BE => (self.sr & sr::RQM) != 0,
                    _ => false,
                };
                if taken {
                    self.pc = jps;
                    self.pc == cur_pc && matches!(brch, 0x0BC | 0x0BE)
                } else {
                    false
                }
            }
        }
    }

    /// Execute ALU operation `1..=15` against accumulator A (`!use_b`) or B (`use_b`).
    fn exec_alu(&mut self, alu_op: u32, use_b: bool, p: u16) {
        let (q, other_c) = if use_b { (self.b, self.flaga.c) } else { (self.a, self.flagb.c) };

        let (result, carry, is_arith, ov0) = match alu_op {
            // 1: OR
            1 => (q | p, false, false, false),
            // 2: AND
            2 => (q & p, false, false, false),
            // 3: XOR
            3 => (q ^ p, false, false, false),
            // 4: SUB (Q - P)
            4 => {
                let (r, borrow) = q.overflowing_sub(p);
                let ov = ((q ^ p) & (q ^ r) & 0x8000) != 0;
                (r, borrow, true, ov)
            }
            // 5: ADD (Q + P)
            5 => {
                let (r, c) = q.overflowing_add(p);
                let ov = ((q ^ r) & (p ^ r) & 0x8000) != 0;
                (r, c, true, ov)
            }
            // 6: SBB (Q - P - other_c)
            6 => {
                let wide = i32::from(q) - i32::from(p) - i32::from(other_c);
                let r = wide as u16;
                let borrow = wide < 0;
                let ov = ((q ^ p) & (q ^ r) & 0x8000) != 0;
                (r, borrow, true, ov)
            }
            // 7: ADC (Q + P + other_c)
            7 => {
                let wide = u32::from(q) + u32::from(p) + u32::from(other_c);
                let r = wide as u16;
                let c = wide > 0xFFFF;
                let ov = ((q ^ r) & (p ^ r) & 0x8000) != 0;
                (r, c, true, ov)
            }
            // 8: DEC (Q - 1)
            8 => {
                let (r, borrow) = q.overflowing_sub(1);
                let ov = q == 0x8000;
                (r, borrow, true, ov)
            }
            // 9: INC (Q + 1)
            9 => {
                let (r, c) = q.overflowing_add(1);
                let ov = q == 0x7FFF;
                (r, c, true, ov)
            }
            // 10: CMP (1's complement / bitwise NOT)
            10 => (!q, false, false, false),
            // 11: SHR1 (arithmetic shift right by 1)
            11 => {
                let r = ((q as i16) >> 1) as u16;
                (r, (q & 1) != 0, false, false)
            }
            // 12: SHL1 (shift left by 1 with other accumulator's carry into bit 0)
            12 => {
                let r = (q << 1) | u16::from(other_c);
                (r, (q & 0x8000) != 0, false, false)
            }
            // 13: SHL2 (shift left by 2, hardware fills bits 1..=0 with 1s)
            13 => ((q << 2) | 0x0003, false, false, false),
            // 14: SHL4 (shift left by 4, hardware fills bits 3..=0 with 1s)
            14 => ((q << 4) | 0x000F, false, false, false),
            // 15: XCHG (swap high and low bytes)
            _ => (q.rotate_left(8), false, false, false),
        };

        let f = if use_b {
            self.b = result;
            &mut self.flagb
        } else {
            self.a = result;
            &mut self.flaga
        };

        f.z = result == 0;
        f.c = carry;
        f.s0 = (result & 0x8000) != 0;

        if is_arith {
            f.ov0 = ov0;
            if ov0 {
                if f.ov1 && f.s1 == f.s0 {
                    f.ov1 = false;
                } else {
                    f.ov1 = true;
                    f.s1 = !f.s0;
                }
            } else if !f.ov1 {
                f.s1 = f.s0;
            }
        } else {
            f.ov0 = false;
            f.ov1 = false;
            f.s1 = f.s0;
        }
    }

    /// Read a 16-bit value from `SRC` (`0..=15`) onto `IDB`.
    fn read_src(&mut self, src: u32) -> u16 {
        match src {
            0 => self.trb,
            1 => self.a,
            2 => self.b,
            3 => self.tr,
            4 => self.dp,
            5 => self.rp,
            6 => self.drom[usize::from(self.rp & self.model.rp_mask())],
            7 => {
                if self.flaga.s1 {
                    0x8000
                } else {
                    0x7FFF
                }
            }
            8 => {
                self.sr |= sr::RQM;
                self.dr
            }
            9 => self.dr,
            10 => self.sr,
            11 | 12 => self.si,
            13 => self.k,
            14 => self.l,
            _ => self.dram[usize::from(self.dp & self.model.dp_mask())],
        }
    }

    /// Write a 16-bit value from `IDB` (or `LD` immediate) into `DST` (`0..=15`).
    fn write_dst(&mut self, dst: u32, val: u16) {
        let dp_mask = self.model.dp_mask();
        let rp_mask = self.model.rp_mask();
        match dst {
            0 => {}
            1 => self.a = val,
            2 => self.b = val,
            3 => self.tr = val,
            4 => self.dp = val & dp_mask,
            5 => self.rp = val & rp_mask,
            6 => {
                self.dr = val;
                self.sr |= sr::RQM;
            }
            7 => {
                self.sr = (self.sr & !sr::WRITABLE_MASK) | (val & sr::WRITABLE_MASK);
            }
            8 | 9 => self.so = val,
            10 => self.k = val,
            11 => {
                self.k = val;
                self.l = self.drom[usize::from(self.rp & rp_mask)];
            }
            12 => {
                self.k = self.dram[usize::from((self.dp | 0x0040) & dp_mask)];
                self.l = val;
            }
            13 => self.l = val,
            14 => self.trb = val,
            _ => {
                self.dram[usize::from(self.dp & dp_mask)] = val;
            }
        }
    }

    /// Compute the 16x16 -> 31-bit signed multiplier output `M:N` from `K * L`.
    #[inline]
    fn update_mul(&mut self) {
        let prod = i32::from(self.k as i16) * i32::from(self.l as i16);
        self.m = (prod >> 15) as u16;
        self.n = ((prod as u32) << 1) as u16;
    }
}
