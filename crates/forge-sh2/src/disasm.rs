//! SH-1/SH-2 instruction text, for developer tools that read a game's own code.
//!
//! Written from the instruction table of Hitachi's public *SH-1/SH-2 Programming Manual*.
//! Mnemonics follow the manual's syntax. `@(disp,PC)` loads and PC-relative branches show
//! the address they resolve to.

/// Returns the manual's text for opcode `op` fetched at address `pc`.
///
/// Unknown encodings come back as `.word 0xXXXX`.
#[must_use]
pub fn disasm(op: u16, pc: u32) -> String {
    let n = (op >> 8) & 0xF;
    let m = (op >> 4) & 0xF;
    let d4 = u32::from(op & 0xF);
    let d8 = u32::from(op & 0xFF);
    let i8s = i32::from(op as u8 as i8);
    let bdisp8 = pc.wrapping_add(4).wrapping_add((i8s * 2) as u32);
    let d12 = i32::from(((op & 0xFFF) << 4) as i16 >> 4);
    let bdisp12 = pc.wrapping_add(4).wrapping_add((d12 * 2) as u32);
    let unknown = || format!(".word 0x{op:04X}");
    match op >> 12 {
        0x0 => match op & 0xF {
            0x2 => match m {
                0 => format!("STC SR,R{n}"),
                1 => format!("STC GBR,R{n}"),
                2 => format!("STC VBR,R{n}"),
                _ => unknown(),
            },
            0x3 => match m {
                0 => format!("BSRF R{n}"),
                2 => format!("BRAF R{n}"),
                _ => unknown(),
            },
            0x4 => format!("MOV.B R{m},@(R0,R{n})"),
            0x5 => format!("MOV.W R{m},@(R0,R{n})"),
            0x6 => format!("MOV.L R{m},@(R0,R{n})"),
            0x7 => format!("MUL.L R{m},R{n}"),
            0x8 => match op {
                0x0008 => "CLRT".into(),
                0x0018 => "SETT".into(),
                0x0028 => "CLRMAC".into(),
                _ => unknown(),
            },
            0x9 => match op & 0xF0 {
                0x00 if n == 0 => "NOP".into(),
                0x10 if n == 0 => "DIV0U".into(),
                0x20 => format!("MOVT R{n}"),
                _ => unknown(),
            },
            0xA => match m {
                0 => format!("STS MACH,R{n}"),
                1 => format!("STS MACL,R{n}"),
                2 => format!("STS PR,R{n}"),
                _ => unknown(),
            },
            0xB => match op {
                0x000B => "RTS".into(),
                0x001B => "SLEEP".into(),
                0x002B => "RTE".into(),
                _ => unknown(),
            },
            0xC => format!("MOV.B @(R0,R{m}),R{n}"),
            0xD => format!("MOV.W @(R0,R{m}),R{n}"),
            0xE => format!("MOV.L @(R0,R{m}),R{n}"),
            0xF => format!("MAC.L @R{m}+,@R{n}+"),
            _ => unknown(),
        },
        0x1 => format!("MOV.L R{m},@({},R{n})", d4 * 4),
        0x2 => match op & 0xF {
            0x0 => format!("MOV.B R{m},@R{n}"),
            0x1 => format!("MOV.W R{m},@R{n}"),
            0x2 => format!("MOV.L R{m},@R{n}"),
            0x4 => format!("MOV.B R{m},@-R{n}"),
            0x5 => format!("MOV.W R{m},@-R{n}"),
            0x6 => format!("MOV.L R{m},@-R{n}"),
            0x7 => format!("DIV0S R{m},R{n}"),
            0x8 => format!("TST R{m},R{n}"),
            0x9 => format!("AND R{m},R{n}"),
            0xA => format!("XOR R{m},R{n}"),
            0xB => format!("OR R{m},R{n}"),
            0xC => format!("CMP/STR R{m},R{n}"),
            0xD => format!("XTRCT R{m},R{n}"),
            0xE => format!("MULU.W R{m},R{n}"),
            0xF => format!("MULS.W R{m},R{n}"),
            _ => unknown(),
        },
        0x3 => {
            let name = match op & 0xF {
                0x0 => "CMP/EQ",
                0x2 => "CMP/HS",
                0x3 => "CMP/GE",
                0x4 => "DIV1",
                0x5 => "DMULU.L",
                0x6 => "CMP/HI",
                0x7 => "CMP/GT",
                0x8 => "SUB",
                0xA => "SUBC",
                0xB => "SUBV",
                0xC => "ADD",
                0xD => "DMULS.L",
                0xE => "ADDC",
                0xF => "ADDV",
                _ => return unknown(),
            };
            format!("{name} R{m},R{n}")
        }
        0x4 => {
            let s = match op & 0xFF {
                0x00 => "SHLL",
                0x01 => "SHLR",
                0x02 => return format!("STS.L MACH,@-R{n}"),
                0x03 => return format!("STC.L SR,@-R{n}"),
                0x04 => "ROTL",
                0x05 => "ROTR",
                0x06 => return format!("LDS.L @R{n}+,MACH"),
                0x07 => return format!("LDC.L @R{n}+,SR"),
                0x08 => "SHLL2",
                0x09 => "SHLR2",
                0x0A => return format!("LDS R{n},MACH"),
                0x0B => return format!("JSR @R{n}"),
                0x0E => return format!("LDC R{n},SR"),
                0x10 => "DT",
                0x11 => "CMP/PZ",
                0x12 => return format!("STS.L MACL,@-R{n}"),
                0x13 => return format!("STC.L GBR,@-R{n}"),
                0x15 => "CMP/PL",
                0x16 => return format!("LDS.L @R{n}+,MACL"),
                0x17 => return format!("LDC.L @R{n}+,GBR"),
                0x18 => "SHLL8",
                0x19 => "SHLR8",
                0x1A => return format!("LDS R{n},MACL"),
                0x1B => return format!("TAS.B @R{n}"),
                0x1E => return format!("LDC R{n},GBR"),
                0x20 => "SHAL",
                0x21 => "SHAR",
                0x22 => return format!("STS.L PR,@-R{n}"),
                0x23 => return format!("STC.L VBR,@-R{n}"),
                0x24 => "ROTCL",
                0x25 => "ROTCR",
                0x26 => return format!("LDS.L @R{n}+,PR"),
                0x27 => return format!("LDC.L @R{n}+,VBR"),
                0x28 => "SHLL16",
                0x29 => "SHLR16",
                0x2A => return format!("LDS R{n},PR"),
                0x2B => return format!("JMP @R{n}"),
                0x2E => return format!("LDC R{n},VBR"),
                _ if op & 0xF == 0xF => return format!("MAC.W @R{m}+,@R{n}+"),
                _ => return unknown(),
            };
            format!("{s} R{n}")
        }
        0x5 => format!("MOV.L @({},R{m}),R{n}", d4 * 4),
        0x6 => {
            let name = match op & 0xF {
                0x0 => return format!("MOV.B @R{m},R{n}"),
                0x1 => return format!("MOV.W @R{m},R{n}"),
                0x2 => return format!("MOV.L @R{m},R{n}"),
                0x3 => "MOV",
                0x4 => return format!("MOV.B @R{m}+,R{n}"),
                0x5 => return format!("MOV.W @R{m}+,R{n}"),
                0x6 => return format!("MOV.L @R{m}+,R{n}"),
                0x7 => "NOT",
                0x8 => "SWAP.B",
                0x9 => "SWAP.W",
                0xA => "NEGC",
                0xB => "NEG",
                0xC => "EXTU.B",
                0xD => "EXTU.W",
                0xE => "EXTS.B",
                _ => "EXTS.W",
            };
            format!("{name} R{m},R{n}")
        }
        0x7 => format!("ADD #{i8s},R{n}"),
        0x8 => match n {
            0x0 => format!("MOV.B R0,@({d4},R{m})"),
            0x1 => format!("MOV.W R0,@({},R{m})", d4 * 2),
            0x4 => format!("MOV.B @({d4},R{m}),R0"),
            0x5 => format!("MOV.W @({},R{m}),R0", d4 * 2),
            0x8 => format!("CMP/EQ #{i8s},R0"),
            0x9 => format!("BT 0x{bdisp8:08X}"),
            0xB => format!("BF 0x{bdisp8:08X}"),
            0xD => format!("BT/S 0x{bdisp8:08X}"),
            0xF => format!("BF/S 0x{bdisp8:08X}"),
            _ => unknown(),
        },
        0x9 => {
            let a = pc.wrapping_add(4).wrapping_add(d8 * 2);
            format!("MOV.W @(0x{a:08X}),R{n}")
        }
        0xA => format!("BRA 0x{bdisp12:08X}"),
        0xB => format!("BSR 0x{bdisp12:08X}"),
        0xC => match n {
            0x0 => format!("MOV.B R0,@({d8},GBR)"),
            0x1 => format!("MOV.W R0,@({},GBR)", d8 * 2),
            0x2 => format!("MOV.L R0,@({},GBR)", d8 * 4),
            0x3 => format!("TRAPA #{d8}"),
            0x4 => format!("MOV.B @({d8},GBR),R0"),
            0x5 => format!("MOV.W @({},GBR),R0", d8 * 2),
            0x6 => format!("MOV.L @({},GBR),R0", d8 * 4),
            0x7 => {
                let a = (pc.wrapping_add(4) & !3).wrapping_add(d8 * 4);
                format!("MOVA @(0x{a:08X}),R0")
            }
            0x8 => format!("TST #{d8},R0"),
            0x9 => format!("AND #{d8},R0"),
            0xA => format!("XOR #{d8},R0"),
            0xB => format!("OR #{d8},R0"),
            0xC => format!("TST.B #{d8},@(R0,GBR)"),
            0xD => format!("AND.B #{d8},@(R0,GBR)"),
            0xE => format!("XOR.B #{d8},@(R0,GBR)"),
            _ => format!("OR.B #{d8},@(R0,GBR)"),
        },
        0xD => {
            let a = (pc.wrapping_add(4) & !3).wrapping_add(d8 * 4);
            format!("MOV.L @(0x{a:08X}),R{n}")
        }
        0xE => format!("MOV #{i8s},R{n}"),
        _ => unknown(),
    }
}

/// Address that an `@(disp,PC)` load at `pc` reads, with its size in bytes, or `None`.
#[must_use]
pub fn pc_relative_load(op: u16, pc: u32) -> Option<(u32, u8)> {
    let d8 = u32::from(op & 0xFF);
    match op >> 12 {
        0x9 => Some((pc.wrapping_add(4).wrapping_add(d8 * 2), 2)),
        0xD => Some(((pc.wrapping_add(4) & !3).wrapping_add(d8 * 4), 4)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_forms() {
        assert_eq!(disasm(0x0009, 0), "NOP");
        assert_eq!(disasm(0x000B, 0), "RTS");
        assert_eq!(disasm(0x412E, 0), "LDC R1,VBR");
        assert_eq!(disasm(0xD102, 0x1000), "MOV.L @(0x0000100C),R1");
        assert_eq!(disasm(0xAFFE, 0x1000), "BRA 0x00001000");
        assert_eq!(disasm(0x8BFE, 0x1000), "BF 0x00001000");
        assert_eq!(disasm(0x6213, 0), "MOV R1,R2");
        assert_eq!(disasm(0xE1FF, 0), "MOV #-1,R1");
        assert_eq!(disasm(0x4F22, 0), "STS.L PR,@-R15");
        assert_eq!(pc_relative_load(0xD102, 0x1002), Some((0x100C, 4)));
    }
}
