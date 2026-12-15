//! Open-source built-in Neo Geo CD / CDZ 68000 System BIOS replacement.
//!
//! Assembled from readable Rust calls (`asm68k.rs`), resting on the public
//! NeoGeo Development Wiki (`wiki.neogeodev.org`) documentation of the Neo Geo
//! CD `$C00400–$C00582` jump table, swapped IRQ priorities (IPL 1 = CD decoder,
//! IPL 2 = VBlank, IPL 3 = CD drive), and `BIOSF_*` CD system calls. No bytes
//! from SNK's CD BIOS are used.
//!
//! For high-level CD file loading (`IPL.TXT` boot, `BIOSF_LOADFILE`,
//! `BIOSF_LOADFILEX`, `BIOSF_CDDACMD`, `BIOSF_UPLOAD`), our built-in CD BIOS
//! invokes dedicated supervisor `TRAP #15` calls handled by the core's CD
//! BIOS service layer *only* when the built-in CD BIOS is active (never when a
//! developer's own CD BIOS dump is loaded via `firmware` mode).

use crate::asm68k::Asm68k;

/// Size of the Neo Geo CD 68000 System ROM (512 KiB mapped at `$C00000..$C7FFFF`).
pub const CD_BIOS_SIZE: usize = 0x80000;

/// Built-in CD BIOS service codes passed in `D7` before `TRAP #15` at `$C00600+`.
pub mod cd_svc {
    /// Boot disc: parse `IPL.TXT` from ISO-9660 root, load files into DRAM, and
    /// return entry address in `A0`.
    pub const BOOT_IPL: u16 = 0x0001;
    /// `BIOSF_LOADFILE` ($C00552): load file list pointed to by `A0` with loading screen.
    pub const LOAD_FILE: u16 = 0x0002;
    /// `BIOSF_LOADFILEX` ($C00564): load file list pointed to by `A0` silently.
    pub const LOAD_FILE_X: u16 = 0x0003;
    /// `BIOSF_CDDACMD` ($C0056A): execute CDDA command word in `D0`.
    pub const CDDA_CMD: u16 = 0x0004;
    /// `BIOSF_UPLOAD` ($C00546): upload data to DRAM zone.
    pub const UPLOAD: u16 = 0x0005;
    /// `BIOSF_VIDEOEN` ($C00570): update Neo Geo CD video layer enables.
    pub const VIDEO_EN: u16 = 0x0006;
    /// `BIOSF_CD_CHECK` / status poll.
    pub const CD_CHECK: u16 = 0x0007;
    /// `MESS_OUT` ($C004CE): execute `BIOS_MESS_BUFFER` (`$10FF00..BIOS_MESS_POINT`).
    pub const MESS_OUT: u16 = 0x0010;
    /// `READ_CALENDAR` ($C0045C): read live BCD date/time from NEC uPD4990A into `$10FDD2..$10FDD8`.
    pub const READ_CALENDAR: u16 = 0x0011;
    /// `CARD` ($C00468): execute Neo Geo memory card command (`$10FDC4` -> `$10FDC6`).
    pub const CARD_OP: u16 = 0x0012;
    /// Apply configured BIOS soft DIP overrides (difficulty, blood/violence) to `$10FD8A..$10FD93`.
    pub const APPLY_SOFT_DIPS: u16 = 0x0013;
}

/// Build our 512 KiB Neo Geo CD / CDZ 68000 BIOS image for `region`
/// (`0` = Japan, `1` = USA, `2` = Europe).
pub fn build_cd_bios(region: u8) -> Vec<u8> {
    let mut a = Asm68k::new(0x00C0_0000, CD_BIOS_SIZE);

    // -------------------------------------------------------------------------
    // $C00000..$C000FF: 68000 Vector Table (CD swaps IPL1=CD, IPL2=VBlank)
    // -------------------------------------------------------------------------
    a.long(0x0010_F300); // 0: Initial SSP
    a.vec_label("cd_reset"); // 1: Initial PC
    for _ in 2..25 {
        a.vec_label("cd_rte");
    }
    a.vec_label("jt_sys_int2"); // 25: Level 1 = CD Decoder IRQ (points to JMP stub at $C0043E)
    a.vec_label("jt_sys_int1"); // 26: Level 2 = VBlank IRQ (points to JMP stub at $C00438)
    a.vec_label("jt_cd_irq3"); // 27: Level 3 = CD Drive IRQ (points to JMP stub)
    for _ in 28..64 {
        a.vec_label("cd_rte");
    }

    // -------------------------------------------------------------------------
    // $C00400..$C00588: Standard + Neo Geo CD BIOS Jump Table
    // -------------------------------------------------------------------------
    a.pad_to(0x00C0_0400, 0xFF);
    a.byte(0x00); // $C00400: Home/CD flag (0 = non-MVS)
    a.byte(region.min(2)); // $C00401: Region (0=JP, 1=US, 2=EU)

    a.jmp_label("cd_reset"); // $C00402
    a.jmp_label("cd_rte"); // $C00408
    a.jmp_label("cd_rte"); // $C0040E
    a.jmp_label("cd_rte"); // $C00414
    a.jmp_label("cd_rte"); // $C0041A
    a.jmp_label("cd_rte"); // $C00420
    a.jmp_label("cd_rte"); // $C00426
    a.jmp_label("cd_rte"); // $C0042C
    a.jmp_label("cd_rte"); // $C00432
    a.label("jt_sys_int1");
    a.jmp_label("cd_irq2"); // $C00438: SYSTEM_INT1 (VBlank on CD)
    a.label("jt_sys_int2");
    a.jmp_label("cd_irq1"); // $C0043E: SYSTEM_INT2
    a.jmp_label("cd_sys_return"); // $C00444: SYSTEM_RETURN
    a.jmp_label("cd_sys_io"); // $C0044A: SYSTEM_IO
    a.jmp_label("cd_rts"); // $C00450: CREDIT_CHECK
    a.jmp_label("cd_rts"); // $C00456: CREDIT_DOWN
    a.jmp_label("cd_rts"); // $C0045C: READ_CALENDAR
    a.jmp_label("cd_rts"); // $C00462: SETUP_CALENDAR
    a.jmp_label("cd_card"); // $C00468: CARD
    a.jmp_label("cd_rts"); // $C0046E: CARD_ERROR
    a.jmp_label("cd_rts"); // $C00474: HOW_TO_PLAY
    a.jmp_label("cd_rts"); // $C0047A: CHECKSUM

    a.pad_to(0x00C0_04C2, 0x4E);
    a.jmp_label("cd_fix_clear"); // $C004C2: FIX_CLEAR
    a.jmp_label("cd_lsp_1st"); // $C004C8: LSP_1st
    a.jmp_label("cd_mess_out"); // $C004CE: MESS_OUT
    a.jmp_label("cd_rts"); // $C004D4: CONTROLLER_SETUP

    // Neo Geo CD BIOSF_* entry points ($C00522..$C00582)
    a.pad_to(0x00C0_0522, 0x4E);
    a.jmp_label("cd_rts"); // $C00522: BIOSF_SYSTEM_RETURN / init
    a.jmp_label("cd_rts"); // $C00528
    a.jmp_label("cd_rts"); // $C0052E
    a.jmp_label("cd_rts"); // $C00534
    a.jmp_label("cd_rts"); // $C0053A
    a.jmp_label("cd_rts"); // $C00540
    a.jmp_label("biosf_upload"); // $C00546: BIOSF_UPLOAD
    a.jmp_label("biosf_load_ipl"); // $C0054C: BIOSF_LOAD_IPL
    a.jmp_label("biosf_loadfile"); // $C00552: BIOSF_LOADFILE
    a.jmp_label("cd_rts"); // $C00558
    a.jmp_label("biosf_cdplayer"); // $C0055E: BIOSF_CDPLAYER
    a.jmp_label("biosf_loadfilex"); // $C00564: BIOSF_LOADFILEX
    a.jmp_label("biosf_cddacmd"); // $C0056A: BIOSF_CDDACMD
    a.jmp_label("biosf_videoen"); // $C00570: BIOSF_VIDEOEN
    a.jmp_label("cd_rts"); // $C00576: BIOSF_PUSHCDOP
    a.jmp_label("cd_rts"); // $C0057C: BIOSF_SETCDDMODE
    a.jmp_label("cd_reset"); // $C00582: BIOSF_RESETGAME

    // -------------------------------------------------------------------------
    // $C00600+: Routines
    // -------------------------------------------------------------------------
    a.pad_to(0x00C0_0600, 0x00);

    a.label("cd_rte");
    a.rte();

    a.label("cd_rts");
    a.rts();

    a.label("cd_irq1");
    a.move_w_imm_abs(0x0020, 0x00FF_000E); // Ack CD Decoder IRQ
    a.rte();

    a.label("jt_cd_irq3");
    a.jmp_label("cd_irq3");

    a.label("cd_irq3");
    a.move_w_imm_abs(0x0010, 0x00FF_000E); // Ack CD Drive IRQ
    a.rte();

    a.label("cd_irq2");
    a.push_all();
    a.move_w_imm_abs(0x0004, 0x003C_000C); // Ack VBlank IRQ
    a.addq_b_abs(1, 0x0010_FE8B); // BIOS VBlank frame counter
    a.clr_b_abs(0x0010_FE8C); // Clear BIOS VBlank wait flag
    a.move_b_imm_abs(0x00, 0x0030_0001); // Kick watchdog
    a.move_b_imm_abs(0x01, 0x0010_F6D9); // CDDA / CD drive ready flag
    a.jsr_label("cd_mess_out");
    a.jsr_label("cd_sys_io");
    a.pop_all();
    a.rte();

    // CD Reset: clear work RAM, set BIOS variables, boot IPL.TXT via service trap.
    a.label("cd_reset");
    a.move_imm_sr(0x2700);
    a.move_b_imm_abs(0x00, 0x0030_0001);
    a.move_w_imm_abs(0x0007, 0x003C_000C);
    a.move_w_imm_abs(0x0000, 0x003C_0006);
    a.move_b_imm_abs(0x00, 0x003A_0001); // NOSHADOW
    a.move_b_imm_abs(0x00, 0x003A_001F); // PALBANK0

    // Clear 64 KiB work RAM ($100000..$10FFFF).
    a.lea_abs(0x0010_0000, 0);
    a.move_w_imm_d(0x3FFF, 0);
    a.label("cd_clear_wram");
    a.clr_l_post(0);
    a.dbra(0, "cd_clear_wram");

    a.lea_abs(0x0010_F300, 7);

    // Clear palette RAM and set white/black defaults.
    a.lea_abs(0x0040_0000, 0);
    a.move_w_imm_d(0x07FF, 0);
    a.label("cd_clear_pal");
    a.clr_l_post(0);
    a.dbra(0, "cd_clear_pal");
    a.move_w_imm_abs(0x8000, 0x0040_0000);
    a.move_w_imm_abs(0x8000, 0x0040_1FFE);
    a.move_w_imm_abs(0x0FFF, 0x0040_0002);

    a.jsr_label("cd_fix_clear");
    a.jsr_label("cd_lsp_1st");

    a.move_b_imm_abs(0x00, 0x0010_FD80); // BIOS_SYSTEM_MODE
    a.move_b_imm_abs(0x00, 0x0010_FD82); // Non-MVS
    a.move_b_imm_abs(region.min(2), 0x0010_FD83); // Region
    a.move_b_imm_abs(0x01, 0x0010_FD94); // P1STATUS = normal controller
    a.move_b_imm_abs(0x08, 0x0010_FD99); // P1TIMER = initial auto-repeat timer
    a.move_b_imm_abs(0x01, 0x0010_FD9A); // P2STATUS = normal controller
    a.move_b_imm_abs(0x08, 0x0010_FD9F); // P2TIMER = initial auto-repeat timer
    a.move_b_imm_abs(0x01, 0x0010_F6D9); // CDDA / CD drive ready flag
    a.move_l_imm_abs(0x0010_FF00, 0x0010_FDBE); // BIOS_MESS_POINT = BIOS_MESS_BUFFER
    a.clr_b_abs(0x0010_FDC2); // BIOS_MESS_BUSY = 0

    // Enable video layers and release Z80 via Neo Geo CD registers.
    a.move_b_imm_abs(0x00, 0x00FF_0111); // REG_DISBLSPR = 0 (enable sprites)
    a.move_b_imm_abs(0x00, 0x00FF_0115); // REG_DISBLFIX = 0 (enable fix)
    a.move_b_imm_abs(0x01, 0x00FF_0119); // REG_ENVIDEO  = 1 (enable video)
    a.move_b_imm_abs(0x00, 0x003A_001B); // REG_CRTFIX (use game FIX RAM)
    a.move_b_imm_abs(0x00, 0x003A_0013); // Switch vectors to PRG DRAM ($000000)

    // Invoke built-in CD IPL loader (loads IPL.TXT files into DRAM and populates $000000..).
    a.move_w_imm_d(cd_svc::BOOT_IPL, 7);
    a.trap(15);

    // Copy game soft DIPs ($000116 + region*4) into $10FD84..$10FD93:
    // 6 special bytes raw + 10 standard option bytes shifted right by 4.
    let dip_ptr_addr: u32 = match region.min(2) {
        0 => 0x0000_0116,
        1 => 0x0000_011A,
        _ => 0x0000_011E,
    };
    a.move_l_abs_a(dip_ptr_addr, 0);
    a.addq_l_a(8, 0);
    a.addq_l_a(8, 0);
    a.lea_abs(0x0010_FD84, 1);
    a.move_w_imm_d(5, 0);
    a.label("cd_copy_dip_special");
    a.move_b_post_post(0, 1);
    a.dbra(0, "cd_copy_dip_special");
    a.move_w_imm_d(9, 0);
    a.label("cd_copy_dip_std");
    a.move_b_post_d(0, 1);
    a.lsr_b_imm_d(4, 1);
    a.move_b_d_post(1, 1);
    a.dbra(0, "cd_copy_dip_std");
    a.move_w_imm_d(cd_svc::APPLY_SOFT_DIPS, 7);
    a.trap(15);

    // Start game USER ($000122) with request 0 (Init).
    a.move_b_imm_abs(0x00, 0x0010_FDAE);
    a.move_b_imm_abs(0x00, 0x0010_FDAF);
    a.move_b_imm_abs(0x00, 0x0010_FD80); // BIOS owns VBlank until game sets bit 7
    a.move_w_imm_abs(0x0007, 0x003C_000C);
    a.move_imm_sr(0x2000);
    a.jmp_abs(0x0000_0122);

    // SYSTEM_RETURN on CD
    a.label("cd_sys_return");
    a.move_imm_sr(0x2700);
    a.move_b_imm_abs(0x00, 0x0030_0001);
    a.lea_abs(0x0010_F300, 7);
    a.move_b_imm_abs(0x02, 0x0010_FDAE);
    a.move_b_imm_abs(0x01, 0x0010_FDAF);
    a.move_b_imm_abs(0x80, 0x0010_FD80); // Hand VBlank to game for Demo/Title
    a.move_b_imm_abs(0x01, 0x0010_F6D9); // CDDA / CD drive ready flag
    a.move_l_imm_abs(0x0010_FF00, 0x0010_FDBE); // Restore BIOS_MESS_POINT (Data East titles clear it in USER 0)
    a.clr_b_abs(0x0010_FDC2); // BIOS_MESS_BUSY = 0
    a.move_w_imm_abs(0x0007, 0x003C_000C);
    a.move_imm_sr(0x2700); // Enter USER(2) with IRQs masked; game enables IRQs once ready
    a.jmp_abs(0x0000_0122);

    // SYSTEM_IO on CD (polls P1/P2 controllers with auto-repeat & Start/Select).
    a.label("cd_sys_io");
    a.push_regs(0xE000); // Save D0-D2
    a.move_b_imm_abs(0x01, 0x0010_F6D9); // Keep CDDA / CD drive ready flag asserted
    // Player 1 ($300000 -> $10FD95..$10FD99)
    a.move_b_abs_d(0x0030_0000, 0);
    a.not_b_d(0);
    a.move_b_abs_d(0x0010_FD96, 1);
    a.move_b_d_abs(1, 0x0010_FD95);
    a.move_b_d_abs(0, 0x0010_FD96);
    a.move_b_d_d(1, 2);
    a.not_b_d(2);
    a.and_b_d_d(0, 2);
    a.move_b_d_abs(2, 0x0010_FD97);
    a.cmp_b_d_d(1, 0);
    a.beq("cd_io_p1_same");
    a.move_b_d_abs(2, 0x0010_FD98);
    a.move_b_imm_abs(0x10, 0x0010_FD99);
    a.bra("cd_io_p2");
    a.label("cd_io_p1_same");
    a.subq_b_abs(1, 0x0010_FD99);
    a.beq("cd_io_p1_fire");
    a.clr_b_abs(0x0010_FD98);
    a.bra("cd_io_p2");
    a.label("cd_io_p1_fire");
    a.move_b_d_abs(0, 0x0010_FD98);
    a.move_b_imm_abs(0x08, 0x0010_FD99);

    // Player 2 ($340000 -> $10FD9B..$10FD9F)
    a.label("cd_io_p2");
    a.move_b_abs_d(0x0034_0000, 0);
    a.not_b_d(0);
    a.move_b_abs_d(0x0010_FD9C, 1);
    a.move_b_d_abs(1, 0x0010_FD9B);
    a.move_b_d_abs(0, 0x0010_FD9C);
    a.move_b_d_d(1, 2);
    a.not_b_d(2);
    a.and_b_d_d(0, 2);
    a.move_b_d_abs(2, 0x0010_FD9D);
    a.cmp_b_d_d(1, 0);
    a.beq("cd_io_p2_same");
    a.move_b_d_abs(2, 0x0010_FD9E);
    a.move_b_imm_abs(0x10, 0x0010_FD9F);
    a.bra("cd_io_status_b");
    a.label("cd_io_p2_same");
    a.subq_b_abs(1, 0x0010_FD9F);
    a.beq("cd_io_p2_fire");
    a.clr_b_abs(0x0010_FD9E);
    a.bra("cd_io_status_b");
    a.label("cd_io_p2_fire");
    a.move_b_d_abs(0, 0x0010_FD9E);
    a.move_b_imm_abs(0x08, 0x0010_FD9F);

    a.label("cd_io_status_b");
    a.move_b_abs_d(0x0038_0000, 0);
    a.not_b_d(0);
    a.andi_b_d(0x0F, 0);
    a.move_b_abs_d(0x0010_FDAC, 1);
    a.move_b_d_abs(0, 0x0010_FDAC);
    a.move_b_d_d(1, 2);
    a.not_b_d(2);
    a.and_b_d_d(0, 2);
    a.move_b_d_abs(2, 0x0010_FDAD);

    a.cmpi_b_abs(0x01, 0x0010_FDAF);
    a.bne("cd_io_done");
    a.move_b_abs_d(0x0010_FDAD, 0);
    a.andi_b_d(0x05, 0);
    a.beq("cd_io_done");
    a.moveq(0, 1);
    a.btst_imm_d(0, 0);
    a.beq("cd_io_p2s");
    a.bset_imm_d(0, 1);
    a.label("cd_io_p2s");
    a.btst_imm_d(2, 0);
    a.beq("cd_io_call_start");
    a.bset_imm_d(1, 1);
    a.label("cd_io_call_start");
    a.move_b_d_abs(1, 0x0010_FDB4);
    a.jsr_abs(0x0000_0128);
    a.label("cd_io_done");
    a.pop_regs(0x0007);
    a.rts();

    // CARD on Neo Geo CD (internal 8 KiB backup RAM always present).
    a.label("cd_card");
    a.move_b_imm_abs(0x00, 0x0010_FDC6);
    a.rts();

    // FIX_CLEAR & LSP_1st (matching MVS/AES boundary contract)
    a.label("cd_fix_clear");
    a.move_b_imm_abs(0xFF, 0x0010_FCEF);
    a.lea_abs(0x003C_0002, 0);
    a.move_w_imm_abs(0x7000, 0x003C_0000);
    a.move_w_imm_abs(0x0001, 0x003C_0004);
    a.move_l_imm_d(0x0000_0020, 0);
    a.move_w_imm_d(31, 1);
    a.label("cd_fix_col0");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "cd_fix_col0");
    a.move_l_imm_d(0x0000_00FF, 0);
    a.move_w_imm_d(1215, 1);
    a.label("cd_fix_mid");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "cd_fix_mid");
    a.move_l_imm_d(0x0000_0020, 0);
    a.move_w_imm_d(31, 1);
    a.label("cd_fix_col39");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "cd_fix_col39");
    a.rts();

    a.label("cd_lsp_1st");
    a.lea_abs(0x003C_0002, 0);
    a.move_w_imm_abs(0x8000, 0x003C_0000);
    a.move_w_imm_abs(0x0001, 0x003C_0004);
    a.move_l_imm_d(0x0000_0FFF, 0);
    a.move_w_imm_d(0x01FF, 1);
    a.label("cd_lsp2");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "cd_lsp2");
    a.move_w_imm_abs(0x8200, 0x003C_0000);
    a.moveq(0, 0);
    a.move_w_imm_d(0x01FF, 1);
    a.label("cd_lsp3");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "cd_lsp3");
    a.move_w_imm_abs(0x8400, 0x003C_0000);
    a.move_l_imm_d(0x0000_BE00, 0);
    a.move_w_imm_d(0x01FF, 1);
    a.label("cd_lsp4");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "cd_lsp4");
    a.move_l_imm_d(0x0000_00FF, 0);
    a.rts();

    a.label("cd_mess_out");
    a.push_regs(0x0100); // Save D7
    a.move_w_imm_d(cd_svc::MESS_OUT, 7);
    a.trap(15);
    a.pop_regs(0x0080); // Restore D7
    a.rts();

    // Neo Geo CD BIOSF_* service wrappers
    a.label("biosf_upload");
    a.push_regs(0x0100); // Save D7
    a.move_w_imm_d(cd_svc::UPLOAD, 7);
    a.trap(15);
    a.pop_regs(0x0080);
    a.rts();

    a.label("biosf_load_ipl");
    a.push_regs(0x0100);
    a.move_w_imm_d(cd_svc::BOOT_IPL, 7);
    a.trap(15);
    a.pop_regs(0x0080);
    a.rts();

    a.label("biosf_loadfile");
    a.push_regs(0x0100);
    a.move_w_imm_d(cd_svc::LOAD_FILE, 7);
    a.trap(15);
    a.pop_regs(0x0080);
    a.rts();

    a.label("biosf_loadfilex");
    a.push_regs(0x0100);
    a.move_w_imm_d(cd_svc::LOAD_FILE_X, 7);
    a.trap(15);
    a.pop_regs(0x0080);
    a.rts();

    a.label("biosf_cddacmd");
    a.push_regs(0x0100);
    a.move_w_imm_d(cd_svc::CDDA_CMD, 7);
    a.trap(15);
    a.pop_regs(0x0080);
    a.rts();

    a.label("biosf_videoen");
    a.push_regs(0x0100);
    a.move_w_imm_d(cd_svc::VIDEO_EN, 7);
    a.trap(15);
    a.pop_regs(0x0080);
    a.rts();

    a.label("biosf_cdplayer");
    a.stop(0x2000);
    a.bra("biosf_cdplayer");

    crate::tables::emit_system_tables(&mut a);
    a.finish(CD_BIOS_SIZE)
}
