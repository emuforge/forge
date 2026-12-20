//! Instruction decoding and execution for the NEC V20 / V30 / V33 / V25 / V35 / V30MZ family.
//!
//! Implements the full Intel 80186 / NEC V30MZ real-mode instruction set plus NEC V20/V30/V33/
//! V25/V35 extensions:
//! - `0x0F 0x10..=0x1F`: `TEST1`, `CLR1`, `SET1`, `NOT1` (register `CL` and immediate bit index)
//! - `0x0F 0x20`, `0x0F 0x22`, `0x0F 0x26`: packed BCD string ops `ADD4S`, `SUB4S`, `CMP4S`
//! - `0x0F 0x28`, `0x0F 0x2A`: packed BCD nibble rotates `ROL4`, `ROR4`
//! - `0x0F 0x31`, `0x0F 0x33`, `0x0F 0x39`, `0x0F 0x3B`: bitfield `INS` and `EXT`
//! - `0x0F 0xFF`: `BRKEM` (enter 8080 emulation mode, clearing `MD`)
//! - NEC V25 / V35 MCU extensions: `0x0F 0x25` (`MOVSPA`), `0x0F 0x2D` (`BRKCS`),
//!   `0x0F 0x91` (`RETRBI`), `0x0F 0x92` (`FINT`), `0x0F 0x94` (`TSKSW`), `0x0F 0x95` (`MOVSPB`),
//!   `0x0F 0x9C` (`BTCLR`), `0x0F 0x9E` (`STOP`)
//! - `0x64` / `0x65`: `REPNC` / `REPC` string repeat prefixes
//! - `0xD8..=0xDF` (`FPO1`) and `0x66` / `0x67` (`FPO2`) coprocessor escapes
//! - 8080 emulation mode `RETEM` (`0xED 0xFD`) and `CALLN` (`0xED 0xED imm8`)

use crate::{Bus, RepMode, RmLoc, SZP8_TABLE, V30, flag, reg16, seg};

/// 256-bit mask of all primary prefix bytes (`0x26`, `0x2E`, `0x36`, `0x3E`, `0x64`, `0x65`,
/// `0xF0`, `0xF2`, `0xF3`) so non-prefixed instructions bypass the prefix loop in 2 instructions.
const PREFIX_BITS: [u64; 4] = [
    (1 << 0x26) | (1 << 0x2E) | (1 << 0x36) | (1 << 0x3E),
    (1 << (0x64 - 64)) | (1 << (0x65 - 64)),
    0,
    (1 << (0xF0 - 192)) | (1 << (0xF2 - 192)) | (1 << (0xF3 - 192)),
];

impl V30 {
    /// Runs one instruction and returns its clocks. `icount` is the time left in the run on the
    /// V20/V30/V33, which counts clocks as MAME does ([`V30::nec_op_clocks`]).
    pub(crate) fn exec_instruction<B: Bus>(
        &mut self,
        bus: &mut B,
        rep_budget: u32,
        icount: i64,
    ) -> u32 {
        let start_ip = self.ip;
        let has_nec = self.model.has_nec_extensions();
        let col = self.nec_col();
        let mut seg_override: Option<usize> = None;
        let mut rep = RepMode::None;
        let mut prefix_cycles: u32 = 0;
        // MAME: 2 clocks for each segment prefix.
        let mut nec_prefix: u32 = 0;
        self.t_int = 0;
        self.t_taken = false;

        let first = self.fetch_op_u8(bus);
        let opcode = if ((PREFIX_BITS[usize::from(first >> 6)] >> (first & 63)) & 1) == 0 {
            first
        } else {
            let mut op = first;
            // Decode prefixes (capped to avoid infinite prefix loops on corrupt memory).
            loop {
                match op {
                    0x26 => {
                        seg_override = Some(seg::ES);
                        prefix_cycles += 1;
                        nec_prefix += 2;
                    }
                    0x2E => {
                        seg_override = Some(seg::CS);
                        prefix_cycles += 1;
                        nec_prefix += 2;
                    }
                    0x36 => {
                        seg_override = Some(seg::SS);
                        prefix_cycles += 1;
                        nec_prefix += 2;
                    }
                    0x3E => {
                        seg_override = Some(seg::DS);
                        prefix_cycles += 1;
                        nec_prefix += 2;
                    }
                    0x64 if has_nec => {
                        rep = RepMode::RepNc;
                        prefix_cycles += 1;
                    }
                    0x65 if has_nec => {
                        rep = RepMode::RepC;
                        prefix_cycles += 1;
                    }
                    0xF0 => {
                        if col.is_some() {
                            // MAME `i_lock`: an instruction of its own that holds interrupts off.
                            self.irq_inhibit = true;
                            return nec_prefix + 2;
                        }
                        // LOCK prefix
                        prefix_cycles += 1;
                    }
                    0xF2 => {
                        rep = RepMode::RepNe;
                        prefix_cycles += 1;
                    }
                    0xF3 => {
                        rep = RepMode::RepE;
                        prefix_cycles += 1;
                    }
                    _ => break op,
                }
                if prefix_cycles >= 15 {
                    // Pathological prefix stream: advance past prefixes cleanly.
                    return prefix_cycles;
                }
                op = self.fetch_op_u8(bus);
            }
        };

        if let Some(col) = col {
            if matches!(opcode, 0x6C..=0x6F | 0xA4..=0xA7 | 0xAA..=0xAF) {
                return self.nec_string(
                    bus,
                    col,
                    opcode,
                    rep,
                    seg_override,
                    start_ip,
                    nec_prefix,
                    icount,
                );
            }
            if matches!(opcode, 0x63 | 0xF1) {
                // MAME `i_invalid`.
                return nec_prefix + 10;
            }
        }

        let op_cycles = match opcode {
            // --- ALU r/m, r / r, r/m / acc, imm (0x00..=0x3F) ---
            0x00 | 0x08 | 0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 => {
                let op = (opcode >> 3) & 7;
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.read_rm8(bus, loc);
                let b = self.r8(reg);
                let res = self.alu8(op, a, b);
                if op != 7 {
                    self.write_rm8(bus, loc, res);
                }
                1 + ea_c + usize::from(!matches!(loc, RmLoc::Reg(_))) as u32 * 2
            }
            0x01 | 0x09 | 0x11 | 0x19 | 0x21 | 0x29 | 0x31 | 0x39 => {
                let op = (opcode >> 3) & 7;
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.read_rm16(bus, loc);
                let b = self.r16(reg);
                let res = self.alu16(op, a, b);
                if op != 7 {
                    self.write_rm16(bus, loc, res);
                }
                1 + ea_c + usize::from(!matches!(loc, RmLoc::Reg(_))) as u32 * 2
            }
            0x02 | 0x0A | 0x12 | 0x1A | 0x22 | 0x2A | 0x32 | 0x3A => {
                let op = (opcode >> 3) & 7;
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.r8(reg);
                let b = self.read_rm8(bus, loc);
                let res = self.alu8(op, a, b);
                if op != 7 {
                    self.set_r8(reg, res);
                }
                1 + ea_c
            }
            0x03 | 0x0B | 0x13 | 0x1B | 0x23 | 0x2B | 0x33 | 0x3B => {
                let op = (opcode >> 3) & 7;
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.r16(reg);
                let b = self.read_rm16(bus, loc);
                let res = self.alu16(op, a, b);
                if op != 7 {
                    self.set_r16(reg, res);
                }
                1 + ea_c
            }
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => {
                let op = (opcode >> 3) & 7;
                let imm = self.fetch_u8(bus);
                let a = self.r8(0);
                let res = self.alu8(op, a, imm);
                if op != 7 {
                    self.set_r8(0, res);
                }
                1
            }
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => {
                let op = (opcode >> 3) & 7;
                let imm = self.fetch_u16(bus);
                let a = self.r16(reg16::AX);
                let res = self.alu16(op, a, imm);
                if op != 7 {
                    self.set_r16(reg16::AX, res);
                }
                1
            }

            // --- PUSH/POP segment registers & 0x0F NEC extended prefix ---
            0x06 => {
                self.push(bus, self.sreg[seg::ES]);
                2
            }
            0x07 => {
                let v = self.pop(bus);
                self.sreg[seg::ES] = v;
                3
            }
            0x0E => {
                self.push(bus, self.sreg[seg::CS]);
                2
            }
            0x0F => {
                if has_nec {
                    self.exec_nec_0f(bus, seg_override)
                } else {
                    // On V30MZ, 0x0F is undefined/NOP (not 286 prefix, not 8086 POP CS).
                    1
                }
            }
            0x16 => {
                self.push(bus, self.sreg[seg::SS]);
                2
            }
            0x17 => {
                let v = self.pop(bus);
                self.sreg[seg::SS] = v;
                self.irq_inhibit = true;
                3
            }
            0x1E => {
                self.push(bus, self.sreg[seg::DS]);
                2
            }
            0x1F => {
                let v = self.pop(bus);
                self.sreg[seg::DS] = v;
                3
            }

            // --- BCD / ASCII adjust ---
            0x27 => {
                self.daa();
                10
            }
            0x2F => {
                self.das();
                10
            }
            0x37 => {
                self.aaa();
                9
            }
            0x3F => {
                self.aas();
                9
            }

            // --- INC / DEC r16 ---
            0x40..=0x47 => {
                let r = usize::from(opcode & 7);
                let v = self.inc16(self.r16(r));
                self.set_r16(r, v);
                1
            }
            0x48..=0x4F => {
                let r = usize::from(opcode & 7);
                let v = self.dec16(self.r16(r));
                self.set_r16(r, v);
                1
            }

            // --- PUSH / POP r16 (80186/V30 PUSH SP pushes pre-decrement SP) ---
            0x50..=0x57 => {
                let r = usize::from(opcode & 7);
                let v = self.r16(r);
                self.push(bus, v);
                1
            }
            0x58..=0x5F => {
                let r = usize::from(opcode & 7);
                let v = self.pop(bus);
                self.set_r16(r, v);
                1
            }

            // --- 80186 / V30 extended instructions (0x60..=0x6F) ---
            0x60 => {
                // PUSHA
                let sp = self.gpr[reg16::SP];
                let ax = self.gpr[reg16::AX];
                let cx = self.gpr[reg16::CX];
                let dx = self.gpr[reg16::DX];
                let bx = self.gpr[reg16::BX];
                let bp = self.gpr[reg16::BP];
                let si = self.gpr[reg16::SI];
                let di = self.gpr[reg16::DI];
                self.push(bus, ax);
                self.push(bus, cx);
                self.push(bus, dx);
                self.push(bus, bx);
                self.push(bus, sp);
                self.push(bus, bp);
                self.push(bus, si);
                self.push(bus, di);
                9
            }
            0x61 => {
                // POPA (discards saved SP)
                self.gpr[reg16::DI] = self.pop(bus);
                self.gpr[reg16::SI] = self.pop(bus);
                self.gpr[reg16::BP] = self.pop(bus);
                let _ = self.pop(bus);
                self.gpr[reg16::BX] = self.pop(bus);
                self.gpr[reg16::DX] = self.pop(bus);
                self.gpr[reg16::CX] = self.pop(bus);
                self.gpr[reg16::AX] = self.pop(bus);
                8
            }
            0x62 => {
                // BOUND r16, m16&16
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let val = self.r16(reg) as i16;
                if let RmLoc::Mem { seg: s, off } = loc {
                    let s = usize::from(s);
                    let lo = self.mem_read_u16(bus, s, off) as i16;
                    let hi = self.mem_read_u16(bus, s, off.wrapping_add(2)) as i16;
                    if val < lo || val > hi {
                        if col.is_some() {
                            // MAME `i_chkind`: INT 5 pushes the address after `CHKIND`.
                            self.interrupt(bus, 5);
                        } else {
                            // On V30/80186, INT 5 pushes IP of the BOUND instruction.
                            self.ip = start_ip;
                            return prefix_cycles + 13 + ea_c + self.interrupt(bus, 5);
                        }
                    }
                }
                13 + ea_c
            }
            0x63 => {
                if self.model.is_v25_security() {
                    // BRKN imm8 (V25S/V35S): Break to Normal (unencrypted, MD=1) mode.
                    let vec = self.fetch_u8(bus);
                    let c = self.interrupt(bus, vec);
                    self.flags |= flag::MD;
                    c
                } else {
                    // Undefined on V20/V30/V30MZ (1-cycle NOP)
                    1
                }
            }
            0x64 | 0x65 => {
                // Reached only when !has_nec (V30MZ): 1-cycle NOP.
                1
            }
            0x66 | 0x67 => {
                if has_nec {
                    // FPO2: NEC V20/V30/V33 coprocessor escape group 2.
                    let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                    let ea = match loc {
                        RmLoc::Mem { seg: s, off } => {
                            Some(Self::phys(self.sreg[usize::from(s)], off))
                        }
                        RmLoc::Reg(_) => None,
                    };
                    let fpo_op = ((opcode & 1) << 3) | (reg as u8);
                    bus.fpo(2, fpo_op, ea);
                    2 + ea_c
                } else {
                    1
                }
            }
            0x68 => {
                // PUSH imm16
                let imm = self.fetch_u16(bus);
                self.push(bus, imm);
                1
            }
            0x69 => {
                // IMUL r16, r/m16, imm16
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.read_rm16(bus, loc) as i16 as i32;
                let b = self.fetch_u16(bus) as i16 as i32;
                let prod = a * b;
                let res = prod as u16;
                self.set_r16(reg, res);
                let ovf = i32::from(res as i16) != prod;
                self.put_flag(flag::CF, ovf);
                self.put_flag(flag::OF, ovf);
                3 + ea_c
            }
            0x6A => {
                // PUSH sign-extended imm8
                let imm = self.fetch_u8(bus) as i8 as i16 as u16;
                self.push(bus, imm);
                1
            }
            0x6B => {
                // IMUL r16, r/m16, imm8
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.read_rm16(bus, loc) as i16 as i32;
                let b = i32::from(self.fetch_u8(bus) as i8);
                let prod = a * b;
                let res = prod as u16;
                self.set_r16(reg, res);
                let ovf = i32::from(res as i16) != prod;
                self.put_flag(flag::CF, ovf);
                self.put_flag(flag::OF, ovf);
                3 + ea_c
            }
            0x6C => self.exec_string_ins(bus, false, rep, start_ip),
            0x6D => self.exec_string_ins(bus, true, rep, start_ip),
            0x6E => self.exec_string_outs(bus, false, seg_override, rep, start_ip),
            0x6F => self.exec_string_outs(bus, true, seg_override, rep, start_ip),

            // --- Conditional short jumps (0x70..=0x7F) ---
            0x70..=0x7F => {
                let disp = self.fetch_u8(bus) as i8 as i16 as u16;
                if self.eval_cc(opcode & 0x0F) {
                    self.t_taken = true;
                    self.ip = self.ip.wrapping_add(disp);
                    4
                } else {
                    1
                }
            }

            // --- Group 1 ALU r/m, imm (0x80..=0x83) ---
            0x80 | 0x82 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let imm = self.fetch_u8(bus);
                let a = self.read_rm8(bus, loc);
                let res = self.alu8(op as u8, a, imm);
                if op != 7 {
                    self.write_rm8(bus, loc, res);
                }
                1 + ea_c + usize::from(!matches!(loc, RmLoc::Reg(_))) as u32 * 2
            }
            0x81 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let imm = self.fetch_u16(bus);
                let a = self.read_rm16(bus, loc);
                let res = self.alu16(op as u8, a, imm);
                if op != 7 {
                    self.write_rm16(bus, loc, res);
                }
                1 + ea_c + usize::from(!matches!(loc, RmLoc::Reg(_))) as u32 * 2
            }
            0x83 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let imm = self.fetch_u8(bus) as i8 as i16 as u16;
                let a = self.read_rm16(bus, loc);
                let res = self.alu16(op as u8, a, imm);
                if op != 7 {
                    self.write_rm16(bus, loc, res);
                }
                1 + ea_c + usize::from(!matches!(loc, RmLoc::Reg(_))) as u32 * 2
            }

            // --- TEST / XCHG / MOV / LEA / POP r/m ---
            0x84 => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.read_rm8(bus, loc);
                let b = self.r8(reg);
                self.logic_flags8(a & b);
                1 + ea_c
            }
            0x85 => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.read_rm16(bus, loc);
                let b = self.r16(reg);
                self.logic_flags16(a & b);
                1 + ea_c
            }
            0x86 => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.read_rm8(bus, loc);
                let b = self.r8(reg);
                self.write_rm8(bus, loc, b);
                self.set_r8(reg, a);
                3 + ea_c
            }
            0x87 => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let a = self.read_rm16(bus, loc);
                let b = self.r16(reg);
                self.write_rm16(bus, loc, b);
                self.set_r16(reg, a);
                3 + ea_c
            }
            0x88 => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.r8(reg);
                self.write_rm8(bus, loc, v);
                1 + ea_c
            }
            0x89 => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.r16(reg);
                self.write_rm16(bus, loc, v);
                1 + ea_c
            }
            0x8A => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.read_rm8(bus, loc);
                self.set_r8(reg, v);
                1 + ea_c
            }
            0x8B => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.read_rm16(bus, loc);
                self.set_r16(reg, v);
                1 + ea_c
            }
            0x8C => {
                // MOV r/m16, Sreg
                let (s, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.sreg[s & 3];
                self.write_rm16(bus, loc, v);
                1 + ea_c
            }
            0x8D => {
                // LEA r16, m
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                if let RmLoc::Mem { off, .. } = loc {
                    self.set_r16(reg, off);
                }
                1 + ea_c
            }
            0x8E => {
                // MOV Sreg, r/m16 (inhibits interrupts for 1 instruction when SS is loaded)
                let (s, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.read_rm16(bus, loc);
                let sr = s & 3;
                self.sreg[sr] = v;
                if sr == seg::SS {
                    self.irq_inhibit = true;
                }
                2 + ea_c
            }
            0x8F => {
                // POP r/m16
                let (_, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.pop(bus);
                self.write_rm16(bus, loc, v);
                3 + ea_c
            }

            // --- NOP / XCHG AX, r16 ---
            0x90 => 1,
            0x91..=0x97 => {
                let r = usize::from(opcode & 7);
                self.gpr.swap(reg16::AX, r);
                3
            }

            // --- CBW / CWD / CALL FAR / WAIT / PUSHF / POPF / SAHF / LAHF ---
            0x98 => {
                let al = self.r8(0) as i8 as i16 as u16;
                self.set_r16(reg16::AX, al);
                1
            }
            0x99 => {
                let sign = if self.r16(reg16::AX) & 0x8000 != 0 { 0xFFFF } else { 0x0000 };
                self.set_r16(reg16::DX, sign);
                1
            }
            0x9A => {
                let new_ip = self.fetch_u16(bus);
                let new_cs = self.fetch_u16(bus);
                self.push(bus, self.sreg[seg::CS]);
                self.push(bus, self.ip);
                self.sreg[seg::CS] = new_cs;
                self.ip = new_ip;
                10
            }
            0x9B => {
                // WAIT, or POLL on the NEC models: again until the pin is active.
                if !bus.test_pin() {
                    self.ip = self.ip.wrapping_sub(1);
                    self.t_polled = true;
                }
                1
            }
            0x9C => {
                self.push(bus, self.flags);
                2
            }
            0x9D => {
                let v = self.pop(bus);
                self.set_flags(v);
                3
            }
            0x9E => {
                let ah = u16::from(self.r8(4));
                let mask = flag::SF | flag::ZF | flag::AF | flag::PF | flag::CF;
                if self.model.is_v25_family() {
                    self.flags = (self.flags & !mask) | (ah & mask);
                } else {
                    self.flags = (self.flags & !mask) | (ah & mask) | flag::FIXED_ONE_NON_MD;
                }
                4
            }
            0x9F => {
                self.set_r8(4, self.flags as u8);
                2
            }

            // --- MOV AL/AX, moffs / moffs, AL/AX ---
            0xA0 => {
                let off = self.fetch_u16(bus);
                self.t_addr = off;
                let s = seg_override.unwrap_or(seg::DS);
                let v = self.mem_read_u8(bus, s, off);
                self.set_r8(0, v);
                1
            }
            0xA1 => {
                let off = self.fetch_u16(bus);
                self.t_addr = off;
                let s = seg_override.unwrap_or(seg::DS);
                let v = self.mem_read_u16(bus, s, off);
                self.set_r16(reg16::AX, v);
                1
            }
            0xA2 => {
                let off = self.fetch_u16(bus);
                self.t_addr = off;
                let s = seg_override.unwrap_or(seg::DS);
                self.mem_write_u8(bus, s, off, self.r8(0));
                1
            }
            0xA3 => {
                let off = self.fetch_u16(bus);
                self.t_addr = off;
                let s = seg_override.unwrap_or(seg::DS);
                self.mem_write_u16(bus, s, off, self.r16(reg16::AX));
                1
            }

            // --- String instructions (0xA4..=0xAF) ---
            0xA4 => self.exec_string_movs(
                bus,
                false,
                seg_override,
                rep,
                start_ip,
                prefix_cycles,
                rep_budget,
            ),
            0xA5 => self.exec_string_movs(
                bus,
                true,
                seg_override,
                rep,
                start_ip,
                prefix_cycles,
                rep_budget,
            ),
            0xA6 => self.exec_string_cmps(bus, false, seg_override, rep, start_ip),
            0xA7 => self.exec_string_cmps(bus, true, seg_override, rep, start_ip),
            0xA8 => {
                let imm = self.fetch_u8(bus);
                self.logic_flags8(self.r8(0) & imm);
                1
            }
            0xA9 => {
                let imm = self.fetch_u16(bus);
                self.logic_flags16(self.r16(reg16::AX) & imm);
                1
            }
            0xAA => self.exec_string_stos(bus, false, rep, start_ip, prefix_cycles, rep_budget),
            0xAB => self.exec_string_stos(bus, true, rep, start_ip, prefix_cycles, rep_budget),
            0xAC => self.exec_string_lods(bus, false, seg_override, rep, start_ip),
            0xAD => self.exec_string_lods(bus, true, seg_override, rep, start_ip),
            0xAE => self.exec_string_scas(bus, false, rep, start_ip),
            0xAF => self.exec_string_scas(bus, true, rep, start_ip),

            // --- MOV r8/r16, imm ---
            0xB0..=0xB7 => {
                let r = usize::from(opcode & 7);
                let imm = self.fetch_u8(bus);
                self.set_r8(r, imm);
                1
            }
            0xB8..=0xBF => {
                let r = usize::from(opcode & 7);
                let imm = self.fetch_u16(bus);
                self.set_r16(r, imm);
                1
            }

            // --- Group 2 Shift/Rotate by imm8 (80186/V30) ---
            0xC0 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let raw = self.fetch_u8(bus);
                self.t_count = u32::from(raw);
                let cnt = raw & 0x1F;
                let v = self.read_rm8(bus, loc);
                if !self.nec_shla(op) {
                    let res = self.shift8(op as u8, v, cnt);
                    self.write_rm8(bus, loc, res);
                }
                3 + ea_c + u32::from(cnt)
            }
            0xC1 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let raw = self.fetch_u8(bus);
                self.t_count = u32::from(raw);
                let cnt = raw & 0x1F;
                let v = self.read_rm16(bus, loc);
                if !self.nec_shla(op) {
                    let res = self.shift16(op as u8, v, cnt);
                    self.write_rm16(bus, loc, res);
                }
                3 + ea_c + u32::from(cnt)
            }

            // --- RET / LES / LDS / MOV r/m, imm ---
            0xC2 => {
                let imm = self.fetch_u16(bus);
                self.ip = self.pop(bus);
                self.gpr[reg16::SP] = self.gpr[reg16::SP].wrapping_add(imm);
                6
            }
            0xC3 => {
                self.ip = self.pop(bus);
                6
            }
            0xC4 => {
                // LES r16, m16:16
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                if let RmLoc::Mem { seg: s, off } = loc {
                    let s = usize::from(s);
                    let lo = self.mem_read_u16(bus, s, off);
                    let hi = self.mem_read_u16(bus, s, off.wrapping_add(2));
                    self.set_r16(reg, lo);
                    self.sreg[seg::ES] = hi;
                }
                6 + ea_c
            }
            0xC5 => {
                // LDS r16, m16:16
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                if let RmLoc::Mem { seg: s, off } = loc {
                    let s = usize::from(s);
                    let lo = self.mem_read_u16(bus, s, off);
                    let hi = self.mem_read_u16(bus, s, off.wrapping_add(2));
                    self.set_r16(reg, lo);
                    self.sreg[seg::DS] = hi;
                }
                6 + ea_c
            }
            0xC6 => {
                let (_, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let imm = self.fetch_u8(bus);
                self.write_rm8(bus, loc, imm);
                1 + ea_c
            }
            0xC7 => {
                let (_, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let imm = self.fetch_u16(bus);
                self.write_rm16(bus, loc, imm);
                1 + ea_c
            }

            // --- ENTER / LEAVE (80186/V30) ---
            0xC8 => {
                let size = self.fetch_u16(bus);
                let raw_level = self.fetch_u8(bus);
                self.t_count = u32::from(raw_level);
                let level = raw_level & 0x1F;
                self.push(bus, self.gpr[reg16::BP]);
                let frame_ptr = self.gpr[reg16::SP];
                if level > 0 {
                    for _ in 1..level {
                        self.gpr[reg16::BP] = self.gpr[reg16::BP].wrapping_sub(2);
                        let saved = self.mem_read_u16(bus, seg::SS, self.gpr[reg16::BP]);
                        self.push(bus, saved);
                    }
                    self.push(bus, frame_ptr);
                }
                self.gpr[reg16::BP] = frame_ptr;
                self.gpr[reg16::SP] = self.gpr[reg16::SP].wrapping_sub(size);
                8 + u32::from(level) * 4
            }
            0xC9 => {
                self.gpr[reg16::SP] = self.gpr[reg16::BP];
                self.gpr[reg16::BP] = self.pop(bus);
                2
            }

            // --- RETF / INT / INTO / IRET ---
            0xCA => {
                let imm = self.fetch_u16(bus);
                self.ip = self.pop(bus);
                self.sreg[seg::CS] = self.pop(bus);
                self.gpr[reg16::SP] = self.gpr[reg16::SP].wrapping_add(imm);
                9
            }
            0xCB => {
                self.ip = self.pop(bus);
                self.sreg[seg::CS] = self.pop(bus);
                8
            }
            0xCC => self.interrupt(bus, 3),
            0xCD => {
                let vec = self.fetch_u8(bus);
                self.interrupt(bus, vec)
            }
            0xCE => {
                if self.has_flag(flag::OF) {
                    self.interrupt(bus, 4)
                } else {
                    4
                }
            }
            0xCF => {
                self.ip = self.pop(bus);
                self.sreg[seg::CS] = self.pop(bus);
                let f = self.pop(bus);
                self.set_flags_iret(f);
                10
            }

            // --- Group 2 Shift/Rotate by 1 or CL ---
            0xD0 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.read_rm8(bus, loc);
                if !self.nec_shla(op) {
                    let res = self.shift8(op as u8, v, 1);
                    self.write_rm8(bus, loc, res);
                }
                1 + ea_c
            }
            0xD1 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let v = self.read_rm16(bus, loc);
                if !self.nec_shla(op) {
                    let res = self.shift16(op as u8, v, 1);
                    self.write_rm16(bus, loc, res);
                }
                1 + ea_c
            }
            0xD2 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let raw = self.r8(1);
                self.t_count = u32::from(raw);
                let cnt = raw & 0x1F;
                let v = self.read_rm8(bus, loc);
                if !self.nec_shla(op) {
                    let res = self.shift8(op as u8, v, cnt);
                    self.write_rm8(bus, loc, res);
                }
                3 + ea_c + u32::from(cnt)
            }
            0xD3 => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let raw = self.r8(1);
                self.t_count = u32::from(raw);
                let cnt = raw & 0x1F;
                let v = self.read_rm16(bus, loc);
                if !self.nec_shla(op) {
                    let res = self.shift16(op as u8, v, cnt);
                    self.write_rm16(bus, loc, res);
                }
                3 + ea_c + u32::from(cnt)
            }

            // --- AAM / AAD / SALC / XLAT ---
            0xD4 => {
                let imm = self.fetch_u8(bus);
                // MAME `i_aam`: the V20/V30/V33 divide by 10 whatever the operand.
                let base = if col.is_some() { 10 } else { imm };
                if base == 0 {
                    // Divide error (#DE)
                    return prefix_cycles + self.interrupt(bus, 0);
                }
                let al = self.r8(0);
                let ah = al / base;
                let rem = al % base;
                self.set_r8(4, ah);
                self.set_r8(0, rem);
                if col.is_some() {
                    // MAME: sign, zero and parity of AW; the other flags are kept.
                    self.set_szp16(self.r16(reg16::AX));
                } else {
                    self.set_szp8(rem);
                    self.put_flag(flag::CF, false);
                    self.put_flag(flag::OF, false);
                    self.put_flag(flag::AF, false);
                }
                17
            }
            0xD5 => {
                let imm = self.fetch_u8(bus);
                // MAME `i_aad`: the V20/V30/V33 multiply by 10 whatever the operand.
                let base = if col.is_some() { 10 } else { imm };
                let al = self.r8(0);
                let ah = self.r8(4);
                let res = al.wrapping_add(ah.wrapping_mul(base));
                self.set_r8(0, res);
                self.set_r8(4, 0);
                self.set_szp8(res);
                if col.is_none() {
                    self.put_flag(flag::CF, false);
                    self.put_flag(flag::OF, false);
                    self.put_flag(flag::AF, false);
                }
                6
            }
            0xD6 => {
                // SALC / SETALC (undocumented 8086/80186/V30MZ)
                self.set_r8(0, if self.has_flag(flag::CF) { 0xFF } else { 0x00 });
                1
            }
            0xD7 => {
                // XLAT
                let s = seg_override.unwrap_or(seg::DS);
                let off = self.r16(reg16::BX).wrapping_add(u16::from(self.r8(0)));
                let v = self.mem_read_u8(bus, s, off);
                self.set_r8(0, v);
                5
            }

            // --- FPO1 / FPU escape opcodes (0xD8..=0xDF) ---
            0xD8..=0xDF => {
                let (reg, loc, ea_c) = self.decode_modrm(bus, seg_override);
                if has_nec {
                    let ea = match loc {
                        RmLoc::Mem { seg: s, off } => {
                            Some(Self::phys(self.sreg[usize::from(s)], off))
                        }
                        RmLoc::Reg(_) => None,
                    };
                    let fpo_op = ((opcode & 7) << 3) | (reg as u8);
                    bus.fpo(1, fpo_op, ea);
                }
                2 + ea_c
            }

            // --- LOOP / JCXZ / IN / OUT ---
            0xE0 => {
                // LOOPNZ
                let disp = self.fetch_u8(bus) as i8 as i16 as u16;
                let cx = self.gpr[reg16::CX].wrapping_sub(1);
                self.gpr[reg16::CX] = cx;
                if cx != 0 && !self.has_flag(flag::ZF) {
                    self.t_taken = true;
                    self.ip = self.ip.wrapping_add(disp);
                    5
                } else {
                    2
                }
            }
            0xE1 => {
                // LOOPZ
                let disp = self.fetch_u8(bus) as i8 as i16 as u16;
                let cx = self.gpr[reg16::CX].wrapping_sub(1);
                self.gpr[reg16::CX] = cx;
                if cx != 0 && self.has_flag(flag::ZF) {
                    self.t_taken = true;
                    self.ip = self.ip.wrapping_add(disp);
                    5
                } else {
                    2
                }
            }
            0xE2 => {
                // LOOP
                let disp = self.fetch_u8(bus) as i8 as i16 as u16;
                let cx = self.gpr[reg16::CX].wrapping_sub(1);
                self.gpr[reg16::CX] = cx;
                if cx != 0 {
                    self.t_taken = true;
                    self.ip = self.ip.wrapping_add(disp);
                    5
                } else {
                    2
                }
            }
            0xE3 => {
                // JCXZ
                let disp = self.fetch_u8(bus) as i8 as i16 as u16;
                if self.gpr[reg16::CX] == 0 {
                    self.t_taken = true;
                    self.ip = self.ip.wrapping_add(disp);
                    4
                } else {
                    1
                }
            }
            0xE4 => {
                let port = u16::from(self.fetch_u8(bus));
                let v = bus.in_u8(port);
                self.set_r8(0, v);
                6
            }
            0xE5 => {
                let port = u16::from(self.fetch_u8(bus));
                self.t_addr = port;
                let v = bus.in_u16(port);
                self.set_r16(reg16::AX, v);
                6
            }
            0xE6 => {
                let port = u16::from(self.fetch_u8(bus));
                self.maybe_capture_prefetch(bus, port, false);
                bus.out_u8(port, self.r8(0));
                6
            }
            0xE7 => {
                let port = u16::from(self.fetch_u8(bus));
                self.t_addr = port;
                self.maybe_capture_prefetch(bus, port, true);
                bus.out_u16(port, self.r16(reg16::AX));
                6
            }

            // --- CALL / JMP / IN DX / OUT DX ---
            0xE8 => {
                let disp = self.fetch_u16(bus);
                self.push(bus, self.ip);
                self.ip = self.ip.wrapping_add(disp);
                5
            }
            0xE9 => {
                let disp = self.fetch_u16(bus);
                self.ip = self.ip.wrapping_add(disp);
                4
            }
            0xEA => {
                let new_ip = self.fetch_u16(bus);
                let new_cs = self.fetch_u16(bus);
                self.ip = new_ip;
                self.sreg[seg::CS] = new_cs;
                7
            }
            0xEB => {
                let disp = self.fetch_u8(bus) as i8 as i16 as u16;
                self.ip = self.ip.wrapping_add(disp);
                4
            }
            0xEC => {
                let port = self.r16(reg16::DX);
                let v = bus.in_u8(port);
                self.set_r8(0, v);
                6
            }
            0xED => {
                let port = self.r16(reg16::DX);
                let v = bus.in_u16(port);
                self.set_r16(reg16::AX, v);
                6
            }
            0xEE => {
                let port = self.r16(reg16::DX);
                self.maybe_capture_prefetch(bus, port, false);
                bus.out_u8(port, self.r8(0));
                6
            }
            0xEF => {
                let port = self.r16(reg16::DX);
                self.maybe_capture_prefetch(bus, port, true);
                bus.out_u16(port, self.r16(reg16::AX));
                6
            }

            // --- 0xF1 (BRKS on V25S/V35S; undefined NOP otherwise) / HLT / CMC / Flag control ---
            0xF1 => {
                if self.model.is_v25_security() {
                    // BRKS imm8 (V25S/V35S): Break to Security (encrypted, MD=0) mode.
                    let vec = self.fetch_u8(bus);
                    let c = self.interrupt(bus, vec);
                    self.flags &= !flag::MD;
                    c
                } else {
                    1
                }
            }
            0xF4 => {
                self.halted = true;
                9
            }
            0xF5 => {
                self.flags ^= flag::CF;
                4
            }
            0xF6 => self.exec_group3_8(bus, seg_override),
            0xF7 => self.exec_group3_16(bus, seg_override),
            0xF8 => {
                self.put_flag(flag::CF, false);
                4
            }
            0xF9 => {
                self.put_flag(flag::CF, true);
                4
            }
            0xFA => {
                self.put_flag(flag::IF, false);
                4
            }
            0xFB => {
                self.put_flag(flag::IF, true);
                self.irq_inhibit = true;
                4
            }
            0xFC => {
                self.put_flag(flag::DF, false);
                4
            }
            0xFD => {
                self.put_flag(flag::DF, true);
                4
            }
            0xFE => {
                let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
                match op {
                    0 => {
                        let v = self.inc8(self.read_rm8(bus, loc));
                        self.write_rm8(bus, loc, v);
                    }
                    1 => {
                        let v = self.dec8(self.read_rm8(bus, loc));
                        self.write_rm8(bus, loc, v);
                    }
                    _ => {}
                }
                1 + ea_c + usize::from(!matches!(loc, RmLoc::Reg(_))) as u32 * 2
            }
            0xFF => self.exec_group5(bus, seg_override),

            // Prefix bytes already consumed by the prefix loop above.
            0x26 | 0x2E | 0x36 | 0x3E | 0xF0 | 0xF2 | 0xF3 => unreachable!(),
        };

        match col {
            Some(col) => nec_prefix + self.nec_op_clocks(col, opcode),
            None => prefix_cycles + op_cycles,
        }
    }

    // ------------------------------------------------------------------------
    // NEC V20 / V30 / V33 / V25 / V35 0x0F extended instructions
    // ------------------------------------------------------------------------

    fn exec_nec_0f<B: Bus>(&mut self, bus: &mut B, seg_override: Option<usize>) -> u32 {
        // V25/V35 Software Guard encrypts only the primary opcode/prefix byte,
        // not the secondary byte after 0x0F (e.g. FINT 0x0F 0x92, BTCLR 0x0F 0x9C).
        let sub = self.fetch_u8(bus);
        let is_v25 = self.model.is_v25_family();
        self.t_op2 = sub;
        match sub {
            // TEST1 / CLR1 / SET1 / NOT1 with CL (0x10..=0x17) or imm8 (0x18..=0x1F)
            0x10..=0x1F => {
                let (_, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let is_word = (sub & 1) != 0;
                let op = (sub >> 1) & 3; // 0=TEST1, 1=CLR1, 2=SET1, 3=NOT1
                let is_imm = (sub & 8) != 0;
                let raw_bit = if is_imm { self.fetch_u8(bus) } else { self.r8(1) }; // CL = r8(1)

                if is_word {
                    let bit = raw_bit & 0x0F;
                    let mask = 1u16 << bit;
                    let val = self.read_rm16(bus, loc);
                    match op {
                        0 => {
                            // TEST1
                            self.put_flag(flag::ZF, (val & mask) == 0);
                            self.put_flag(flag::CF, false);
                            self.put_flag(flag::OF, false);
                        }
                        1 => self.write_rm16(bus, loc, val & !mask), // CLR1
                        2 => self.write_rm16(bus, loc, val | mask),  // SET1
                        3 => self.write_rm16(bus, loc, val ^ mask),  // NOT1
                        _ => unreachable!(),
                    }
                } else {
                    let bit = raw_bit & 0x07;
                    let mask = 1u8 << bit;
                    let val = self.read_rm8(bus, loc);
                    match op {
                        0 => {
                            // TEST1
                            self.put_flag(flag::ZF, (val & mask) == 0);
                            self.put_flag(flag::CF, false);
                            self.put_flag(flag::OF, false);
                        }
                        1 => self.write_rm8(bus, loc, val & !mask), // CLR1
                        2 => self.write_rm8(bus, loc, val | mask),  // SET1
                        3 => self.write_rm8(bus, loc, val ^ mask),  // NOT1
                        _ => unreachable!(),
                    }
                }
                let mem_extra = if matches!(loc, RmLoc::Reg(_)) { 0 } else { 4 };
                4 + ea_c + mem_extra
            }

            // ADD4S: Add packed BCD strings (ES:[DI] += seg:[SI], CL digits)
            0x20 => self.exec_bcd_string(bus, seg_override, BcdStringOp::Add),
            // SUB4S: Subtract packed BCD strings (ES:[DI] -= seg:[SI], CL digits)
            0x22 => self.exec_bcd_string(bus, seg_override, BcdStringOp::Sub),
            // CMP4S: Compare packed BCD strings (ES:[DI] - seg:[SI], CL digits)
            0x26 => self.exec_bcd_string(bus, seg_override, BcdStringOp::Cmp),

            // ROL4 r/m8: Rotate 4-bit BCD digit left through low nibble of AL
            0x28 => {
                let (_, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let src = self.read_rm8(bus, loc);
                let al = self.r8(0);
                let new_src = (src << 4) | (al & 0x0F);
                let new_al = (al & 0xF0) | (src >> 4);
                self.write_rm8(bus, loc, new_src);
                self.set_r8(0, new_al);
                25 + ea_c
            }

            // ROR4 r/m8: Rotate 4-bit BCD digit right through low nibble of AL
            0x2A => {
                let (_, loc, ea_c) = self.decode_modrm(bus, seg_override);
                let src = self.read_rm8(bus, loc);
                let al = self.r8(0);
                let new_src = ((al & 0x0F) << 4) | (src >> 4);
                let new_al = (al & 0xF0) | (src & 0x0F);
                self.write_rm8(bus, loc, new_src);
                self.set_r8(0, new_al);
                29 + ea_c
            }

            // INS reg8_off, reg8_len (0x31) / INS reg8_off, imm8 (0x39)
            0x31 | 0x39 => {
                let modrm = self.fetch_u8(bus);
                let reg = usize::from((modrm >> 3) & 7);
                let rm = usize::from(modrm & 7);
                let len_raw = if sub == 0x39 { self.fetch_u8(bus) } else { self.r8(reg) };
                self.exec_bitfield_ins(bus, rm, len_raw)
            }

            // EXT reg8_off, reg8_len (0x33) / EXT reg8_off, imm8 (0x3B)
            0x33 | 0x3B => {
                let modrm = self.fetch_u8(bus);
                let reg = usize::from((modrm >> 3) & 7);
                let rm = usize::from(modrm & 7);
                let len_raw = if sub == 0x3B { self.fetch_u8(bus) } else { self.r8(reg) };
                self.exec_bitfield_ext(bus, seg_override, rm, len_raw)
            }

            // MOVSPA (V25/V35): Move SS:SP from previous register bank after bank switch
            0x25 if is_v25 => self.v25_movspa(),

            // BRKCS reg16 (V25/V35): Break with register-bank context switch
            0x2D if is_v25 => {
                let modrm = self.fetch_u8(bus);
                let bank = (self.r16(usize::from(modrm & 7)) & 7) as u8;
                self.v25_brkcs(bank)
            }

            // RETRBI (V25/V35): Return from register-bank interrupt / context switch
            0x91 if is_v25 => self.v25_retrbi(),

            // FINT (V25/V35): Finish interrupt (clear highest-priority bit in ISPR)
            0x92 if is_v25 => self.v25_fint(),

            // TSKSW reg16 (V25/V35): Task switch to register bank
            0x94 if is_v25 => {
                let modrm = self.fetch_u8(bus);
                let bank = (self.r16(usize::from(modrm & 7)) & 7) as u8;
                self.v25_tsksw(bank)
            }

            // MOVSPB reg16 (V25/V35): Move current SS:SP to target register bank before bank switch
            0x95 if is_v25 => {
                let modrm = self.fetch_u8(bus);
                let bank = (self.r16(usize::from(modrm & 7)) & 7) as u8;
                self.v25_movspb(bank)
            }

            // BTCLR sfr, bit, disp8 (V25/V35): Test bit in SFR; clear and branch if set
            0x9C if is_v25 => {
                let sfr_off = self.fetch_u8(bus);
                let bit = self.fetch_u8(bus);
                let disp = self.fetch_u8(bus) as i8;
                self.v25_btclr(bus, sfr_off, bit, disp)
            }

            // STOP (V25/V35): Enter software standby / stop mode
            0x9E if is_v25 => self.v25_stop(),

            // BRKEM imm8: Break to 8080 emulation mode (clears MD flag)
            0xFF => {
                let vec = self.fetch_u8(bus);
                self.halted = false;
                self.push(bus, self.flags);
                self.push(bus, self.sreg[seg::CS]);
                self.push(bus, self.ip);
                self.flags &= !(flag::IF | flag::TF | flag::MD);
                let ivt_addr = u32::from(vec) * 4;
                self.ip = bus.read_u16(ivt_addr);
                self.sreg[seg::CS] = bus.read_u16(ivt_addr + 2);
                38
            }

            // Undefined 0x0F sub-opcode: treat cleanly as 2-cycle NOP
            _ => 2,
        }
    }

    fn exec_bcd_string<B: Bus>(
        &mut self,
        bus: &mut B,
        seg_override: Option<usize>,
        op: BcdStringOp,
    ) -> u32 {
        let src_seg = seg_override.unwrap_or(seg::DS);
        let cl = self.r8(1); // CL holds BCD digit count (1..=255; 0 = 256 digits = 128 bytes)
        let byte_count = if cl == 0 { 128usize } else { usize::from(cl).div_ceil(2) };
        let si = self.gpr[reg16::SI];
        let di = self.gpr[reg16::DI];

        let mut cf = false;
        let mut all_zero = true;

        for i in 0..byte_count {
            let off_s = si.wrapping_add(i as u16);
            let off_d = di.wrapping_add(i as u16);
            let dst = self.mem_read_u8(bus, seg::ES, off_d);
            let src = self.mem_read_u8(bus, src_seg, off_s);

            let (res, next_cf) = match op {
                BcdStringOp::Add => {
                    let sum = u16::from(dst) + u16::from(src) + u16::from(cf);
                    let bin = sum as u8;
                    let af = ((dst & 0x0F) + (src & 0x0F) + u8::from(cf)) > 0x0F;
                    let bin_cf = sum > 0xFF;
                    let mut adj = bin;
                    let mut c = bin_cf;
                    if (bin & 0x0F) > 9 || af {
                        let (next, carry) = adj.overflowing_add(6);
                        adj = next;
                        c = c || carry;
                    }
                    if bin > 0x99 || bin_cf {
                        adj = adj.wrapping_add(0x60);
                        c = true;
                    }
                    (adj, c)
                }
                BcdStringOp::Sub | BcdStringOp::Cmp => {
                    let diff = i16::from(dst) - i16::from(src) - i16::from(cf);
                    let bin = diff as u8;
                    let af = (i16::from(dst & 0x0F) - i16::from(src & 0x0F) - i16::from(cf)) < 0;
                    let bin_cf = diff < 0;
                    let mut adj = bin;
                    let mut c = bin_cf;
                    if (bin & 0x0F) > 9 || af {
                        let (next, borrow) = adj.overflowing_sub(6);
                        adj = next;
                        c = c || borrow;
                    }
                    if bin > 0x99 || bin_cf {
                        adj = adj.wrapping_sub(0x60);
                        c = true;
                    }
                    (adj, c)
                }
            };

            if !matches!(op, BcdStringOp::Cmp) {
                self.mem_write_u8(bus, seg::ES, off_d, res);
            }
            if res != 0 {
                all_zero = false;
            }
            cf = next_cf;
        }

        self.put_flag(flag::CF, cf);
        self.put_flag(flag::ZF, all_zero);
        7 + 19 * (byte_count as u32)
    }

    fn exec_bitfield_ins<B: Bus>(&mut self, bus: &mut B, off_reg: usize, len_raw: u8) -> u32 {
        let bit_off = u32::from(self.r8(off_reg) & 0x0F);
        let len = u32::from(len_raw & 0x0F) + 1; // 1..=16 bits
        let field_mask = (1u32 << len) - 1;
        let src_bits = u32::from(self.r16(reg16::AX)) & field_mask;
        let shifted_mask = field_mask << bit_off;
        let shifted_bits = src_bits << bit_off;

        let di = self.gpr[reg16::DI];
        if bit_off + len <= 16 {
            let w0 = self.mem_read_u16(bus, seg::ES, di);
            let out0 = (w0 & !(shifted_mask as u16)) | (shifted_bits as u16);
            self.mem_write_u16(bus, seg::ES, di, out0);
        } else {
            let w0 = self.mem_read_u16(bus, seg::ES, di);
            let w1 = self.mem_read_u16(bus, seg::ES, di.wrapping_add(2));
            let combined = (u32::from(w1) << 16) | u32::from(w0);
            let updated = (combined & !shifted_mask) | shifted_bits;
            self.mem_write_u16(bus, seg::ES, di, updated as u16);
            self.mem_write_u16(bus, seg::ES, di.wrapping_add(2), (updated >> 16) as u16);
        }

        let next_off = bit_off + len;
        if next_off >= 16 {
            self.gpr[reg16::DI] = di.wrapping_add(2);
        }
        self.set_r8(off_reg, (next_off & 0x0F) as u8);
        31 + len * 2
    }

    fn exec_bitfield_ext<B: Bus>(
        &mut self,
        bus: &mut B,
        seg_override: Option<usize>,
        off_reg: usize,
        len_raw: u8,
    ) -> u32 {
        let src_seg = seg_override.unwrap_or(seg::DS);
        let bit_off = u32::from(self.r8(off_reg) & 0x0F);
        let len = u32::from(len_raw & 0x0F) + 1; // 1..=16 bits
        let field_mask = (1u32 << len) - 1;

        let si = self.gpr[reg16::SI];
        let extracted = if bit_off + len <= 16 {
            let w0 = u32::from(self.mem_read_u16(bus, src_seg, si));
            (w0 >> bit_off) & field_mask
        } else {
            let w0 = u32::from(self.mem_read_u16(bus, src_seg, si));
            let w1 = u32::from(self.mem_read_u16(bus, src_seg, si.wrapping_add(2)));
            let combined = (w1 << 16) | w0;
            (combined >> bit_off) & field_mask
        };

        self.set_r16(reg16::AX, extracted as u16);

        let next_off = bit_off + len;
        if next_off >= 16 {
            self.gpr[reg16::SI] = si.wrapping_add(2);
        }
        self.set_r8(off_reg, (next_off & 0x0F) as u8);
        26 + len * 2
    }

    /// Fallback decoder when in 8080 emulation mode (`MD == 0`) and `Bus::step_8080` returns
    /// `None`: handles `RETEM` (`0xED 0xFD`), `CALLN` (`0xED 0xED imm8`), and `HLT` (`0x76`).
    /// V25/V35 8080 emulation mode runs unencrypted, so fetches use `fetch_u8`.
    pub(crate) fn exec_8080_fallback<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let op = self.fetch_u8(bus);
        match op {
            0xED => {
                let sub = self.fetch_u8(bus);
                match sub {
                    0xFD => self.retem(bus),
                    0xED => {
                        let vec = self.fetch_u8(bus);
                        self.calln(bus, vec)
                    }
                    _ => 4,
                }
            }
            0x76 => {
                self.halted = true;
                4
            }
            _ => 4,
        }
    }

    // ------------------------------------------------------------------------
    // ModR/M decoding & operand access
    // ------------------------------------------------------------------------

    fn decode_modrm<B: Bus>(
        &mut self,
        bus: &mut B,
        seg_override: Option<usize>,
    ) -> (usize, RmLoc, u32) {
        let modrm = self.fetch_u8(bus);
        let mode = modrm >> 6;
        let reg = usize::from((modrm >> 3) & 7);
        let rm = modrm & 7;
        self.t_reg = reg as u8;

        if mode == 3 {
            self.t_loc = RmLoc::Reg(rm);
            return (reg, self.t_loc, 0);
        }

        let (default_seg, base): (usize, u16) = match rm {
            0 => (seg::DS, self.gpr[reg16::BX].wrapping_add(self.gpr[reg16::SI])),
            1 => (seg::DS, self.gpr[reg16::BX].wrapping_add(self.gpr[reg16::DI])),
            2 => (seg::SS, self.gpr[reg16::BP].wrapping_add(self.gpr[reg16::SI])),
            3 => (seg::SS, self.gpr[reg16::BP].wrapping_add(self.gpr[reg16::DI])),
            4 => (seg::DS, self.gpr[reg16::SI]),
            5 => (seg::DS, self.gpr[reg16::DI]),
            6 => {
                if mode == 0 {
                    let off = self.fetch_u16(bus);
                    self.t_loc = RmLoc::Mem { seg: seg_override.unwrap_or(seg::DS) as u8, off };
                    return (reg, self.t_loc, 1);
                }
                (seg::SS, self.gpr[reg16::BP])
            }
            7 => (seg::DS, self.gpr[reg16::BX]),
            _ => unreachable!(),
        };

        let disp = match mode {
            0 => 0,
            1 => self.fetch_u8(bus) as i8 as i16 as u16,
            2 => self.fetch_u16(bus),
            _ => unreachable!(),
        };
        let s = seg_override.unwrap_or(default_seg) as u8;
        self.t_loc = RmLoc::Mem { seg: s, off: base.wrapping_add(disp) };
        (reg, self.t_loc, 1)
    }

    #[inline]
    fn read_rm8<B: Bus>(&self, bus: &mut B, loc: RmLoc) -> u8 {
        match loc {
            RmLoc::Reg(r) => self.r8(usize::from(r)),
            RmLoc::Mem { seg: s, off } => self.mem_read_u8(bus, usize::from(s), off),
        }
    }

    #[inline]
    fn write_rm8<B: Bus>(&mut self, bus: &mut B, loc: RmLoc, val: u8) {
        match loc {
            RmLoc::Reg(r) => self.set_r8(usize::from(r), val),
            RmLoc::Mem { seg: s, off } => self.mem_write_u8(bus, usize::from(s), off, val),
        }
    }

    #[inline]
    fn read_rm16<B: Bus>(&self, bus: &mut B, loc: RmLoc) -> u16 {
        match loc {
            RmLoc::Reg(r) => self.r16(usize::from(r)),
            RmLoc::Mem { seg: s, off } => self.mem_read_u16(bus, usize::from(s), off),
        }
    }

    #[inline]
    fn write_rm16<B: Bus>(&mut self, bus: &mut B, loc: RmLoc, val: u16) {
        match loc {
            RmLoc::Reg(r) => self.set_r16(usize::from(r), val),
            RmLoc::Mem { seg: s, off } => self.mem_write_u16(bus, usize::from(s), off, val),
        }
    }

    // ------------------------------------------------------------------------
    // ALU & flag helpers
    // ------------------------------------------------------------------------

    #[inline(always)]
    fn set_szp8(&mut self, v: u8) {
        self.flags = (self.flags & !(flag::SF | flag::ZF | flag::PF)) | SZP8_TABLE[usize::from(v)];
    }

    #[inline(always)]
    fn set_szp16(&mut self, v: u16) {
        let zf = if v == 0 { flag::ZF } else { 0 };
        let sf = if v & 0x8000 != 0 { flag::SF } else { 0 };
        let pf = SZP8_TABLE[usize::from(v as u8)] & flag::PF;
        self.flags = (self.flags & !(flag::SF | flag::ZF | flag::PF)) | zf | sf | pf;
    }

    #[inline(always)]
    fn logic_flags8(&mut self, v: u8) {
        self.flags = (self.flags
            & !(flag::SF | flag::ZF | flag::PF | flag::CF | flag::OF | flag::AF))
            | SZP8_TABLE[usize::from(v)];
    }

    #[inline(always)]
    fn logic_flags16(&mut self, v: u16) {
        let zf = if v == 0 { flag::ZF } else { 0 };
        let sf = if v & 0x8000 != 0 { flag::SF } else { 0 };
        let pf = SZP8_TABLE[usize::from(v as u8)] & flag::PF;
        self.flags = (self.flags
            & !(flag::SF | flag::ZF | flag::PF | flag::CF | flag::OF | flag::AF))
            | zf
            | sf
            | pf;
    }

    #[inline]
    fn add8(&mut self, a: u8, b: u8, carry: u8) -> u8 {
        let sum = u16::from(a) + u16::from(b) + u16::from(carry);
        let res = sum as u8;
        let cf = if sum > 0xFF { flag::CF } else { 0 };
        let af = if ((a & 0x0F) + (b & 0x0F) + carry) > 0x0F { flag::AF } else { 0 };
        let of = if (!(a ^ b) & (a ^ res) & 0x80) != 0 { flag::OF } else { 0 };
        self.flags = (self.flags
            & !(flag::SF | flag::ZF | flag::PF | flag::CF | flag::OF | flag::AF))
            | SZP8_TABLE[usize::from(res)]
            | cf
            | af
            | of;
        res
    }

    #[inline]
    fn add16(&mut self, a: u16, b: u16, carry: u16) -> u16 {
        let sum = u32::from(a) + u32::from(b) + u32::from(carry);
        let res = sum as u16;
        let zf = if res == 0 { flag::ZF } else { 0 };
        let sf = if res & 0x8000 != 0 { flag::SF } else { 0 };
        let pf = SZP8_TABLE[usize::from(res as u8)] & flag::PF;
        let cf = if sum > 0xFFFF { flag::CF } else { 0 };
        let af = if ((a & 0x0F) + (b & 0x0F) + carry) > 0x0F { flag::AF } else { 0 };
        let of = if (!(a ^ b) & (a ^ res) & 0x8000) != 0 { flag::OF } else { 0 };
        self.flags = (self.flags
            & !(flag::SF | flag::ZF | flag::PF | flag::CF | flag::OF | flag::AF))
            | zf
            | sf
            | pf
            | cf
            | af
            | of;
        res
    }

    #[inline]
    pub(crate) fn sub8(&mut self, a: u8, b: u8, borrow: u8) -> u8 {
        let diff = i16::from(a) - i16::from(b) - i16::from(borrow);
        let res = diff as u8;
        let cf = if diff < 0 { flag::CF } else { 0 };
        let af = if (i16::from(a & 0x0F) - i16::from(b & 0x0F) - i16::from(borrow)) < 0 {
            flag::AF
        } else {
            0
        };
        let of = if ((a ^ b) & (a ^ res) & 0x80) != 0 { flag::OF } else { 0 };
        self.flags = (self.flags
            & !(flag::SF | flag::ZF | flag::PF | flag::CF | flag::OF | flag::AF))
            | SZP8_TABLE[usize::from(res)]
            | cf
            | af
            | of;
        res
    }

    #[inline]
    pub(crate) fn sub16(&mut self, a: u16, b: u16, borrow: u16) -> u16 {
        let diff = i32::from(a) - i32::from(b) - i32::from(borrow);
        let res = diff as u16;
        let zf = if res == 0 { flag::ZF } else { 0 };
        let sf = if res & 0x8000 != 0 { flag::SF } else { 0 };
        let pf = SZP8_TABLE[usize::from(res as u8)] & flag::PF;
        let cf = if diff < 0 { flag::CF } else { 0 };
        let af = if (i32::from(a & 0x0F) - i32::from(b & 0x0F) - i32::from(borrow)) < 0 {
            flag::AF
        } else {
            0
        };
        let of = if ((a ^ b) & (a ^ res) & 0x8000) != 0 { flag::OF } else { 0 };
        self.flags = (self.flags
            & !(flag::SF | flag::ZF | flag::PF | flag::CF | flag::OF | flag::AF))
            | zf
            | sf
            | pf
            | cf
            | af
            | of;
        res
    }

    fn alu8(&mut self, op: u8, a: u8, b: u8) -> u8 {
        match op {
            0 => self.add8(a, b, 0),
            1 => {
                let r = a | b;
                self.logic_flags8(r);
                r
            }
            2 => self.add8(a, b, u8::from(self.has_flag(flag::CF))),
            3 => self.sub8(a, b, u8::from(self.has_flag(flag::CF))),
            4 => {
                let r = a & b;
                self.logic_flags8(r);
                r
            }
            5 | 7 => self.sub8(a, b, 0),
            6 => {
                let r = a ^ b;
                self.logic_flags8(r);
                r
            }
            _ => unreachable!(),
        }
    }

    fn alu16(&mut self, op: u8, a: u16, b: u16) -> u16 {
        match op {
            0 => self.add16(a, b, 0),
            1 => {
                let r = a | b;
                self.logic_flags16(r);
                r
            }
            2 => self.add16(a, b, u16::from(self.has_flag(flag::CF))),
            3 => self.sub16(a, b, u16::from(self.has_flag(flag::CF))),
            4 => {
                let r = a & b;
                self.logic_flags16(r);
                r
            }
            5 | 7 => self.sub16(a, b, 0),
            6 => {
                let r = a ^ b;
                self.logic_flags16(r);
                r
            }
            _ => unreachable!(),
        }
    }

    fn inc8(&mut self, a: u8) -> u8 {
        let cf = self.has_flag(flag::CF);
        let res = self.add8(a, 1, 0);
        self.put_flag(flag::CF, cf);
        res
    }

    fn dec8(&mut self, a: u8) -> u8 {
        let cf = self.has_flag(flag::CF);
        let res = self.sub8(a, 1, 0);
        self.put_flag(flag::CF, cf);
        res
    }

    fn inc16(&mut self, a: u16) -> u16 {
        let cf = self.has_flag(flag::CF);
        let res = self.add16(a, 1, 0);
        self.put_flag(flag::CF, cf);
        res
    }

    fn dec16(&mut self, a: u16) -> u16 {
        let cf = self.has_flag(flag::CF);
        let res = self.sub16(a, 1, 0);
        self.put_flag(flag::CF, cf);
        res
    }

    #[inline(always)]
    fn eval_cc(&self, cc: u8) -> bool {
        let inv = cc & 1 != 0;
        let cond = match cc >> 1 {
            0 => self.has_flag(flag::OF),
            1 => self.has_flag(flag::CF),
            2 => self.has_flag(flag::ZF),
            3 => self.has_flag(flag::CF) || self.has_flag(flag::ZF),
            4 => self.has_flag(flag::SF),
            5 => self.has_flag(flag::PF),
            6 => self.has_flag(flag::SF) != self.has_flag(flag::OF),
            7 => self.has_flag(flag::ZF) || (self.has_flag(flag::SF) != self.has_flag(flag::OF)),
            _ => unreachable!(),
        };
        cond ^ inv
    }

    // ------------------------------------------------------------------------
    // Shifts & rotates (80186/V30 count already masked & 0x1F)
    // ------------------------------------------------------------------------

    pub(crate) fn shift8(&mut self, op: u8, mut val: u8, count: u8) -> u8 {
        if count == 0 {
            return val;
        }
        match op {
            0 => {
                // ROL
                val = val.rotate_left(u32::from(count & 7));
                let cf = val & 1 != 0;
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, (val & 0x80 != 0) ^ cf);
            }
            1 => {
                // ROR
                val = val.rotate_right(u32::from(count & 7));
                let cf = val & 0x80 != 0;
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, ((val ^ (val << 1)) & 0x80) != 0);
            }
            2 => {
                // RCL (9-bit rotate left through CF; count is in 1..=31)
                let mut cf = self.has_flag(flag::CF);
                let r = if count >= 27 {
                    count - 27
                } else if count >= 18 {
                    count - 18
                } else if count >= 9 {
                    count - 9
                } else {
                    count
                };
                if r > 0 {
                    let wide = (u32::from(cf) << 8) | u32::from(val);
                    let shifted = (wide << r) | (wide >> (9 - r));
                    val = shifted as u8;
                    cf = shifted & 0x100 != 0;
                }
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, (val & 0x80 != 0) ^ cf);
            }
            3 => {
                // RCR (9-bit rotate right through CF; count is in 1..=31)
                let mut cf = self.has_flag(flag::CF);
                let r = if count >= 27 {
                    count - 27
                } else if count >= 18 {
                    count - 18
                } else if count >= 9 {
                    count - 9
                } else {
                    count
                };
                if r > 0 {
                    let wide = (u32::from(cf) << 8) | u32::from(val);
                    let shifted = (wide >> r) | (wide << (9 - r));
                    val = shifted as u8;
                    cf = shifted & 0x100 != 0;
                }
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, ((val ^ (val << 1)) & 0x80) != 0);
            }
            4 | 6 => {
                // SHL / SAL
                let cf = if count < 8 {
                    let c = ((val >> (8 - count)) & 1) != 0;
                    val <<= count;
                    c
                } else if count == 8 {
                    let c = val & 1 != 0;
                    val = 0;
                    c
                } else {
                    val = 0;
                    false
                };
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, (val & 0x80 != 0) ^ cf);
                self.set_szp8(val);
            }
            5 => {
                // SHR
                let msb_before = val & 0x80 != 0;
                let cf = if count < 8 {
                    let c = ((val >> (count - 1)) & 1) != 0;
                    val >>= count;
                    c
                } else if count == 8 {
                    val = 0;
                    msb_before
                } else {
                    val = 0;
                    false
                };
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, msb_before);
                self.set_szp8(val);
            }
            7 => {
                // SAR
                let cf = if count < 8 {
                    let c = ((val >> (count - 1)) & 1) != 0;
                    val = ((val as i8) >> count) as u8;
                    c
                } else {
                    let sign = val & 0x80 != 0;
                    val = if sign { 0xFF } else { 0x00 };
                    sign
                };
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, false);
                self.set_szp8(val);
            }
            _ => unreachable!(),
        }
        val
    }

    pub(crate) fn shift16(&mut self, op: u8, mut val: u16, count: u8) -> u16 {
        if count == 0 {
            return val;
        }
        match op {
            0 => {
                // ROL
                val = val.rotate_left(u32::from(count & 15));
                let cf = val & 1 != 0;
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, (val & 0x8000 != 0) ^ cf);
            }
            1 => {
                // ROR
                val = val.rotate_right(u32::from(count & 15));
                let cf = val & 0x8000 != 0;
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, ((val ^ (val << 1)) & 0x8000) != 0);
            }
            2 => {
                // RCL (17-bit rotate left through CF; count is in 1..=31)
                let mut cf = self.has_flag(flag::CF);
                let r = if count >= 17 { count - 17 } else { count };
                if r > 0 {
                    let wide = (u32::from(cf) << 16) | u32::from(val);
                    let shifted = (wide << r) | (wide >> (17 - r));
                    val = shifted as u16;
                    cf = shifted & 0x1_0000 != 0;
                }
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, (val & 0x8000 != 0) ^ cf);
            }
            3 => {
                // RCR (17-bit rotate right through CF; count is in 1..=31)
                let mut cf = self.has_flag(flag::CF);
                let r = if count >= 17 { count - 17 } else { count };
                if r > 0 {
                    let wide = (u32::from(cf) << 16) | u32::from(val);
                    let shifted = (wide >> r) | (wide << (17 - r));
                    val = shifted as u16;
                    cf = shifted & 0x1_0000 != 0;
                }
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, ((val ^ (val << 1)) & 0x8000) != 0);
            }
            4 | 6 => {
                // SHL / SAL
                let cf = if count < 16 {
                    let c = ((val >> (16 - count)) & 1) != 0;
                    val <<= count;
                    c
                } else if count == 16 {
                    let c = val & 1 != 0;
                    val = 0;
                    c
                } else {
                    val = 0;
                    false
                };
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, (val & 0x8000 != 0) ^ cf);
                self.set_szp16(val);
            }
            5 => {
                // SHR
                let msb_before = val & 0x8000 != 0;
                let cf = if count < 16 {
                    let c = ((val >> (count - 1)) & 1) != 0;
                    val >>= count;
                    c
                } else if count == 16 {
                    val = 0;
                    msb_before
                } else {
                    val = 0;
                    false
                };
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, msb_before);
                self.set_szp16(val);
            }
            7 => {
                // SAR
                let cf = if count < 16 {
                    let c = ((val >> (count - 1)) & 1) != 0;
                    val = ((val as i16) >> count) as u16;
                    c
                } else {
                    let sign = val & 0x8000 != 0;
                    val = if sign { 0xFFFF } else { 0x0000 };
                    sign
                };
                self.put_flag(flag::CF, cf);
                self.put_flag(flag::OF, false);
                self.set_szp16(val);
            }
            _ => unreachable!(),
        }
        val
    }

    // ------------------------------------------------------------------------
    // BCD / ASCII adjustments
    // ------------------------------------------------------------------------

    fn daa(&mut self) {
        let old_al = self.r8(0);
        let old_cf = self.has_flag(flag::CF);
        let mut al = old_al;
        let mut cf = false;
        let af = if (old_al & 0x0F) > 9 || self.has_flag(flag::AF) {
            let (next, carry) = al.overflowing_add(6);
            al = next;
            cf = old_cf || carry;
            true
        } else {
            false
        };
        if old_al > 0x99 || old_cf {
            al = al.wrapping_add(0x60);
            cf = true;
        }
        self.set_r8(0, al);
        self.set_szp8(al);
        self.put_flag(flag::AF, af);
        self.put_flag(flag::CF, cf);
    }

    fn das(&mut self) {
        let old_al = self.r8(0);
        let old_cf = self.has_flag(flag::CF);
        let mut al = old_al;
        let mut cf = false;
        let af = if (old_al & 0x0F) > 9 || self.has_flag(flag::AF) {
            let (next, borrow) = al.overflowing_sub(6);
            al = next;
            cf = old_cf || borrow;
            true
        } else {
            false
        };
        if old_al > 0x99 || old_cf {
            al = al.wrapping_sub(0x60);
            cf = true;
        }
        self.set_r8(0, al);
        self.set_szp8(al);
        self.put_flag(flag::AF, af);
        self.put_flag(flag::CF, cf);
    }

    fn aaa(&mut self) {
        let al = self.r8(0);
        let ah = self.r8(4);
        if (al & 0x0F) > 9 || self.has_flag(flag::AF) {
            self.set_r8(0, al.wrapping_add(6) & 0x0F);
            self.set_r8(4, ah.wrapping_add(1));
            self.put_flag(flag::AF, true);
            self.put_flag(flag::CF, true);
        } else {
            self.set_r8(0, al & 0x0F);
            self.put_flag(flag::AF, false);
            self.put_flag(flag::CF, false);
        }
    }

    fn aas(&mut self) {
        let al = self.r8(0);
        let ah = self.r8(4);
        if (al & 0x0F) > 9 || self.has_flag(flag::AF) {
            self.set_r8(0, al.wrapping_sub(6) & 0x0F);
            self.set_r8(4, ah.wrapping_sub(1));
            self.put_flag(flag::AF, true);
            self.put_flag(flag::CF, true);
        } else {
            self.set_r8(0, al & 0x0F);
            self.put_flag(flag::AF, false);
            self.put_flag(flag::CF, false);
        }
    }

    // ------------------------------------------------------------------------
    // Group 3 (0xF6 / 0xF7) and Group 5 (0xFF)
    // ------------------------------------------------------------------------

    fn exec_group3_8<B: Bus>(&mut self, bus: &mut B, seg_override: Option<usize>) -> u32 {
        let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
        match op {
            0 | 1 => {
                // TEST r/m8, imm8 (op=1 is an undocumented alias of op=0 on 8086/80186/V30)
                let imm = self.fetch_u8(bus);
                let a = self.read_rm8(bus, loc);
                self.logic_flags8(a & imm);
                1 + ea_c
            }
            2 => {
                // NOT r/m8
                let a = self.read_rm8(bus, loc);
                self.write_rm8(bus, loc, !a);
                1 + ea_c
            }
            3 => {
                // NEG r/m8
                let a = self.read_rm8(bus, loc);
                let res = self.sub8(0, a, 0);
                self.write_rm8(bus, loc, res);
                1 + ea_c
            }
            4 => {
                // MUL r/m8
                let a = u16::from(self.r8(0));
                let b = u16::from(self.read_rm8(bus, loc));
                let prod = a * b;
                self.set_r16(reg16::AX, prod);
                let ovf = (prod >> 8) != 0;
                self.put_flag(flag::CF, ovf);
                self.put_flag(flag::OF, ovf);
                3 + ea_c
            }
            5 => {
                // IMUL r/m8
                let a = i16::from(self.r8(0) as i8);
                let b = i16::from(self.read_rm8(bus, loc) as i8);
                let prod = (a * b) as u16;
                self.set_r16(reg16::AX, prod);
                let ovf = i16::from(prod as u8 as i8) != (prod as i16);
                self.put_flag(flag::CF, ovf);
                self.put_flag(flag::OF, ovf);
                3 + ea_c
            }
            6 => {
                // DIV r/m8
                let div = u16::from(self.read_rm8(bus, loc));
                if let Some(col) = self.nec_col() {
                    self.nec_div(bus, col, div, false, false);
                    return 15 + ea_c;
                }
                if div == 0 {
                    return 15 + ea_c + self.interrupt(bus, 0);
                }
                let num = self.r16(reg16::AX);
                let quot = num / div;
                if quot > 0xFF {
                    return 15 + ea_c + self.interrupt(bus, 0);
                }
                let rem = (num % div) as u8;
                self.set_r8(0, quot as u8);
                self.set_r8(4, rem);
                15 + ea_c
            }
            7 => {
                // IDIV r/m8
                let raw = self.read_rm8(bus, loc);
                if let Some(col) = self.nec_col() {
                    self.nec_div(bus, col, u16::from(raw), false, true);
                    return 17 + ea_c;
                }
                let div = i16::from(raw as i8);
                if div == 0 {
                    return 17 + ea_c + self.interrupt(bus, 0);
                }
                let num = self.r16(reg16::AX) as i16;
                if num == i16::MIN && div == -1 {
                    return 17 + ea_c + self.interrupt(bus, 0);
                }
                let quot = num / div;
                if !(-128..=127).contains(&quot) {
                    return 17 + ea_c + self.interrupt(bus, 0);
                }
                let rem = (num % div) as i8 as u8;
                self.set_r8(0, quot as i8 as u8);
                self.set_r8(4, rem);
                17 + ea_c
            }
            _ => unreachable!(),
        }
    }

    fn exec_group3_16<B: Bus>(&mut self, bus: &mut B, seg_override: Option<usize>) -> u32 {
        let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
        match op {
            0 | 1 => {
                let imm = self.fetch_u16(bus);
                let a = self.read_rm16(bus, loc);
                self.logic_flags16(a & imm);
                1 + ea_c
            }
            2 => {
                let a = self.read_rm16(bus, loc);
                self.write_rm16(bus, loc, !a);
                1 + ea_c
            }
            3 => {
                let a = self.read_rm16(bus, loc);
                let res = self.sub16(0, a, 0);
                self.write_rm16(bus, loc, res);
                1 + ea_c
            }
            4 => {
                let a = u32::from(self.r16(reg16::AX));
                let b = u32::from(self.read_rm16(bus, loc));
                let prod = a * b;
                self.set_r16(reg16::AX, prod as u16);
                self.set_r16(reg16::DX, (prod >> 16) as u16);
                let ovf = (prod >> 16) != 0;
                self.put_flag(flag::CF, ovf);
                self.put_flag(flag::OF, ovf);
                3 + ea_c
            }
            5 => {
                let a = i32::from(self.r16(reg16::AX) as i16);
                let b = i32::from(self.read_rm16(bus, loc) as i16);
                let prod = (a * b) as u32;
                let lo = prod as u16;
                let hi = (prod >> 16) as u16;
                self.set_r16(reg16::AX, lo);
                self.set_r16(reg16::DX, hi);
                let ovf = i32::from(lo as i16) != (prod as i32);
                self.put_flag(flag::CF, ovf);
                self.put_flag(flag::OF, ovf);
                3 + ea_c
            }
            6 => {
                let raw = self.read_rm16(bus, loc);
                if let Some(col) = self.nec_col() {
                    self.nec_div(bus, col, raw, true, false);
                    return 23 + ea_c;
                }
                let div = u32::from(raw);
                if div == 0 {
                    return 23 + ea_c + self.interrupt(bus, 0);
                }
                let num = (u32::from(self.r16(reg16::DX)) << 16) | u32::from(self.r16(reg16::AX));
                let quot = num / div;
                if quot > 0xFFFF {
                    return 23 + ea_c + self.interrupt(bus, 0);
                }
                let rem = (num % div) as u16;
                self.set_r16(reg16::AX, quot as u16);
                self.set_r16(reg16::DX, rem);
                23 + ea_c
            }
            7 => {
                let raw = self.read_rm16(bus, loc);
                if let Some(col) = self.nec_col() {
                    self.nec_div(bus, col, raw, true, true);
                    return 24 + ea_c;
                }
                let div = i32::from(raw as i16);
                if div == 0 {
                    return 24 + ea_c + self.interrupt(bus, 0);
                }
                let num = ((i32::from(self.r16(reg16::DX) as i16)) << 16)
                    | i32::from(self.r16(reg16::AX));
                if num == i32::MIN && div == -1 {
                    return 24 + ea_c + self.interrupt(bus, 0);
                }
                let quot = num / div;
                if !(-32768..=32767).contains(&quot) {
                    return 24 + ea_c + self.interrupt(bus, 0);
                }
                let rem = (num % div) as i16 as u16;
                self.set_r16(reg16::AX, quot as i16 as u16);
                self.set_r16(reg16::DX, rem);
                24 + ea_c
            }
            _ => unreachable!(),
        }
    }

    fn exec_group5<B: Bus>(&mut self, bus: &mut B, seg_override: Option<usize>) -> u32 {
        let (op, loc, ea_c) = self.decode_modrm(bus, seg_override);
        match op {
            0 => {
                let v = self.inc16(self.read_rm16(bus, loc));
                self.write_rm16(bus, loc, v);
                1 + ea_c + usize::from(!matches!(loc, RmLoc::Reg(_))) as u32 * 2
            }
            1 => {
                let v = self.dec16(self.read_rm16(bus, loc));
                self.write_rm16(bus, loc, v);
                1 + ea_c + usize::from(!matches!(loc, RmLoc::Reg(_))) as u32 * 2
            }
            2 => {
                // CALL r/m16
                let target = self.read_rm16(bus, loc);
                self.push(bus, self.ip);
                self.ip = target;
                6 + ea_c
            }
            3 => {
                // CALL m16:16
                if let RmLoc::Mem { seg: s, off } = loc {
                    let s = usize::from(s);
                    let new_ip = self.mem_read_u16(bus, s, off);
                    let new_cs = self.mem_read_u16(bus, s, off.wrapping_add(2));
                    self.push(bus, self.sreg[seg::CS]);
                    self.push(bus, self.ip);
                    self.ip = new_ip;
                    self.sreg[seg::CS] = new_cs;
                }
                11 + ea_c
            }
            4 => {
                // JMP r/m16
                self.ip = self.read_rm16(bus, loc);
                5 + ea_c
            }
            5 => {
                // JMP m16:16
                if let RmLoc::Mem { seg: s, off } = loc {
                    let s = usize::from(s);
                    self.ip = self.mem_read_u16(bus, s, off);
                    self.sreg[seg::CS] = self.mem_read_u16(bus, s, off.wrapping_add(2));
                }
                10 + ea_c
            }
            6 | 7 => {
                // PUSH r/m16 (op=7 is an alias)
                let v = self.read_rm16(bus, loc);
                self.push(bus, v);
                2 + ea_c
            }
            _ => unreachable!(),
        }
    }

    // ------------------------------------------------------------------------
    // String instructions (one iteration per step when REP-prefixed so
    // hardware timers, DMA, and interrupts remain cycle-granular)
    // ------------------------------------------------------------------------

    #[inline]
    fn str_delta(&self, word: bool) -> u16 {
        let step = if word { 2u16 } else { 1u16 };
        if self.has_flag(flag::DF) { step.wrapping_neg() } else { step }
    }

    #[inline]
    fn rep_compare_continue(&self, rep: RepMode) -> bool {
        match rep {
            RepMode::RepE => self.has_flag(flag::ZF),
            RepMode::RepNe => !self.has_flag(flag::ZF),
            RepMode::RepC => self.has_flag(flag::CF),
            RepMode::RepNc => !self.has_flag(flag::CF),
            RepMode::None => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_string_movs<B: Bus>(
        &mut self,
        bus: &mut B,
        word: bool,
        seg_override: Option<usize>,
        rep: RepMode,
        start_ip: u16,
        prefix_cycles: u32,
        rep_budget: u32,
    ) -> u32 {
        let src_seg = seg_override.unwrap_or(seg::DS);
        let si = self.gpr[reg16::SI];
        let di = self.gpr[reg16::DI];
        if rep != RepMode::None {
            let cx = self.gpr[reg16::CX];
            if cx == 0 {
                return 5;
            }
            let iter_cycles = prefix_cycles + 5;
            if cx > 1
                && rep_budget >= iter_cycles * 2
                && self.prefetch_len == 0
                && !self.has_flag(flag::DF)
            {
                let count = (rep_budget / iter_cycles).min(u32::from(cx)) as u16;
                let total_bytes = usize::from(count) * if word { 2 } else { 1 };
                if usize::from(si) + total_bytes <= 0x1_0000
                    && usize::from(di) + total_bytes <= 0x1_0000
                {
                    let src_phys = Self::phys(self.sreg[src_seg], si);
                    let dst_phys = Self::phys(self.sreg[seg::ES], di);
                    let touches_v25_ida = self.model.is_v25_family()
                        && (self.v25_range_overlaps_ida(src_phys, total_bytes as u32)
                            || self.v25_range_overlaps_ida(dst_phys, total_bytes as u32));
                    if !touches_v25_ida
                        && bus.try_rep_movs(src_phys, dst_phys, word, usize::from(count))
                    {
                        let rem = cx - count;
                        self.gpr[reg16::CX] = rem;
                        self.gpr[reg16::SI] = si.wrapping_add(total_bytes as u16);
                        self.gpr[reg16::DI] = di.wrapping_add(total_bytes as u16);
                        if rem != 0 {
                            self.ip = start_ip;
                        }
                        return (u32::from(count) - 1) * iter_cycles + 5;
                    }
                }
            }
            self.gpr[reg16::CX] = cx.wrapping_sub(1);
            if self.gpr[reg16::CX] != 0 {
                self.ip = start_ip;
            }
        }
        if word {
            let v = self.mem_read_u16(bus, src_seg, si);
            self.mem_write_u16(bus, seg::ES, di, v);
        } else {
            let v = self.mem_read_u8(bus, src_seg, si);
            self.mem_write_u8(bus, seg::ES, di, v);
        }
        let d = self.str_delta(word);
        self.gpr[reg16::SI] = si.wrapping_add(d);
        self.gpr[reg16::DI] = di.wrapping_add(d);
        5
    }

    fn exec_string_cmps<B: Bus>(
        &mut self,
        bus: &mut B,
        word: bool,
        seg_override: Option<usize>,
        rep: RepMode,
        start_ip: u16,
    ) -> u32 {
        if rep != RepMode::None && self.gpr[reg16::CX] == 0 {
            return 5;
        }
        let src_seg = seg_override.unwrap_or(seg::DS);
        let si = self.gpr[reg16::SI];
        let di = self.gpr[reg16::DI];
        if word {
            let a = self.mem_read_u16(bus, src_seg, si);
            let b = self.mem_read_u16(bus, seg::ES, di);
            let _ = self.sub16(a, b, 0);
        } else {
            let a = self.mem_read_u8(bus, src_seg, si);
            let b = self.mem_read_u8(bus, seg::ES, di);
            let _ = self.sub8(a, b, 0);
        }
        let d = self.str_delta(word);
        self.gpr[reg16::SI] = si.wrapping_add(d);
        self.gpr[reg16::DI] = di.wrapping_add(d);
        if rep != RepMode::None {
            self.gpr[reg16::CX] = self.gpr[reg16::CX].wrapping_sub(1);
            if self.gpr[reg16::CX] != 0 && self.rep_compare_continue(rep) {
                self.ip = start_ip;
            }
        }
        6
    }

    fn exec_string_stos<B: Bus>(
        &mut self,
        bus: &mut B,
        word: bool,
        rep: RepMode,
        start_ip: u16,
        prefix_cycles: u32,
        rep_budget: u32,
    ) -> u32 {
        let di = self.gpr[reg16::DI];
        if rep != RepMode::None {
            let cx = self.gpr[reg16::CX];
            if cx == 0 {
                return 3;
            }
            let iter_cycles = prefix_cycles + 3;
            if cx > 1
                && rep_budget >= iter_cycles * 2
                && self.prefetch_len == 0
                && !self.has_flag(flag::DF)
            {
                let count = (rep_budget / iter_cycles).min(u32::from(cx)) as u16;
                let total_bytes = usize::from(count) * if word { 2 } else { 1 };
                if usize::from(di) + total_bytes <= 0x1_0000 {
                    let dst_phys = Self::phys(self.sreg[seg::ES], di);
                    let touches_v25_ida = self.model.is_v25_family()
                        && self.v25_range_overlaps_ida(dst_phys, total_bytes as u32);
                    if !touches_v25_ida
                        && bus.try_rep_stos(dst_phys, self.r16(reg16::AX), word, usize::from(count))
                    {
                        let rem = cx - count;
                        self.gpr[reg16::CX] = rem;
                        self.gpr[reg16::DI] = di.wrapping_add(total_bytes as u16);
                        if rem != 0 {
                            self.ip = start_ip;
                        }
                        return (u32::from(count) - 1) * iter_cycles + 3;
                    }
                }
            }
            self.gpr[reg16::CX] = cx.wrapping_sub(1);
            if self.gpr[reg16::CX] != 0 {
                self.ip = start_ip;
            }
        }
        if word {
            self.mem_write_u16(bus, seg::ES, di, self.r16(reg16::AX));
        } else {
            self.mem_write_u8(bus, seg::ES, di, self.r8(0));
        }
        self.gpr[reg16::DI] = di.wrapping_add(self.str_delta(word));
        3
    }

    fn exec_string_lods<B: Bus>(
        &mut self,
        bus: &mut B,
        word: bool,
        seg_override: Option<usize>,
        rep: RepMode,
        start_ip: u16,
    ) -> u32 {
        if rep != RepMode::None {
            if self.gpr[reg16::CX] == 0 {
                return 3;
            }
            self.gpr[reg16::CX] = self.gpr[reg16::CX].wrapping_sub(1);
            if self.gpr[reg16::CX] != 0 {
                self.ip = start_ip;
            }
        }
        let src_seg = seg_override.unwrap_or(seg::DS);
        let si = self.gpr[reg16::SI];
        if word {
            let v = self.mem_read_u16(bus, src_seg, si);
            self.set_r16(reg16::AX, v);
        } else {
            let v = self.mem_read_u8(bus, src_seg, si);
            self.set_r8(0, v);
        }
        self.gpr[reg16::SI] = si.wrapping_add(self.str_delta(word));
        3
    }

    fn exec_string_scas<B: Bus>(
        &mut self,
        bus: &mut B,
        word: bool,
        rep: RepMode,
        start_ip: u16,
    ) -> u32 {
        if rep != RepMode::None && self.gpr[reg16::CX] == 0 {
            return 4;
        }
        let di = self.gpr[reg16::DI];
        if word {
            let a = self.r16(reg16::AX);
            let b = self.mem_read_u16(bus, seg::ES, di);
            let _ = self.sub16(a, b, 0);
        } else {
            let a = self.r8(0);
            let b = self.mem_read_u8(bus, seg::ES, di);
            let _ = self.sub8(a, b, 0);
        }
        self.gpr[reg16::DI] = di.wrapping_add(self.str_delta(word));
        if rep != RepMode::None {
            self.gpr[reg16::CX] = self.gpr[reg16::CX].wrapping_sub(1);
            if self.gpr[reg16::CX] != 0 && self.rep_compare_continue(rep) {
                self.ip = start_ip;
            }
        }
        4
    }

    fn exec_string_ins<B: Bus>(
        &mut self,
        bus: &mut B,
        word: bool,
        rep: RepMode,
        start_ip: u16,
    ) -> u32 {
        if rep != RepMode::None {
            if self.gpr[reg16::CX] == 0 {
                return 6;
            }
            self.gpr[reg16::CX] = self.gpr[reg16::CX].wrapping_sub(1);
            if self.gpr[reg16::CX] != 0 {
                self.ip = start_ip;
            }
        }
        let port = self.r16(reg16::DX);
        let di = self.gpr[reg16::DI];
        if word {
            let v = bus.in_u16(port);
            self.mem_write_u16(bus, seg::ES, di, v);
        } else {
            let v = bus.in_u8(port);
            self.mem_write_u8(bus, seg::ES, di, v);
        }
        self.gpr[reg16::DI] = di.wrapping_add(self.str_delta(word));
        6
    }

    fn exec_string_outs<B: Bus>(
        &mut self,
        bus: &mut B,
        word: bool,
        seg_override: Option<usize>,
        rep: RepMode,
        start_ip: u16,
    ) -> u32 {
        if rep != RepMode::None {
            if self.gpr[reg16::CX] == 0 {
                return 6;
            }
            self.gpr[reg16::CX] = self.gpr[reg16::CX].wrapping_sub(1);
            if self.gpr[reg16::CX] != 0 {
                self.ip = start_ip;
            }
        }
        let port = self.r16(reg16::DX);
        let src_seg = seg_override.unwrap_or(seg::DS);
        let si = self.gpr[reg16::SI];
        if word {
            let v = self.mem_read_u16(bus, src_seg, si);
            bus.out_u16(port, v);
        } else {
            let v = self.mem_read_u8(bus, src_seg, si);
            bus.out_u8(port, v);
        }
        self.gpr[reg16::SI] = si.wrapping_add(self.str_delta(word));
        6
    }
}

/// Operation kind for NEC V20/V30 packed BCD string instructions.
#[derive(Clone, Copy)]
enum BcdStringOp {
    Add,
    Sub,
    Cmp,
}
