//! Built-in open-source BIOS, SFIX font, and SM1 Z80 sound driver replacements
//! for the SNK Neo Geo MVS, AES, and Neo Geo CD / CDZ.
//!
//! Every image is generated programmatically from readable Rust source with no
//! proprietary bytes from SNK's ROMs.

#![forbid(unsafe_code)]

mod asm68k;
pub mod cd;
pub mod mvs_aes;
pub mod sfix;
pub mod sm1;
mod tables;

pub use cd::{CD_BIOS_SIZE, build_cd_bios, cd_svc};
pub use mvs_aes::{MVS_AES_BIOS_SIZE, build_mvs_aes_bios};
pub use sfix::{SFIX_SIZE, build_sfix};
pub use sm1::{SM1_SIZE, build_sm1};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mvs_aes_bios_places_header_and_jump_table_at_documented_addresses() {
        let mvs = build_mvs_aes_bios(true, 1);
        assert_eq!(mvs.len(), MVS_AES_BIOS_SIZE);
        assert_eq!(mvs[0x0400], 0x80); // MVS flag
        assert_eq!(mvs[0x0401], 0x01); // USA region
        // Check JMP abs.L opcodes (0x4EF9) at key BIOS vectors.
        for addr in [0x0402, 0x0438, 0x043E, 0x0444, 0x044A, 0x0450, 0x04C2, 0x04C8, 0x04CE] {
            let op = u16::from_be_bytes([mvs[addr], mvs[addr + 1]]);
            assert_eq!(op, 0x4EF9, "expected JMP abs.L at $C0{addr:04X}");
        }

        let aes = build_mvs_aes_bios(false, 0);
        assert_eq!(aes[0x0400], 0x00); // AES flag
        assert_eq!(aes[0x0401], 0x00); // Japan region
    }

    #[test]
    fn cd_bios_places_biosf_vectors_at_documented_addresses() {
        let cd = build_cd_bios(1);
        assert_eq!(cd.len(), CD_BIOS_SIZE);
        assert_eq!(cd[0x0400], 0x00);
        assert_eq!(cd[0x0401], 0x01);
        for addr in
            [0x0444, 0x044A, 0x04C2, 0x04C8, 0x0546, 0x0552, 0x055E, 0x0564, 0x056A, 0x0570, 0x0582]
        {
            let op = u16::from_be_bytes([cd[addr], cd[addr + 1]]);
            assert_eq!(op, 0x4EF9, "expected JMP abs.L at $C0{addr:04X}");
        }
    }

    #[test]
    fn sfix_and_sm1_have_expected_sizes_and_content() {
        let sfix = build_sfix();
        assert_eq!(sfix.len(), SFIX_SIZE);
        // Tile 'A' (0x41) should have non-zero pixels, blank tile 0xFF should be empty.
        assert!(sfix[0x41 * 32..0x42 * 32].iter().any(|&b| b != 0));
        assert!(sfix[0xFF * 32..0x100 * 32].iter().all(|&b| b == 0));

        let sm1 = build_sm1();
        assert_eq!(sm1.len(), SM1_SIZE);
        assert_eq!(sm1[0x0000], 0xF3); // DI
        assert_eq!(sm1[0x0066], 0xF5); // PUSH AF at NMI vector
    }

    #[test]
    fn mvs_bios_tail_contains_deterministic_non_constant_entropy() {
        let a = build_mvs_aes_bios(true, 1);
        let b = build_mvs_aes_bios(true, 1);
        assert_eq!(a, b);
        // KOF '98 reads $C04200+ for its startup PRNG table; tail must not be constant 0xFF.
        assert!(a[0x4200..0x4300].iter().any(|&x| x != 0xFF));
        assert!(a[0x4200..0x4300].iter().any(|&x| x != 0x00));
    }

    #[test]
    fn bios_roms_populate_documented_system_rom_math_tables() {
        for rom in [build_mvs_aes_bios(true, 1), build_cd_bios(1)] {
            // $C02000: 64x64 atan2 table (0..=64)
            assert_eq!(rom[0x2000], 64); // dx=0, dy=0
            assert_eq!(rom[0x2001], 0); // dx=1, dy=0 -> 0 deg
            assert_eq!(rom[0x2000 + 63 * 64], 64); // dx=0, dy=63 -> 90 deg
            assert_eq!(rom[0x2000 + 63 * 64 + 63], 32); // dx=63, dy=63 -> 45 deg

            // $C03000: 64x64 Euclidean distance table (0..=89)
            assert_eq!(rom[0x3000], 0);
            assert_eq!(rom[0x3000 + 63], 63);
            assert_eq!(rom[0x3000 + 3 * 64 + 4], 5); // 3-4-5 right triangle
            assert_eq!(rom[0x3000 + 63 * 64 + 63], 89);

            // $C04000: 256-word unsigned half-sine table with 0x0001 peak sentinel
            let sin_word =
                |i: usize| u16::from_be_bytes([rom[0x4000 + i * 2], rom[0x4001 + i * 2]]);
            assert_eq!(sin_word(0), 0x0000);
            assert_eq!(sin_word(32), 0xB505); // round(sin(pi/4) * 65536)
            assert_eq!(sin_word(64), 0x0001); // 1.0 peak sentinel
            assert_eq!(sin_word(128), 0x0000);
            assert_eq!(sin_word(192), 0x0001);
            assert_eq!(sin_word(32), sin_word(160)); // symmetric second half
        }
    }
}
