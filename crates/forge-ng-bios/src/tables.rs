//! Documented Neo Geo System ROM lookup tables mapped at `$C02000–$C043FF`.
//!
//! Computed purely from standard mathematics and the public NeoGeo Development
//! Wiki specification (`wiki.neogeodev.org/index.php/System_ROM_tables`), with
//! no proprietary bytes from SNK's BIOS ROMs:
//!
//! - **`$C02000–$C02FFF`** (`METRIC_DATA` angle table, 64 × 64 bytes):
//!   2D `atan2(dy, dx)` in 256-step circle units (`0..=64`, where `64` = 90°,
//!   `32` = 45°), indexed as `dy * 64 + dx`.
//! - **`$C03000–$C03FFF`** (`METRIC_DATA` distance table, 64 × 64 bytes):
//!   2D Euclidean distance `round(hypot(dx, dy))` (`0..=89`), indexed as
//!   `dy * 64 + dx`.
//! - **`$C04000–$C041FF`** (`SIN_DATA`, 256 big-endian 16-bit words):
//!   Two identical 128-entry half-sine magnitude tables in 0.16 unsigned fixed
//!   point (`round(|sin(i * π / 128)| * 65536)`), with the documented `0x0001`
//!   overflow sentinel at peak indices `64` and `192` (`|sin| == 1.0`).
//! - **`$C04200–$C043FF`** (`RND_DATA`, 512 pseudo-random bytes):
//!   Deterministic non-constant PRNG entropy table (used by titles such as
//!   *Soccer Brawl* and *The King of Fighters '98*).

use std::f64::consts::PI;

use crate::asm68k::Asm68k;

/// Emit the documented System ROM math and entropy tables at `$C02000–$C043FF`.
pub fn emit_system_tables(a: &mut Asm68k) {
    // $C02000..$C02FFF: 64x64 2D angle lookup table (atan2 in 1/256-turn units).
    // Row 0 ranges from 64 (dx=0) to 0 (dx=1..63); row 63 ranges from 64 to 32.
    a.pad_to(0x00C0_2000, 0xFF);
    for dy in 0u32..64 {
        for dx in 0u32..64 {
            let angle = if dx == 0 {
                64u8
            } else {
                ((f64::from(dy).atan2(f64::from(dx)) * 128.0 / PI).round() as u32).min(64) as u8
            };
            a.byte(angle);
        }
    }

    // $C03000..$C03FFF: 64x64 2D Euclidean distance lookup table (hypot(dx, dy)).
    // Row 0 ranges 0..=63; row 63 ranges 63..=89.
    a.pad_to(0x00C0_3000, 0xFF);
    for dy in 0u32..64 {
        for dx in 0u32..64 {
            let dist = f64::from(dx).hypot(f64::from(dy)).round() as u8;
            a.byte(dist);
        }
    }

    // $C04000..$C041FF: 256-word unsigned half-sine table (two identical 128-word halves).
    // Entries are 0.16 fixed point |sin(i * π / 128)| * 65536, with 0x0001 at peaks
    // (indices 64 and 192) where 1.0 overflows 16 bits.
    a.pad_to(0x00C0_4000, 0xFF);
    for i in 0u32..256 {
        let k = i & 0x7F;
        let val: u16 = if k == 64 {
            0x0001
        } else {
            let s = (f64::from(k) * PI / 128.0).sin();
            (s * 65536.0).round().clamp(0.0, 65535.0) as u16
        };
        a.word(val);
    }

    // $C04200..$C043FF: 512 bytes of deterministic pseudo-random entropy (RND_DATA).
    a.pad_to(0x00C0_4200, 0xFF);
    let mut x: u32 = 0x6D2B_79F5;
    for _ in 0..512 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        a.byte((x >> 16) as u8);
    }
}
