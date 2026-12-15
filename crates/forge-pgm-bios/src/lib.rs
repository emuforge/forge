//! Built-in clean-room Motorola 68000 BIOS replacement for the IGS PolyGame Master (PGM)
//! arcade system board.
//!
//! Assembled programmatically from readable Rust source (`asm68k.rs`) with zero proprietary bytes
//! from IGS's motherboard BIOS ROM (`pgm.zip`). Provides:
//! - A complete 128 KiB 68000 ROM image mapped at `0x000000..=0x01FFFF`;
//! - Clean cold-boot initialization of the supervisor stack, watchdog, 128 KiB Work RAM,
//!   Background/Text/Row-Scroll VRAM, Palette RAM, IGS023 video control registers, Z80 sound
//!   reset/latches, region code, and BCD calendar defaults;
//! - Seamless jump directly into the PGM cartridge header (`0x100000` SSP / `0x100004` PC) with
//!   register-preserving exception & IRQ trampolines forwarding vectors `2..=63` (including VBlank
//!   and TRAPs) to the cartridge vector table at `0x100000 + vec * 4`;
//! - Safe idle loop fallback when no cartridge is present;
//! - `forge-state` serialization (`PGMB` v1) for [`PgmBiosConfig`].
//!
//! Sources (facts only): Public IGS PGM 68000 hardware memory map documentation and Motorola
//! *MC68000 Programmer's Reference Manual*.

#![forbid(unsafe_code)]

mod asm68k;

use asm68k::Asm68k;
use forge_state::{StateIo, Stateful};

/// Size of the IGS PGM motherboard 68000 BIOS ROM (`128 KiB`, mapped at `0x000000..=0x01FFFF`).
pub const PGM_BIOS_SIZE: usize = 0x20000;

/// Base address of the BIOS ROM in 68000 address space.
pub const BIOS_BASE: u32 = 0x0000_0000;

/// Address of the deterministic clean-room BIOS metadata header inside the BIOS ROM.
pub const BIOS_META_ADDR: u32 = 0x0000_0400;

/// Base address of the PGM cartridge Program ROM (`P` ROM) and cartridge 68000 vector table.
pub const CART_BASE: u32 = 0x0010_0000;

/// Default initial Supervisor Stack Pointer (near top of 128 KiB Work RAM, leaving `0x81FE00..=0x81FFFF`
/// for BIOS work variables).
pub const DEFAULT_SSP: u32 = 0x0081_FE00;

/// Documented IGS PGM 68000 hardware memory map constants.
pub mod mem {
    /// Watchdog timer register (`0x700006..=0x700007`).
    pub const WATCHDOG_REG: u32 = 0x0070_0006;
    /// Main 128 KiB Work RAM base (`0x800000..=0x81FFFF`).
    pub const WORK_RAM_BASE: u32 = 0x0080_0000;
    /// Main Work RAM size in bytes (`128 KiB`).
    pub const WORK_RAM_SIZE: u32 = 0x0002_0000;
    /// Work RAM region reserved by the clean-room BIOS for region and calendar defaults
    /// (`0x81FF00..=0x81FFFF`).
    pub const BIOS_STATE_RAM_BASE: u32 = 0x0081_FF00;
    /// Background tilemap VRAM base (`0x900000..=0x903FFF`, 16 KiB).
    pub const BG_VRAM_BASE: u32 = 0x0090_0000;
    /// Background tilemap VRAM size in bytes (`16 KiB`).
    pub const BG_VRAM_SIZE: u32 = 0x0000_4000;
    /// Text layer tilemap VRAM base (`0x904000..=0x905FFF`, 8 KiB).
    pub const TXT_VRAM_BASE: u32 = 0x0090_4000;
    /// Text layer tilemap VRAM size in bytes (`8 KiB`).
    pub const TXT_VRAM_SIZE: u32 = 0x0000_2000;
    /// Row scroll VRAM base (`0x907000..=0x9077FF`, 2 KiB).
    pub const ROWSCROLL_BASE: u32 = 0x0090_7000;
    /// Row scroll VRAM size in bytes (`2 KiB`).
    pub const ROWSCROLL_SIZE: u32 = 0x0000_0800;
    /// Palette RAM base (`0xA00000..=0xA011FF`, 4608 bytes = 2304 RGB555 entries).
    pub const PALETTE_BASE: u32 = 0x00A0_0000;
    /// Palette RAM size in bytes (`4608` bytes).
    pub const PALETTE_SIZE: u32 = 0x0000_1200;
    /// Video register block base (`0xB00000..=0xB0001F`).
    pub const VIDEO_REGS_BASE: u32 = 0x00B0_0000;
    /// Video control register (`0xB0E000`).
    pub const VIDEO_CTRL_REG: u32 = 0x00B0_E000;
    /// Sound latch 1 (`68k -> Z80`, `0xC00002`).
    pub const SOUND_LATCH_1: u32 = 0x00C0_0002;
    /// Sound latch 2 (`Z80 -> 68k`, `0xC00004`).
    pub const SOUND_LATCH_2: u32 = 0x00C0_0004;
    /// V3021 calendar / RTC register (`0xC00006`).
    pub const CALENDAR_REG: u32 = 0x00C0_0006;
    /// Z80 sound CPU reset / control register (`0xC00008`).
    pub const Z80_CTRL_REG: u32 = 0x00C0_0008;
    /// Sound latch 3 (`0xC0000C`).
    pub const SOUND_LATCH_3: u32 = 0x00C0_000C;
}

/// ASCII magic signature placed at [`BIOS_META_ADDR`] (`0x000400`).
pub const BIOS_MAGIC: &[u8; 16] = b"EMUFORGE PGM HLE";

/// IGS PGM motherboard region / language identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PgmRegion {
    /// Taiwan (`0x01`).
    Taiwan = 0x01,
    /// China (`0x02`).
    China = 0x02,
    /// Japan (`0x03`).
    Japan = 0x03,
    /// Korea (`0x04`).
    Korea = 0x04,
    /// Hong Kong (`0x05`).
    HongKong = 0x05,
    /// World / Export (`0x06`, default).
    #[default]
    World = 0x06,
    /// USA (`0x07`).
    Usa = 0x07,
    /// Europe (`0x08`).
    Europe = 0x08,
}

impl PgmRegion {
    /// Returns the numeric PGM region code byte.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Decodes a region code byte back into a [`PgmRegion`].
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0x01 => Some(Self::Taiwan),
            0x02 => Some(Self::China),
            0x03 => Some(Self::Japan),
            0x04 => Some(Self::Korea),
            0x05 => Some(Self::HongKong),
            0x06 => Some(Self::World),
            0x07 => Some(Self::Usa),
            0x08 => Some(Self::Europe),
            _ => None,
        }
    }
}

/// Default calendar / RTC snapshot written during PGM BIOS initialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgmCalendar {
    /// Two-digit year (`0..=99`, e.g., `99` for 1999 or `00` for 2000).
    pub year: u8,
    /// Month (`1..=12`).
    pub month: u8,
    /// Day of month (`1..=31`).
    pub day: u8,
    /// Day of week (`0..=6`, Sunday = 0).
    pub weekday: u8,
    /// Hour (`0..=23`).
    pub hour: u8,
    /// Minute (`0..=59`).
    pub minute: u8,
    /// Second (`0..=59`).
    pub second: u8,
}

impl Default for PgmCalendar {
    fn default() -> Self {
        Self { year: 0, month: 1, day: 1, weekday: 6, hour: 12, minute: 0, second: 0 }
    }
}

impl PgmCalendar {
    /// Encodes a two-digit decimal number (`0..=99`) as packed BCD.
    #[must_use]
    pub const fn to_bcd(val: u8) -> u8 {
        let clamped = if val > 99 { 99 } else { val };
        ((clamped / 10) << 4) | (clamped % 10)
    }

    /// Returns the 7-byte BCD calendar payload `[year, month, day, weekday, hour, minute, second]`.
    #[must_use]
    pub const fn to_bcd_bytes(self) -> [u8; 7] {
        [
            Self::to_bcd(self.year),
            Self::to_bcd(self.month),
            Self::to_bcd(self.day),
            Self::to_bcd(self.weekday % 7),
            Self::to_bcd(self.hour % 24),
            Self::to_bcd(self.minute % 60),
            Self::to_bcd(self.second % 60),
        ]
    }
}

/// Configuration parameters for building the clean-room IGS PGM BIOS ROM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgmBiosConfig {
    /// Motherboard region code.
    pub region: PgmRegion,
    /// Default calendar/RTC values populated into BIOS Work RAM.
    pub calendar: PgmCalendar,
    /// Whether the BIOS writes default video-enable bits to [`mem::VIDEO_CTRL_REG`].
    pub enable_video: bool,
}

impl Default for PgmBiosConfig {
    fn default() -> Self {
        Self { region: PgmRegion::World, calendar: PgmCalendar::default(), enable_video: true }
    }
}

impl Stateful for PgmBiosConfig {
    /// Section `PGMB`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"PGMB", 1, |io, _| {
            let mut region_code = self.region.code();
            region_code.state(io);
            if io.loading() {
                match PgmRegion::from_code(region_code) {
                    Some(r) => self.region = r,
                    None => io.fail("PGM BIOS region code invalid"),
                }
            }
            self.calendar.year.state(io);
            self.calendar.month.state(io);
            self.calendar.day.state(io);
            self.calendar.weekday.state(io);
            self.calendar.hour.state(io);
            self.calendar.minute.state(io);
            self.calendar.second.state(io);
            self.enable_video.state(io);

            if io.loading() {
                let c = self.calendar;
                let sane = c.year <= 99
                    && (1..=12).contains(&c.month)
                    && (1..=31).contains(&c.day)
                    && c.weekday <= 6
                    && c.hour <= 23
                    && c.minute <= 59
                    && c.second <= 59;
                if !sane {
                    io.fail("PGM BIOS calendar fields out of range");
                }
            }
        });
    }
}

/// Static names for exception/IRQ trampoline labels (vectors `2..=63`).
const VEC_LABELS: [&str; 64] = [
    "vec_00", "vec_01", "vec_02", "vec_03", "vec_04", "vec_05", "vec_06", "vec_07", "vec_08",
    "vec_09", "vec_10", "vec_11", "vec_12", "vec_13", "vec_14", "vec_15", "vec_16", "vec_17",
    "vec_18", "vec_19", "vec_20", "vec_21", "vec_22", "vec_23", "vec_24", "vec_25", "vec_26",
    "vec_27", "vec_28", "vec_29", "vec_30", "vec_31", "vec_32", "vec_33", "vec_34", "vec_35",
    "vec_36", "vec_37", "vec_38", "vec_39", "vec_40", "vec_41", "vec_42", "vec_43", "vec_44",
    "vec_45", "vec_46", "vec_47", "vec_48", "vec_49", "vec_50", "vec_51", "vec_52", "vec_53",
    "vec_54", "vec_55", "vec_56", "vec_57", "vec_58", "vec_59", "vec_60", "vec_61", "vec_62",
    "vec_63",
];

/// Static fallback labels for exception/IRQ trampolines (vectors `2..=63`).
const VEC_FALLBACK_LABELS: [&str; 64] = [
    "fb_00", "fb_01", "fb_02", "fb_03", "fb_04", "fb_05", "fb_06", "fb_07", "fb_08", "fb_09",
    "fb_10", "fb_11", "fb_12", "fb_13", "fb_14", "fb_15", "fb_16", "fb_17", "fb_18", "fb_19",
    "fb_20", "fb_21", "fb_22", "fb_23", "fb_24", "fb_25", "fb_26", "fb_27", "fb_28", "fb_29",
    "fb_30", "fb_31", "fb_32", "fb_33", "fb_34", "fb_35", "fb_36", "fb_37", "fb_38", "fb_39",
    "fb_40", "fb_41", "fb_42", "fb_43", "fb_44", "fb_45", "fb_46", "fb_47", "fb_48", "fb_49",
    "fb_50", "fb_51", "fb_52", "fb_53", "fb_54", "fb_55", "fb_56", "fb_57", "fb_58", "fb_59",
    "fb_60", "fb_61", "fb_62", "fb_63",
];

/// Emits a zero-fill loop clearing `size_bytes` (must be a non-zero multiple of 4) starting at
/// `base_addr`, using `A0` and `D0`.
fn emit_clear_region(a: &mut Asm68k, base_addr: u32, size_bytes: u32, loop_label: &'static str) {
    debug_assert!(size_bytes > 0 && size_bytes.is_multiple_of(4));
    let longs = size_bytes / 4;
    a.lea_abs(base_addr, 0);
    a.move_l_imm_d(longs, 0);
    a.label(loop_label);
    a.clr_l_post(0);
    a.subq_l_1_d(0);
    a.bne(loop_label);
}

/// Builds a 128 KiB clean-room IGS PGM 68000 BIOS ROM image using [`PgmBiosConfig::default()`].
#[must_use]
pub fn build_default_pgm_bios() -> Vec<u8> {
    build_pgm_bios(&PgmBiosConfig::default())
}

/// Builds a 128 KiB clean-room IGS PGM 68000 BIOS ROM image for the given `config`.
///
/// The resulting ROM is 100% deterministic and contains:
/// - `0x000000..=0x0000FF`: 68000 exception vectors `0..=63` (initial SSP, reset PC, and
///   trampolines forwarding exceptions, autovectored IRQs, and TRAPs to `0x100000 + vec * 4`);
/// - `0x000100..=0x0003FF`: Remaining user vectors `64..=255` pointing to safe `RTE`;
/// - `0x000400..=0x00041F`: Deterministic BIOS metadata header (magic, version, region, BCD date);
/// - `0x000500+`: Cold-boot initialization sequence and exception trampolines.
#[must_use]
pub fn build_pgm_bios(config: &PgmBiosConfig) -> Vec<u8> {
    let mut a = Asm68k::new(BIOS_BASE, PGM_BIOS_SIZE);

    // -------------------------------------------------------------------------
    // 0x000000..=0x0003FF: 68000 Exception Vector Table (256 vectors)
    // -------------------------------------------------------------------------
    a.long(DEFAULT_SSP); // Vector 0: Initial Supervisor Stack Pointer
    a.vec_label("entry_reset"); // Vector 1: Initial Program Counter (cold boot)
    for label in &VEC_LABELS[2..64] {
        a.vec_label(label);
    }
    for _ in 64..256 {
        a.vec_label("exc_rte");
    }

    // -------------------------------------------------------------------------
    // 0x000400..=0x00041F: Clean-room BIOS Metadata Header
    // -------------------------------------------------------------------------
    a.pad_to(BIOS_META_ADDR, 0xFF);
    a.bytes(BIOS_MAGIC); // 0x0400..0x040F: "EMUFORGE PGM HLE"
    a.word(0x0001); // 0x0410..0x0411: Header version 1
    a.byte(config.region.code()); // 0x0412: Region code
    a.byte(if config.enable_video { 0x01 } else { 0x00 }); // 0x0413: Video init flag
    let bcd = config.calendar.to_bcd_bytes();
    a.bytes(&bcd); // 0x0414..0x041A: Default BCD calendar
    a.byte(0x00); // 0x041B: Reserved alignment byte
    a.long(CART_BASE); // 0x041C..0x041F: Cartridge base address

    // -------------------------------------------------------------------------
    // 0x000500+: Cold-Boot Initialization & Cartridge Boot
    // -------------------------------------------------------------------------
    a.pad_to(0x0000_0500, 0xFF);

    a.label("exc_rte");
    a.rte();

    a.label("entry_reset");
    // 1. Supervisor mode, mask all interrupts during hardware bring-up.
    a.move_imm_sr(0x2700);
    // 2. Kick watchdog timer.
    a.clr_w_abs(mem::WATCHDOG_REG);

    // 3. Clear 128 KiB Main Work RAM (0x800000..=0x81FFFF).
    emit_clear_region(&mut a, mem::WORK_RAM_BASE, mem::WORK_RAM_SIZE, "clr_wram");
    a.clr_w_abs(mem::WATCHDOG_REG);

    // 4. Clear Video RAM (BG tilemap, Text tilemap, Row scroll).
    emit_clear_region(&mut a, mem::BG_VRAM_BASE, mem::BG_VRAM_SIZE, "clr_bg_vram");
    emit_clear_region(&mut a, mem::TXT_VRAM_BASE, mem::TXT_VRAM_SIZE, "clr_txt_vram");
    emit_clear_region(&mut a, mem::ROWSCROLL_BASE, mem::ROWSCROLL_SIZE, "clr_rowscroll");

    // 5. Clear Palette RAM (0xA00000..=0xA011FF).
    emit_clear_region(&mut a, mem::PALETTE_BASE, mem::PALETTE_SIZE, "clr_palette");

    // 6. Initialize Video scroll/layer registers (0xB00000..=0xB0001F) and Video Control.
    emit_clear_region(&mut a, mem::VIDEO_REGS_BASE, 0x20, "clr_vidregs");
    if config.enable_video {
        // Default display enable (BG + Text + Sprites active, normal priority).
        a.move_w_imm_abs(0x0000, mem::VIDEO_CTRL_REG);
    }

    // 7. Initialize sound latches and release Z80 sound CPU reset.
    a.move_w_imm_abs(0x0000, mem::SOUND_LATCH_1);
    a.move_w_imm_abs(0x0000, mem::SOUND_LATCH_2);
    a.move_w_imm_abs(0x0000, mem::SOUND_LATCH_3);
    a.move_w_imm_abs(0x0001, mem::Z80_CTRL_REG);

    // 8. Populate BIOS default region & BCD calendar snapshot into Work RAM (0x81FF00+).
    a.move_b_imm_abs(config.region.code(), mem::BIOS_STATE_RAM_BASE);
    a.move_b_imm_abs(0x00, mem::BIOS_STATE_RAM_BASE + 1); // Test switch off
    for (idx, &byte) in bcd.iter().enumerate() {
        a.move_b_imm_abs(byte, mem::BIOS_STATE_RAM_BASE + 2 + idx as u32);
    }

    // 9. Kick watchdog once more before handoff to cartridge.
    a.clr_w_abs(mem::WATCHDOG_REG);

    // 10. Validate cartridge entry PC at 0x100004 (must be even and >= CART_BASE and != 0xFFFFFFFF).
    a.movea_l_abs(CART_BASE + 4, 0); // A0 = cartridge entry PC
    a.move_l_a_to_d(0, 0); // D0 = cartridge entry PC
    a.cmpi_l_d(CART_BASE, 0);
    a.blo("no_cart_idle");
    a.cmpi_l_d(0x00FF_FFFE, 0);
    a.bhi("no_cart_idle");
    a.btst_imm_d(0, 0); // Odd PC is invalid on 68000
    a.bne("no_cart_idle");

    // 11. Load cartridge initial SSP from 0x100000 if it lies cleanly in Work RAM
    //     (0x800004..=0x820000, even); otherwise retain DEFAULT_SSP.
    a.movea_l_abs(CART_BASE, 1); // A1 = candidate cartridge SSP
    a.move_l_a_to_d(1, 1); // D1 = candidate SSP
    a.cmpi_l_d(mem::WORK_RAM_BASE + 4, 1);
    a.blo("keep_default_ssp");
    a.cmpi_l_d(mem::WORK_RAM_BASE + mem::WORK_RAM_SIZE, 1);
    a.bhi("keep_default_ssp");
    a.btst_imm_d(0, 1);
    a.bne("keep_default_ssp");
    a.movea_l_d_to_a(1, 7); // SP = cartridge SSP

    a.label("keep_default_ssp");
    // Clear general-purpose data registers D0..D7 before handing off to cartridge.
    for dn in 0..8 {
        a.moveq(0, dn);
    }
    a.jmp_ind(0); // JMP (A0) -> enter cartridge program!

    // Safe idle loop when no valid cartridge header is present.
    a.label("no_cart_idle");
    a.clr_w_abs(mem::WATCHDOG_REG);
    a.stop(0x2000);
    a.bra("no_cart_idle");

    // -------------------------------------------------------------------------
    // Register-Preserving Exception & IRQ Trampolines (Vectors 2..=63)
    // -------------------------------------------------------------------------
    // Each trampoline reads the cartridge vector at (CART_BASE + vec * 4). If it
    // points to a valid non-zero address (< 0x00FFFFFF), control transfers to the
    // cartridge handler with all registers (D0-D7, A0-A7) and the 68000 exception
    // stack frame completely intact. Otherwise, falls back safely to RTE.
    for vec in 2usize..64 {
        let cart_vec_addr = CART_BASE + (vec as u32) * 4;
        a.label(VEC_LABELS[vec]);
        a.subq_l_a(4, 7); // Reserve 4-byte return target slot on stack
        a.push_a(0); // Save A0
        a.movea_l_abs(cart_vec_addr, 0);
        a.cmpa_l_imm(0x0000_0000, 0);
        a.beq(VEC_FALLBACK_LABELS[vec]);
        a.cmpa_l_imm(0x00FF_FFFF, 0);
        a.bhi(VEC_FALLBACK_LABELS[vec]);
        a.move_l_a_disp_sp(0, 4); // Place cartridge handler PC in reserved slot
        a.pop_a(0); // Restore A0
        a.rts(); // Jump to cartridge handler with intact exc frame

        a.label(VEC_FALLBACK_LABELS[vec]);
        a.pop_a(0);
        a.addq_l_a(4, 7);
        a.rte();
    }

    a.finish(PGM_BIOS_SIZE, 0xFF)
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_m68000::{Bus, Cpu};

    /// Minimal PGM 68000 test bus mounting our clean-room BIOS, a synthetic cartridge ROM,
    /// Work RAM, VRAM, Palette RAM, and I/O register latches.
    struct TestPgmBus {
        bios: Vec<u8>,
        cart: Vec<u8>,
        wram: Vec<u8>,
        bg_vram: Vec<u8>,
        txt_vram: Vec<u8>,
        rowscroll: Vec<u8>,
        palette: Vec<u8>,
        vid_regs: Vec<u8>,
        vid_ctrl: u16,
        watchdog_kicks: u32,
        z80_ctrl: u16,
        sound_latches: [u16; 3],
        ipl: u8,
    }

    impl TestPgmBus {
        fn new(bios: Vec<u8>, cart: Vec<u8>) -> Self {
            Self {
                bios,
                cart,
                // Pre-fill all RAM/VRAM with non-zero garbage to verify BIOS clears them.
                wram: vec![0xA5; mem::WORK_RAM_SIZE as usize],
                bg_vram: vec![0x5A; mem::BG_VRAM_SIZE as usize],
                txt_vram: vec![0x3C; mem::TXT_VRAM_SIZE as usize],
                rowscroll: vec![0xC3; mem::ROWSCROLL_SIZE as usize],
                palette: vec![0x7E; mem::PALETTE_SIZE as usize],
                vid_regs: vec![0xEE; 0x20],
                vid_ctrl: 0xFFFF,
                watchdog_kicks: 0,
                z80_ctrl: 0,
                sound_latches: [0x1111, 0x2222, 0x3333],
                ipl: 0,
            }
        }
    }

    impl Bus for TestPgmBus {
        fn read_byte(&mut self, addr: u32, _at: u64) -> u8 {
            let a = addr & 0x00FF_FFFF;
            match a {
                0x0000_0000..=0x0001_FFFF => self.bios[a as usize],
                0x0010_0000..=0x005F_FFFF => {
                    let off = (a - CART_BASE) as usize;
                    if off < self.cart.len() { self.cart[off] } else { 0xFF }
                }
                0x0080_0000..=0x0081_FFFF => self.wram[(a - mem::WORK_RAM_BASE) as usize],
                0x0090_0000..=0x0090_3FFF => self.bg_vram[(a - mem::BG_VRAM_BASE) as usize],
                0x0090_4000..=0x0090_5FFF => self.txt_vram[(a - mem::TXT_VRAM_BASE) as usize],
                0x0090_7000..=0x0090_77FF => self.rowscroll[(a - mem::ROWSCROLL_BASE) as usize],
                0x00A0_0000..=0x00A0_11FF => self.palette[(a - mem::PALETTE_BASE) as usize],
                0x00B0_0000..=0x00B0_001F => self.vid_regs[(a - mem::VIDEO_REGS_BASE) as usize],
                _ => 0xFF,
            }
        }

        fn write_byte(&mut self, addr: u32, val: u8, _at: u64) {
            let a = addr & 0x00FF_FFFF;
            match a {
                0x0070_0006..=0x0070_0007 => {
                    if a == 0x0070_0006 {
                        self.watchdog_kicks += 1;
                    }
                }
                0x0080_0000..=0x0081_FFFF => self.wram[(a - mem::WORK_RAM_BASE) as usize] = val,
                0x0090_0000..=0x0090_3FFF => self.bg_vram[(a - mem::BG_VRAM_BASE) as usize] = val,
                0x0090_4000..=0x0090_5FFF => self.txt_vram[(a - mem::TXT_VRAM_BASE) as usize] = val,
                0x0090_7000..=0x0090_77FF => {
                    self.rowscroll[(a - mem::ROWSCROLL_BASE) as usize] = val;
                }
                0x00A0_0000..=0x00A0_11FF => self.palette[(a - mem::PALETTE_BASE) as usize] = val,
                0x00B0_0000..=0x00B0_001F => {
                    self.vid_regs[(a - mem::VIDEO_REGS_BASE) as usize] = val
                }
                0x00B0_E000 => self.vid_ctrl = (self.vid_ctrl & 0x00FF) | (u16::from(val) << 8),
                0x00B0_E001 => self.vid_ctrl = (self.vid_ctrl & 0xFF00) | u16::from(val),
                0x00C0_0002 => {
                    self.sound_latches[0] = (self.sound_latches[0] & 0x00FF) | (u16::from(val) << 8)
                }
                0x00C0_0003 => {
                    self.sound_latches[0] = (self.sound_latches[0] & 0xFF00) | u16::from(val)
                }
                0x00C0_0004 => {
                    self.sound_latches[1] = (self.sound_latches[1] & 0x00FF) | (u16::from(val) << 8)
                }
                0x00C0_0005 => {
                    self.sound_latches[1] = (self.sound_latches[1] & 0xFF00) | u16::from(val)
                }
                0x00C0_0008 => self.z80_ctrl = (self.z80_ctrl & 0x00FF) | (u16::from(val) << 8),
                0x00C0_0009 => self.z80_ctrl = (self.z80_ctrl & 0xFF00) | u16::from(val),
                0x00C0_000C => {
                    self.sound_latches[2] = (self.sound_latches[2] & 0x00FF) | (u16::from(val) << 8)
                }
                0x00C0_000D => {
                    self.sound_latches[2] = (self.sound_latches[2] & 0xFF00) | u16::from(val)
                }
                _ => {}
            }
        }

        fn read_word(&mut self, addr: u32, at: u64) -> u16 {
            let hi = self.read_byte(addr, at);
            let lo = self.read_byte(addr.wrapping_add(1), at);
            u16::from_be_bytes([hi, lo])
        }

        fn write_word(&mut self, addr: u32, val: u16, at: u64) {
            let [hi, lo] = val.to_be_bytes();
            self.write_byte(addr, hi, at);
            self.write_byte(addr.wrapping_add(1), lo, at);
        }

        fn ipl(&mut self, _at: u64) -> u8 {
            self.ipl
        }
    }

    fn read_be32(buf: &[u8], off: usize) -> u32 {
        u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }

    fn write_be32(buf: &mut [u8], off: usize, val: u32) {
        buf[off..off + 4].copy_from_slice(&val.to_be_bytes());
    }

    fn write_be16(buf: &mut [u8], off: usize, val: u16) {
        buf[off..off + 2].copy_from_slice(&val.to_be_bytes());
    }

    #[test]
    fn bios_has_valid_size_vectors_and_metadata() {
        let cfg = PgmBiosConfig {
            region: PgmRegion::Japan,
            calendar: PgmCalendar {
                year: 2,
                month: 11,
                day: 25,
                weekday: 1,
                hour: 18,
                minute: 30,
                second: 45,
            },
            enable_video: true,
        };
        let rom = build_pgm_bios(&cfg);
        assert_eq!(rom.len(), PGM_BIOS_SIZE);

        // Vector 0 = DEFAULT_SSP, Vector 1 = valid even reset PC in BIOS ROM.
        assert_eq!(read_be32(&rom, 0), DEFAULT_SSP);
        let reset_pc = read_be32(&rom, 4);
        assert!(
            reset_pc >= 0x0500 && reset_pc < PGM_BIOS_SIZE as u32 && reset_pc.is_multiple_of(2)
        );

        // All 256 vectors point to valid even addresses inside the BIOS ROM.
        for vec in 1..256 {
            let addr = read_be32(&rom, vec * 4);
            assert!(
                addr >= 0x0500 && addr < PGM_BIOS_SIZE as u32 && addr.is_multiple_of(2),
                "vector {vec} invalid: {addr:#08X}"
            );
        }

        // Metadata header at 0x0400.
        let meta = BIOS_META_ADDR as usize;
        assert_eq!(&rom[meta..meta + 16], BIOS_MAGIC);
        assert_eq!(rom[meta + 18], PgmRegion::Japan.code());
        assert_eq!(&rom[meta + 20..meta + 27], &[0x02, 0x11, 0x25, 0x01, 0x18, 0x30, 0x45]);
    }

    #[test]
    fn bios_generation_is_deterministic() {
        let cfg = PgmBiosConfig::default();
        let a = build_pgm_bios(&cfg);
        let b = build_pgm_bios(&cfg);
        assert_eq!(a, b);

        let jp = build_pgm_bios(&PgmBiosConfig { region: PgmRegion::Japan, ..cfg });
        assert_ne!(a, jp);
    }

    #[test]
    fn bios_executes_on_m68000_clears_hardware_and_boots_cartridge() {
        let cfg = PgmBiosConfig {
            region: PgmRegion::Taiwan,
            calendar: PgmCalendar {
                year: 99,
                month: 12,
                day: 31,
                weekday: 5,
                hour: 23,
                minute: 59,
                second: 58,
            },
            enable_video: true,
        };
        let bios = build_pgm_bios(&cfg);

        // Build a synthetic PGM cartridge at 0x100000:
        // - 0x100000: Cart SSP = 0x0081_F000
        // - 0x100004: Cart Entry PC = 0x0010_0200
        // - 0x100078: Level 6 (VBlank) Autovector (vec 30) = 0x0010_0300
        let mut cart = vec![0u8; 0x1000];
        let cart_ssp = 0x0081_F000u32;
        let cart_entry = CART_BASE + 0x0200;
        let cart_vblank = CART_BASE + 0x0300;
        write_be32(&mut cart, 0x0000, cart_ssp);
        write_be32(&mut cart, 0x0004, cart_entry);
        write_be32(&mut cart, 30 * 4, cart_vblank);

        // Cart entry code at 0x100200:
        //   MOVE.L #$12345678, D3       (263C 1234 5678)
        //   MOVE.W #$CAFE, ($800100).L  (33FC CAFE 0080 0100)
        //   MOVE #$2000, SR             (46FC 2000)  ; enable interrupts
        //   STOP #$2000                 (4E72 2000)  ; wait for VBlank IRQ
        //   MOVE.L D3, ($800104).L      (23C3 0080 0104) ; verify D3 preserved across IRQ!
        //   STOP #$2700                 (4E72 2700)  ; halt cleanly
        let mut p = 0x0200;
        write_be16(&mut cart, p, 0x263C);
        write_be32(&mut cart, p + 2, 0x1234_5678);
        p += 6;
        write_be16(&mut cart, p, 0x33FC);
        write_be16(&mut cart, p + 2, 0xCAFE);
        write_be32(&mut cart, p + 4, 0x0080_0100);
        p += 8;
        write_be16(&mut cart, p, 0x46FC);
        write_be16(&mut cart, p + 2, 0x2000);
        p += 4;
        write_be16(&mut cart, p, 0x4E72);
        write_be16(&mut cart, p + 2, 0x2000);
        p += 4;
        write_be16(&mut cart, p, 0x23C3);
        write_be32(&mut cart, p + 2, 0x0080_0104);
        p += 6;
        write_be16(&mut cart, p, 0x4E72);
        write_be16(&mut cart, p + 2, 0x2700);

        // Cart VBlank handler at 0x100300:
        //   MOVE.W #$BEEF, ($800108).L  (33FC BEEF 0080 0108)
        //   RTE                         (4E73)
        write_be16(&mut cart, 0x0300, 0x33FC);
        write_be16(&mut cart, 0x0302, 0xBEEF);
        write_be32(&mut cart, 0x0304, 0x0080_0108);
        write_be16(&mut cart, 0x0308, 0x4E73);

        let mut bus = TestPgmBus::new(bios, cart);
        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);

        // Run enough cycles for full 128 KiB RAM + VRAM + Palette clear + cart entry (~1.5M cycles).
        cpu.run(&mut bus, 2_000_000);

        // Verify cartridge ran and stopped waiting for VBlank with its own SSP.
        assert_eq!(cpu.a(7), cart_ssp, "cartridge SSP was not loaded");
        assert_eq!(
            u16::from_be_bytes([bus.wram[0x0100], bus.wram[0x0101]]),
            0xCAFE,
            "cartridge entry did not execute"
        );

        // Verify BIOS cleared VRAM, Palette, Video regs, Sound latches, and set Z80 + Watchdog.
        assert!(bus.bg_vram.iter().all(|&b| b == 0), "BG VRAM not cleared");
        assert!(bus.txt_vram.iter().all(|&b| b == 0), "Text VRAM not cleared");
        assert!(bus.rowscroll.iter().all(|&b| b == 0), "Row scroll not cleared");
        assert!(bus.palette.iter().all(|&b| b == 0), "Palette RAM not cleared");
        assert!(bus.vid_regs.iter().all(|&b| b == 0), "Video regs not cleared");
        assert_eq!(bus.vid_ctrl, 0x0000);
        assert_eq!(bus.z80_ctrl, 0x0001);
        assert_eq!(bus.sound_latches, [0, 0, 0]);
        assert!(bus.watchdog_kicks >= 3);

        // Verify BIOS wrote region & BCD calendar defaults into 0x81FF00+.
        let state_off = (mem::BIOS_STATE_RAM_BASE - mem::WORK_RAM_BASE) as usize;
        assert_eq!(bus.wram[state_off], PgmRegion::Taiwan.code());
        assert_eq!(
            &bus.wram[state_off + 2..state_off + 9],
            &[0x99, 0x12, 0x31, 0x05, 0x23, 0x59, 0x58]
        );

        // Trigger Level 6 VBlank IRQ and confirm BIOS trampoline routes to cart_vblank and returns.
        bus.ipl = 6;
        cpu.invalidate_irq_cache();
        cpu.step(&mut bus); // Take Level 6 interrupt
        bus.ipl = 0;
        cpu.invalidate_irq_cache();
        let target = cpu.cycles() + 5_000;
        cpu.run(&mut bus, target);

        assert_eq!(
            u16::from_be_bytes([bus.wram[0x0108], bus.wram[0x0109]]),
            0xBEEF,
            "cartridge VBlank handler was not invoked through BIOS trampoline"
        );
        assert_eq!(
            read_be32(&bus.wram, 0x0104),
            0x1234_5678,
            "register D3 was not preserved across BIOS IRQ trampoline"
        );
    }

    #[test]
    fn bios_idles_safely_with_no_cartridge() {
        let bios = build_default_pgm_bios();
        let mut bus = TestPgmBus::new(bios, Vec::new()); // Empty cart slot reads 0xFF
        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.run(&mut bus, 2_000_000);

        // CPU should remain inside BIOS ROM without faulting and hardware should be cleared.
        assert!(cpu.pc < PGM_BIOS_SIZE as u32);
        assert!(bus.bg_vram.iter().all(|&b| b == 0));
        assert!(bus.palette.iter().all(|&b| b == 0));
    }

    #[test]
    fn config_savestate_roundtrip() {
        let mut orig = PgmBiosConfig {
            region: PgmRegion::HongKong,
            calendar: PgmCalendar {
                year: 5,
                month: 7,
                day: 19,
                weekday: 2,
                hour: 9,
                minute: 42,
                second: 11,
            },
            enable_video: false,
        };
        let mut save_io = StateIo::save();
        orig.state(&mut save_io);
        let bytes = save_io.into_bytes();

        let mut loaded = PgmBiosConfig::default();
        let mut load_io = StateIo::load(bytes);
        loaded.state(&mut load_io);
        assert!(load_io.failed().is_none());
        assert_eq!(orig, loaded);
    }
}
