//! Open-source built-in MVS / AES 68000 System BIOS replacement.
//!
//! Assembled entirely from readable Rust calls (`asm68k.rs`), resting on the
//! public NeoGeo Development Wiki (`wiki.neogeodev.org`) documentation of the
//! `$C00400–$C004D4` BIOS jump table, `$10FD80–$10FFFF` work RAM contract, and
//! cartridge header (`$000100–$000138`). No bytes from SNK's BIOS are used.

use crate::asm68k::Asm68k;
use crate::cd::cd_svc;

/// Size of the MVS/AES 68000 System ROM (128 KiB mapped at `$C00000..$C1FFFF`).
pub const MVS_AES_BIOS_SIZE: usize = 0x20000;

/// Build our 128 KiB MVS/AES 68000 BIOS image for the requested system mode and
/// region (`0` = Japan, `1` = USA, `2` = Europe).
pub fn build_mvs_aes_bios(is_mvs: bool, region: u8) -> Vec<u8> {
    let mut a = Asm68k::new(0x00C0_0000, MVS_AES_BIOS_SIZE);

    // -------------------------------------------------------------------------
    // $C00000..$C000FF: 68000 Exception Vector Table (mirrored at $000000 on boot)
    // -------------------------------------------------------------------------
    a.long(0x0010_F300); // 0: Initial SSP (top of user work RAM / base of BIOS work RAM)
    a.vec_label("entry_reset"); // 1: Initial PC
    a.vec_label("exc_rte"); // 2: Bus error
    a.vec_label("exc_rte"); // 3: Address error
    a.vec_label("exc_rte"); // 4: Illegal instruction
    a.vec_label("exc_rte"); // 5: Zero divide
    a.vec_label("exc_rte"); // 6: CHK
    a.vec_label("exc_rte"); // 7: TRAPV
    a.vec_label("exc_rte"); // 8: Privilege violation
    a.vec_label("exc_rte"); // 9: Trace
    a.vec_label("exc_rte"); // 10: Line 1010
    a.vec_label("exc_rte"); // 11: Line 1111
    for _ in 12..25 {
        a.vec_label("exc_rte");
    }
    a.vec_label("jt_sys_int1"); // 25: Level 1 autovector (VBlank -> JMP stub at $C00438)
    a.vec_label("jt_sys_int2"); // 26: Level 2 autovector (LSPC2 Timer -> JMP stub at $C0043E)
    a.vec_label("sys_int3"); // 27: Level 3 autovector (Cold boot)
    for _ in 28..64 {
        a.vec_label("exc_rte");
    }

    // -------------------------------------------------------------------------
    // $C00400..$C004D8: Standard Neo Geo BIOS Header & Jump Table
    // -------------------------------------------------------------------------
    a.pad_to(0x00C0_0400, 0xFF);
    // $C00400: System type byte ($80 = MVS, $00 = AES)
    a.byte(if is_mvs { 0x80 } else { 0x00 });
    // $C00401: Region byte (0 = Japan, 1 = USA, 2 = Europe)
    a.byte(region.min(2));

    // $C00402: Entry jump table (6 bytes each: JMP abs.L)
    a.jmp_label("entry_reset"); // $C00402
    a.jmp_label("exc_rte"); // $C00408
    a.jmp_label("exc_rte"); // $C0040E
    a.jmp_label("exc_rte"); // $C00414
    a.jmp_label("exc_rte"); // $C0041A
    a.jmp_label("exc_rte"); // $C00420
    a.jmp_label("exc_rte"); // $C00426
    a.jmp_label("exc_rte"); // $C0042C
    a.jmp_label("exc_rte"); // $C00432
    a.label("jt_sys_int1");
    a.jmp_label("sys_int1"); // $C00438: SYSTEM_INT1
    a.label("jt_sys_int2");
    a.jmp_label("sys_int2"); // $C0043E: SYSTEM_INT2
    a.jmp_label("sys_return"); // $C00444: SYSTEM_RETURN
    a.jmp_label("sys_io"); // $C0044A: SYSTEM_IO
    a.jmp_label("credit_check"); // $C00450: CREDIT_CHECK
    a.jmp_label("credit_down"); // $C00456: CREDIT_DOWN
    a.jmp_label("read_calendar"); // $C0045C: READ_CALENDAR
    a.jmp_label("setup_calendar"); // $C00462: SETUP_CALENDAR
    a.jmp_label("card_op"); // $C00468: CARD
    a.jmp_label("card_error"); // $C0046E: CARD_ERROR
    a.jmp_label("how_to_play"); // $C00474: HOW_TO_PLAY
    a.jmp_label("checksum"); // $C0047A: CHECKSUM

    a.pad_to(0x00C0_04C2, 0x4E); // NOP/pad to $C004C2
    a.jmp_label("fix_clear"); // $C004C2: FIX_CLEAR
    a.jmp_label("lsp_1st"); // $C004C8: LSP_1st
    a.jmp_label("mess_out"); // $C004CE: MESS_OUT
    a.jmp_label("ctrl_setup"); // $C004D4: CONTROLLER_SETUP

    // -------------------------------------------------------------------------
    // $C00500+: Implementation of BIOS routines
    // -------------------------------------------------------------------------
    a.pad_to(0x00C0_0500, 0x00);

    // Generic exception return.
    a.label("exc_rte");
    a.rte();

    // Level 3 (cold boot) IRQ handler: acknowledge bit 0 in REG_IRQACK and return.
    a.label("sys_int3");
    a.move_w_imm_abs(0x0001, 0x003C_000C);
    a.rte();

    // Level 2 (LSPC2 Timer/HBlank) IRQ handler: acknowledge bit 1 and return.
    a.label("sys_int2");
    a.move_w_imm_abs(0x0002, 0x003C_000C);
    a.rte();

    // -------------------------------------------------------------------------
    // RESET: initialize RAM, BIOS variables, soft DIPs, LSPC2, Z80, and boot cart.
    // -------------------------------------------------------------------------
    a.label("entry_reset");
    a.move_imm_sr(0x2700); // Supervisor mode, IRQs masked
    a.move_b_imm_abs(0x00, 0x0030_0001); // Kick watchdog
    a.move_w_imm_abs(0x0007, 0x003C_000C); // Acknowledge all LSPC2 IRQs
    a.move_w_imm_abs(0x0000, 0x003C_0006); // REG_LSPCMODE = 0 (timers off, anim speed 0)
    a.move_b_imm_abs(0x00, 0x003A_0001); // REG_NOSHADOW
    a.move_b_imm_abs(0x00, 0x003A_001F); // REG_PALBANK0
    a.move_b_imm_abs(0x00, 0x003A_001D); // REG_SRAMUNLOCK

    // Clear 64 KiB Work RAM ($100000..$10FFFF).
    a.lea_abs(0x0010_0000, 0);
    a.move_w_imm_d(0x3FFF, 0);
    a.label("clear_wram_loop");
    a.clr_l_post(0);
    a.dbra(0, "clear_wram_loop");

    // Set initial stack pointer to $10F300.
    a.lea_abs(0x0010_F300, 7);

    // Clear palette RAM ($400000..$401FFF) and set backdrop ($401FFE) to pure black ($8000).
    a.lea_abs(0x0040_0000, 0);
    a.move_w_imm_d(0x07FF, 0);
    a.label("clear_pal_loop");
    a.clr_l_post(0);
    a.dbra(0, "clear_pal_loop");
    a.move_w_imm_abs(0x8000, 0x0040_0000); // Reference color
    a.move_w_imm_abs(0x8000, 0x0040_1FFE); // Backdrop
    a.move_w_imm_abs(0x0FFF, 0x0040_0002); // Palette 0 color 1 = white (for SFIX text)
    a.move_w_imm_abs(0x8000, 0x0040_0004); // Palette 0 color 2 = black shadow

    // Clear fix layer and sprites.
    a.jsr_label("fix_clear");
    a.jsr_label("lsp_1st");

    // Populate BIOS system variables ($10FD80..).
    a.move_b_imm_abs(0x00, 0x0010_FD80); // BIOS_SYSTEM_MODE = BIOS owns VBlank during init
    a.move_b_imm_abs(if is_mvs { 0x80 } else { 0x00 }, 0x0010_FD82); // BIOS_MVS_FLAG ($80=MVS, $00=AES)
    a.move_b_imm_abs(region.min(2), 0x0010_FD83); // BIOS_COUNTRY_CODE
    a.move_b_imm_abs(0x00, 0x0010_FD81); // BIOS_1P_MODE / misc
    a.move_b_imm_abs(0x01, 0x0010_FD94); // P1STATUS = normal controller (set once at boot)
    a.move_b_imm_abs(0x08, 0x0010_FD99); // P1TIMER = initial auto-repeat timer
    a.move_b_imm_abs(0x01, 0x0010_FD9A); // P2STATUS = normal controller (set once at boot)
    a.move_b_imm_abs(0x08, 0x0010_FD9F); // P2TIMER = initial auto-repeat timer

    // Switch to cartridge vectors ($3A0013) and cartridge FIX/M1 ($3A001B).
    a.move_b_imm_abs(0x00, 0x003A_001B); // REG_CRTFIX (cart S-ROM + M1 ROM)
    a.move_b_imm_abs(0x00, 0x003A_0013); // REG_SWPROM (cart vectors at $000000)

    // Copy cartridge soft DIP defaults from header ($000116 + region*4) into $10FD84..$10FD93.
    // Table layout: 16-byte title, 6 bytes special DIPs (2 timers + 2 counters, copied raw),
    // and 10 bytes standard option DIPs where each ROM byte is `(default << 4) | count`
    // and BIOS RAM stores only the default choice (`byte >> 4`).
    let dip_ptr_addr: u32 = match region.min(2) {
        0 => 0x0000_0116, // Japan
        1 => 0x0000_011A, // USA
        _ => 0x0000_011E, // Europe
    };
    a.move_l_abs_a(dip_ptr_addr, 0);
    a.addq_l_a(8, 0);
    a.addq_l_a(8, 0);
    a.lea_abs(0x0010_FD84, 1);
    a.move_w_imm_d(5, 0);
    a.label("copy_dip_special");
    a.move_b_post_post(0, 1);
    a.dbra(0, "copy_dip_special");
    a.move_w_imm_d(9, 0);
    a.label("copy_dip_std");
    a.move_b_post_d(0, 1);
    a.lsr_b_imm_d(4, 1);
    a.move_b_d_post(1, 1);
    a.dbra(0, "copy_dip_std");
    a.move_w_imm_d(cd_svc::APPLY_SOFT_DIPS, 7);
    a.trap(15);

    // Send sound command $03 (reset) to cartridge Z80 driver.
    a.move_b_imm_abs(0x03, 0x0032_0000);

    // Initialize MESS_OUT buffer pointer ($10FDBE) to BIOS_MESS_BUFFER ($10FF00)
    // and clear BIOS_MESS_BUSY ($10FDC2).
    a.move_l_imm_abs(0x0010_FF00, 0x0010_FDBE);
    a.clr_b_abs(0x0010_FDC2);

    // On MVS, check Backup RAM slot 0 NGH ($D00124) against cartridge NGH ($000108).
    // On cold boot they differ: record the cartridge NGH in Backup RAM, lock SRAM,
    // and run USER(0) (Init). If USER(0) triggers a hardware watchdog reset (as
    // 1995-2000 SNK titles do to verify real MVS watchdog hardware), on the warm
    // boot $D00124 already matches $000108 and BIOS proceeds directly to USER(2).
    if is_mvs {
        a.move_w_abs_d(0x0000_0108, 0); // Cartridge NGH ID
        a.move_w_abs_d(0x00D0_0124, 1); // Recorded slot 0 NGH ID in MVS Backup RAM
        a.cmp_w_d_d(0, 1);
        a.beq("mvs_warm_boot");
        // Cold boot: initialize MVS slot 0 entry and credits, then lock SRAM.
        a.move_b_imm_abs(0x00, 0x003A_001D); // REG_SRAMUNLOCK
        a.move_b_imm_abs(0x00, 0x00D0_0034); // MVS P1 credits (BCD)
        a.move_b_imm_abs(0x00, 0x00D0_0035); // MVS P2 credits (BCD)
        a.move_b_imm_abs(0x00, 0x00D0_0108); // Current slot index = 0
        a.move_w_d_abs(0, 0x00D0_0124); // Slot 0 NGH ID
        a.move_w_imm_abs(0x0000, 0x00D0_0126); // Slot 0 save slot index = 0
        a.move_b_imm_abs(0x00, 0x003A_000D); // REG_SRAMLOCK
        a.bra("boot_user_init");

        a.label("mvs_warm_boot");
        a.move_b_imm_abs(0x00, 0x003A_000D); // REG_SRAMLOCK
        a.move_b_imm_abs(0x02, 0x0010_FDAE); // BIOS_USER_REQUEST = 2 (Demo)
        a.move_b_imm_abs(0x01, 0x0010_FDAF); // BIOS_USER_MODE = 1 (Title/Demo)
        a.move_b_imm_abs(0x80, 0x0010_FD80); // Hand VBlank to game for Demo/Title
        a.move_b_imm_abs(0x00, 0x0030_0001); // Kick watchdog right before entering game
        a.move_w_imm_abs(0x0007, 0x003C_000C);
        a.move_imm_sr(0x2700); // Enter USER(2) with IRQs masked; game enables IRQs once ready
        a.jmp_abs(0x0000_0122);
    }

    // Step 1: Call cartridge USER ($000122) with BIOS_USER_REQUEST = 0 (Initialize).
    // BIOS_SYSTEM_MODE ($10FD80) stays $00 so BIOS handles VBlank during init
    // (without kicking the watchdog), while IRQs are enabled ($2000) for titles
    // whose USER(0) waits on VBlank (e.g. Blazing Star, Bang Bead, Flip Shot).
    a.label("boot_user_init");
    a.move_b_imm_abs(0x00, 0x0010_FDAE); // BIOS_USER_REQUEST = 0 (Init)
    a.move_b_imm_abs(0x00, 0x0010_FDAF); // BIOS_USER_MODE = 0 (Init)
    a.move_b_imm_abs(0x00, 0x0010_FD80); // BIOS owns VBlank until game sets bit 7
    a.move_b_imm_abs(0x00, 0x0030_0001); // Kick watchdog right before USER(0)
    a.move_w_imm_abs(0x0007, 0x003C_000C); // Acknowledge any IRQs latched during RAM clear
    a.move_imm_sr(0x2000); // Enable interrupts
    a.jmp_abs(0x0000_0122); // Jump to cartridge USER (returns via SYSTEM_RETURN)

    // -------------------------------------------------------------------------
    // SYSTEM_RETURN ($C00444): Cartridge returns control to BIOS.
    // Cycles: 0 (Init) -> 2 (Demo/Attract) -> 2 (loop Demo/Title).
    // -------------------------------------------------------------------------
    a.label("sys_return");
    a.move_imm_sr(0x2700); // Mask IRQs while transitioning modes
    a.move_b_imm_abs(0x00, 0x0030_0001); // Kick watchdog
    a.lea_abs(0x0010_F300, 7); // Reset stack pointer
    a.move_b_abs_d(0x0010_FDAE, 0); // Read previous BIOS_USER_REQUEST
    a.cmpi_b_d(0x00, 0);
    a.bne("sys_ret_not_init");
    // Finished Init (0) -> start Demo/Title (2).
    a.move_b_imm_abs(0x02, 0x0010_FDAE); // BIOS_USER_REQUEST = 2 (Demo)
    a.move_b_imm_abs(0x01, 0x0010_FDAF); // BIOS_USER_MODE = 1 (Title/Demo)
    a.move_b_imm_abs(0x80, 0x0010_FD80); // Hand VBlank to game for Demo/Title
    a.move_l_imm_abs(0x0010_FF00, 0x0010_FDBE); // Restore BIOS_MESS_POINT
    a.clr_b_abs(0x0010_FDC2); // BIOS_MESS_BUSY = 0
    a.move_w_imm_abs(0x0007, 0x003C_000C);
    a.move_imm_sr(0x2700); // Enter USER(2) with IRQs masked; game enables IRQs once ready
    a.jmp_abs(0x0000_0122);

    a.label("sys_ret_not_init");
    // After Demo/Game ends, clear player modes and re-enter Demo (2).
    a.clr_w_abs(0x0010_FDB6); // BIOS_PLAYER_MOD1, BIOS_PLAYER_MOD2 = 0
    a.clr_w_abs(0x0010_FDB8); // BIOS_PLAYER_MOD3, BIOS_PLAYER_MOD4 = 0
    a.move_b_imm_abs(0x02, 0x0010_FDAE);
    a.move_b_imm_abs(0x01, 0x0010_FDAF);
    a.move_b_imm_abs(0x80, 0x0010_FD80); // Hand VBlank to game for Demo/Title
    a.move_l_imm_abs(0x0010_FF00, 0x0010_FDBE); // Restore BIOS_MESS_POINT
    a.clr_b_abs(0x0010_FDC2); // BIOS_MESS_BUSY = 0
    a.move_w_imm_abs(0x0007, 0x003C_000C);
    a.move_imm_sr(0x2700);
    a.jmp_abs(0x0000_0122);

    // -------------------------------------------------------------------------
    // SYSTEM_INT1 ($C00438): VBlank interrupt service routine.
    // Updates the BIOS VBlank counter ($10FE8B) and clears the BIOS VBlank wait
    // flag ($10FE8C, polled by titles such as Real Bout Fatal Fury 2 and
    // Nightmare in the Dark). Kicks the watchdog during Demo/Game
    // (BIOS_USER_REQUEST != 0), but NOT during USER(0) Init where 1995-2000 MVS
    // titles deliberately omit kicks to verify real MVS hardware watchdog resets.
    // -------------------------------------------------------------------------
    a.label("sys_int1");
    a.push_all();
    a.move_w_imm_abs(0x0004, 0x003C_000C); // Acknowledge VBlank IRQ
    a.addq_b_abs(1, 0x0010_FE8B); // BIOS VBlank frame counter
    a.clr_b_abs(0x0010_FE8C); // Clear BIOS VBlank wait flag
    a.tst_b_abs(0x0010_FDAE); // BIOS_USER_REQUEST
    a.beq("sys_int1_no_kick");
    a.move_b_imm_abs(0x00, 0x0030_0001); // Kick watchdog
    a.label("sys_int1_no_kick");
    a.jsr_label("mess_out");
    a.jsr_label("sys_io");
    a.pop_all();
    a.rte();

    // -------------------------------------------------------------------------
    // SYSTEM_IO ($C0044A): Poll P1/P2 controllers, Start/Select, and MVS Coins.
    //
    // Hardware registers are active-low; BIOS RAM stores active-high bits:
    //   $10FD94..$10FD99 = P1 (status, prev, curr, change, repeat, timer)
    //   $10FD9A..$10FD9F = P2 (status, prev, curr, change, repeat, timer)
    //   $10FDAC = BIOS_STATCURNT (b0=P1Start, b1=P1Sel, b2=P2Start, b3=P2Sel)
    //   $10FDAD = BIOS_STATCHANGE (rising edges)
    // -------------------------------------------------------------------------
    a.label("sys_io");
    a.push_regs(0xE0C0); // Save D0-D2, A0-A1

    // --- Player 1 ($300000 -> $10FD95..$10FD99) ---
    a.move_b_abs_d(0x0030_0000, 0); // REG_P1CNT (active-low)
    a.not_b_d(0); // Invert to active-high
    a.move_b_abs_d(0x0010_FD96, 1); // Old P1CURRENT
    a.move_b_d_abs(1, 0x0010_FD95); // Store into P1PREVIOUS
    a.move_b_d_abs(0, 0x0010_FD96); // Store new P1CURRENT
    a.move_b_d_d(1, 2);
    a.not_b_d(2);
    a.and_b_d_d(0, 2); // Rising edges = new & ~old
    a.move_b_d_abs(2, 0x0010_FD97); // Store P1CHANGE
    a.cmp_b_d_d(1, 0);
    a.beq("sys_io_p1_same");
    a.move_b_d_abs(2, 0x0010_FD98); // P1REPEAT = rising edges on state change
    a.move_b_imm_abs(0x10, 0x0010_FD99); // Initial repeat delay (16 frames)
    a.bra("sys_io_p2");
    a.label("sys_io_p1_same");
    a.subq_b_abs(1, 0x0010_FD99);
    a.beq("sys_io_p1_fire");
    a.clr_b_abs(0x0010_FD98);
    a.bra("sys_io_p2");
    a.label("sys_io_p1_fire");
    a.move_b_d_abs(0, 0x0010_FD98); // Repeat held inputs
    a.move_b_imm_abs(0x08, 0x0010_FD99); // Repeat interval (8 frames)

    // --- Player 2 ($340000 -> $10FD9B..$10FD9F) ---
    a.label("sys_io_p2");
    a.move_b_abs_d(0x0034_0000, 0); // REG_P2CNT (active-low)
    a.not_b_d(0);
    a.move_b_abs_d(0x0010_FD9C, 1); // Old P2CURRENT
    a.move_b_d_abs(1, 0x0010_FD9B); // Store P2PREVIOUS
    a.move_b_d_abs(0, 0x0010_FD9C); // Store new P2CURRENT
    a.move_b_d_d(1, 2);
    a.not_b_d(2);
    a.and_b_d_d(0, 2);
    a.move_b_d_abs(2, 0x0010_FD9D); // Store P2CHANGE
    a.cmp_b_d_d(1, 0);
    a.beq("sys_io_p2_same");
    a.move_b_d_abs(2, 0x0010_FD9E); // P2REPEAT = rising edges on state change
    a.move_b_imm_abs(0x10, 0x0010_FD9F); // Initial repeat delay (16 frames)
    a.bra("sys_io_status_b");
    a.label("sys_io_p2_same");
    a.subq_b_abs(1, 0x0010_FD9F);
    a.beq("sys_io_p2_fire");
    a.clr_b_abs(0x0010_FD9E);
    a.bra("sys_io_status_b");
    a.label("sys_io_p2_fire");
    a.move_b_d_abs(0, 0x0010_FD9E);
    a.move_b_imm_abs(0x08, 0x0010_FD9F);

    // --- Start / Select ($380000 bits 3..0, active-low -> $10FDAC/$10FDAD) ---
    a.label("sys_io_status_b");
    a.move_b_abs_d(0x0038_0000, 0); // REG_STATUS_B
    a.not_b_d(0);
    a.andi_b_d(0x0F, 0);
    a.move_b_abs_d(0x0010_FDAC, 1); // Old STATCURNT
    a.move_b_d_abs(0, 0x0010_FDAC); // New STATCURNT
    a.move_b_d_d(1, 2);
    a.not_b_d(2);
    a.and_b_d_d(0, 2); // Rising edge of Start/Select
    a.move_b_d_abs(2, 0x0010_FDAD); // Store STATCHANGE

    // --- MVS Coin detection ($320001 bits 1..0, active-low) ---
    // Only when running in MVS mode ($10FD82 != 0).
    a.tst_b_abs(0x0010_FD82);
    a.beq("sys_io_check_start");

    a.move_b_abs_d(0x0032_0001, 0); // REG_STATUS_A
    a.not_b_d(0);
    a.andi_b_d(0x03, 0); // Coin 1 (bit 0) / Coin 2 (bit 1)
    a.move_b_abs_d(0x0010_FEF0, 1); // Previous coin state (in BIOS scratch RAM, away from $10FE80 BIOS_DEVMODE)
    a.move_b_d_abs(0, 0x0010_FEF0);
    a.move_b_d_d(1, 2);
    a.not_b_d(2);
    a.and_b_d_d(0, 2); // Coin rising edges
    a.beq("sys_io_check_start");

    // Coin 1 or Coin 2 inserted: temporarily unlock MVS SRAM, BCD-increment credits
    // in $D00034/$D00035 (capped at 99; JP/EU share $D00034 across both chutes),
    // mirror to $10FE00/$10FE01, re-lock SRAM, and call cartridge COIN_SOUND ($000134).
    a.btst_imm_d(0, 2);
    a.beq("sys_io_coin2");
    a.move_b_abs_d(0x00D0_0034, 0);
    a.cmpi_b_d(0x99, 0);
    a.beq("sys_io_coin1_snd");
    a.moveq(1, 1);
    a.andi_ccr(0x00); // Clear X before ABCD
    a.abcd_d_d(1, 0);
    a.move_b_imm_abs(0x00, 0x003A_001D); // REG_SRAMUNLOCK
    a.move_b_d_abs(0, 0x00D0_0034);
    a.move_b_d_abs(0, 0x0010_FE00);
    a.move_b_imm_abs(0x00, 0x003A_000D); // REG_SRAMLOCK
    a.label("sys_io_coin1_snd");
    a.jsr_abs(0x0000_0134); // COIN_SOUND
    a.label("sys_io_coin2");
    a.btst_imm_d(1, 2);
    a.beq("sys_io_check_start");
    // USA ($10FD83 == 1) uses separate chute $D00035; JP/EU share $D00034.
    a.cmpi_b_abs(0x01, 0x0010_FD83);
    a.beq("sys_io_coin2_usa");
    a.move_b_abs_d(0x00D0_0034, 0);
    a.cmpi_b_d(0x99, 0);
    a.beq("sys_io_coin2_snd");
    a.moveq(1, 1);
    a.andi_ccr(0x00);
    a.abcd_d_d(1, 0);
    a.move_b_imm_abs(0x00, 0x003A_001D); // REG_SRAMUNLOCK
    a.move_b_d_abs(0, 0x00D0_0034);
    a.move_b_d_abs(0, 0x0010_FE00);
    a.move_b_imm_abs(0x00, 0x003A_000D); // REG_SRAMLOCK
    a.bra("sys_io_coin2_snd");
    a.label("sys_io_coin2_usa");
    a.move_b_abs_d(0x00D0_0035, 0);
    a.cmpi_b_d(0x99, 0);
    a.beq("sys_io_coin2_snd");
    a.moveq(1, 1);
    a.andi_ccr(0x00);
    a.abcd_d_d(1, 0);
    a.move_b_imm_abs(0x00, 0x003A_001D); // REG_SRAMUNLOCK
    a.move_b_d_abs(0, 0x00D0_0035);
    a.move_b_d_abs(0, 0x0010_FE01);
    a.move_b_imm_abs(0x00, 0x003A_000D); // REG_SRAMLOCK
    a.label("sys_io_coin2_snd");
    a.jsr_abs(0x0000_0134);

    // --- Start / Continue / Mid-game Join handling ($10FDAF != 0) ---
    // Active during both Title/Demo ($10FDAF == 1) and In-Game ($10FDAF == 2,
    // which includes Continue countdowns where BIOS_PLAYER_MOD1/2 == 2 and
    // mid-game 2P joins where BIOS_PLAYER_MOD2 == 0). Never dispatches for a
    // player whose BIOS_PLAYER_MOD is 1 (already playing, e.g. AES pause).
    // On MVS ($10FD82 != 0), requires available credits before calling
    // PLAYER_START ($000128) and deducts 1 BCD credit for each bit remaining set
    // in BIOS_START_FLAG ($10FDB4) on return (unless CREDIT_DOWN already ran).
    a.label("sys_io_check_start");
    a.tst_b_abs(0x0010_FDAF); // Skip only during Init (0)
    a.beq("sys_io_done");
    a.move_b_abs_d(0x0010_FDAD, 0); // STATCHANGE
    a.andi_b_d(0x05, 0); // Bit 0 = P1 Start, Bit 2 = P2 Start
    a.beq("sys_io_done");

    // Build BIOS_START_FLAG ($10FDB4) in D1: bit 0 = P1, bit 1 = P2.
    a.moveq(0, 1);

    // P1 Start check: skip if P1 is already playing ($10FDB6 == 1) or MVS with 0 credits
    // (unless Free Play DIP bit 6 in $300001 is active-low 0).
    a.btst_imm_d(0, 0);
    a.beq("sys_io_chk_p2s");
    a.cmpi_b_abs(0x01, 0x0010_FDB6);
    a.beq("sys_io_chk_p2s");
    a.tst_b_abs(0x0010_FD82);
    a.beq("sys_io_set_p1");
    a.move_b_abs_d(0x0030_0001, 2); // REG_DIPSW bit 6 active-low = Free Play
    a.btst_imm_d(6, 2);
    a.beq("sys_io_set_p1");
    a.tst_b_abs(0x00D0_0034);
    a.beq("sys_io_chk_p2s");
    a.label("sys_io_set_p1");
    a.bset_imm_d(0, 1);

    // P2 Start check: skip if P2 is already playing ($10FDB7 == 1) or MVS without credits
    // (unless Free Play DIP bit 6 in $300001 is active-low 0).
    a.label("sys_io_chk_p2s");
    a.btst_imm_d(2, 0);
    a.beq("sys_io_call_start");
    a.cmpi_b_abs(0x01, 0x0010_FDB7);
    a.beq("sys_io_call_start");
    a.tst_b_abs(0x0010_FD82);
    a.beq("sys_io_set_p2");
    a.move_b_abs_d(0x0030_0001, 2); // REG_DIPSW bit 6 active-low = Free Play
    a.btst_imm_d(6, 2);
    a.beq("sys_io_set_p2");
    a.cmpi_b_abs(0x01, 0x0010_FD83);
    a.beq("sys_io_p2_usa_cred");
    // JP/EU shared chute ($D00034): need >= 2 if P1 is also starting on this frame, else >= 1.
    a.move_b_abs_d(0x00D0_0034, 2);
    a.beq("sys_io_call_start");
    a.btst_imm_d(0, 1);
    a.beq("sys_io_set_p2");
    a.cmpi_b_d(0x01, 2);
    a.beq("sys_io_call_start");
    a.bra("sys_io_set_p2");
    a.label("sys_io_p2_usa_cred");
    a.tst_b_abs(0x00D0_0035);
    a.beq("sys_io_call_start");
    a.label("sys_io_set_p2");
    a.bset_imm_d(1, 1);

    a.label("sys_io_call_start");
    a.tst_b_d(1);
    a.beq("sys_io_done");
    a.move_b_d_abs(1, 0x0010_FDB4); // BIOS_START_FLAG
    a.clr_b_abs(0x0010_FEF1); // Clear scratch flag tracking direct CREDIT_DOWN inside PLAYER_START
    a.jsr_abs(0x0000_0128); // Call cartridge PLAYER_START

    // On MVS, deduct 1 BCD credit per bit still set in BIOS_START_FLAG ($10FDB4),
    // unless PLAYER_START already called CREDIT_DOWN ($C00456) directly or Free Play is on.
    a.tst_b_abs(0x0010_FD82);
    a.beq("sys_io_done");
    a.move_b_abs_d(0x0030_0001, 2); // REG_DIPSW bit 6 active-low = Free Play
    a.btst_imm_d(6, 2);
    a.beq("sys_io_done");
    a.tst_b_abs(0x0010_FEF1);
    a.bne("sys_io_done");
    a.move_b_abs_d(0x0010_FDB4, 2); // Accepted BIOS_START_FLAG
    a.andi_b_d(0x03, 2);
    a.beq("sys_io_done");
    a.move_b_imm_abs(0x00, 0x003A_001D); // REG_SRAMUNLOCK
    // Deduct P1 credit if bit 0 still set.
    a.btst_imm_d(0, 2);
    a.beq("sys_io_ded_p2");
    a.move_b_abs_d(0x00D0_0034, 0);
    a.moveq(1, 1);
    a.andi_ccr(0x00);
    a.sbcd_d_d(1, 0);
    a.bcc_cc("sys_io_ded_p1_store");
    a.moveq(0, 0);
    a.label("sys_io_ded_p1_store");
    a.move_b_d_abs(0, 0x00D0_0034);
    a.move_b_d_abs(0, 0x0010_FE00);
    // Deduct P2 credit if bit 1 still set.
    a.label("sys_io_ded_p2");
    a.btst_imm_d(1, 2);
    a.beq("sys_io_ded_lock");
    a.cmpi_b_abs(0x01, 0x0010_FD83);
    a.beq("sys_io_ded_p2_usa");
    a.move_b_abs_d(0x00D0_0034, 0);
    a.moveq(1, 1);
    a.andi_ccr(0x00);
    a.sbcd_d_d(1, 0);
    a.bcc_cc("sys_io_ded_p2_shared_store");
    a.moveq(0, 0);
    a.label("sys_io_ded_p2_shared_store");
    a.move_b_d_abs(0, 0x00D0_0034);
    a.move_b_d_abs(0, 0x0010_FE00);
    a.bra("sys_io_ded_lock");
    a.label("sys_io_ded_p2_usa");
    a.move_b_abs_d(0x00D0_0035, 0);
    a.moveq(1, 1);
    a.andi_ccr(0x00);
    a.sbcd_d_d(1, 0);
    a.bcc_cc("sys_io_ded_p2_usa_store");
    a.moveq(0, 0);
    a.label("sys_io_ded_p2_usa_store");
    a.move_b_d_abs(0, 0x00D0_0035);
    a.move_b_d_abs(0, 0x0010_FE01);
    a.label("sys_io_ded_lock");
    a.move_b_imm_abs(0x00, 0x003A_000D); // REG_SRAMLOCK

    a.label("sys_io_done");
    a.pop_regs(0x0307); // Restore D0-D2, A0-A1
    a.rts();

    // -------------------------------------------------------------------------
    // CREDIT_CHECK ($C00450): Check if players 1 & 2 have enough BCD credits.
    // Verified via forge-firmware boundary watching on 2020bb, mslug, aof, and
    // alpham2: on MVS, compare requested credits ($10FDB0/$10FDB1) against
    // available BCD credits ($D00034 for P1; $D00035 for P2 on USA or shared
    // $D00034 on Japan/Europe common-chute MVS) and clear insufficient requests.
    // -------------------------------------------------------------------------
    a.label("credit_check");
    a.tst_b_abs(0x0010_FD82);
    a.beq("credit_ok");
    a.push_regs(0xC000); // Save D0-D1
    a.move_b_abs_d(0x0030_0001, 0); // REG_DIPSW bit 6 active-low = Free Play
    a.btst_imm_d(6, 0);
    a.beq("cc_done");
    // P1: $D00034 vs $10FDB0
    a.move_b_abs_d(0x00D0_0034, 0);
    a.move_b_abs_d(0x0010_FDB0, 1);
    a.tst_b_d(1);
    a.beq("cc_p2");
    a.cmp_b_d_d(1, 0); // D0 - D1; C=1 if D0 < D1
    a.bcc_cc("cc_p2");
    a.clr_b_abs(0x0010_FDB0);
    // P2: USA uses $D00035, Japan/Europe share $D00034
    a.label("cc_p2");
    a.cmpi_b_abs(0x01, 0x0010_FD83);
    a.beq("cc_p2_usa");
    a.move_b_abs_d(0x00D0_0034, 0);
    a.bra("cc_p2_cmp");
    a.label("cc_p2_usa");
    a.move_b_abs_d(0x00D0_0035, 0);
    a.label("cc_p2_cmp");
    a.move_b_abs_d(0x0010_FDB1, 1);
    a.tst_b_d(1);
    a.beq("cc_done");
    a.cmp_b_d_d(1, 0);
    a.bcc_cc("cc_done");
    a.clr_b_abs(0x0010_FDB1);
    a.label("cc_done");
    a.pop_regs(0x0003);
    a.label("credit_ok");
    a.rts();

    // -------------------------------------------------------------------------
    // CREDIT_DOWN ($C00456): BCD-deduct BIOS_CREDIT_DEC1 ($10FDB0) and
    // BIOS_CREDIT_DEC2 ($10FDB1) from MVS credits ($D00034/$D00035) and mirror
    // to $10FE00/$10FE01.
    // -------------------------------------------------------------------------
    a.label("credit_down");
    a.tst_b_abs(0x0010_FD82);
    a.beq("cd_ret");
    a.move_b_imm_abs(0x01, 0x0010_FEF1); // Record that CREDIT_DOWN ran directly
    a.push_regs(0xC000); // Save D0-D1
    a.move_b_abs_d(0x0030_0001, 0); // REG_DIPSW bit 6 active-low = Free Play
    a.btst_imm_d(6, 0);
    a.beq("cd_done");
    a.move_b_imm_abs(0x00, 0x003A_001D); // REG_SRAMUNLOCK
    // P1
    a.move_b_abs_d(0x0010_FDB0, 1);
    a.tst_b_d(1);
    a.beq("cd_p2");
    a.move_b_abs_d(0x00D0_0034, 0);
    a.andi_ccr(0x00); // Clear X before SBCD
    a.sbcd_d_d(1, 0);
    a.bcc_cc("cd_p1_store");
    a.moveq(0, 0); // Floor at 0 if underflow
    a.label("cd_p1_store");
    a.move_b_d_abs(0, 0x00D0_0034);
    a.move_b_d_abs(0, 0x0010_FE00);
    // P2: USA uses $D00035, Japan/Europe share $D00034
    a.label("cd_p2");
    a.move_b_abs_d(0x0010_FDB1, 1);
    a.tst_b_d(1);
    a.beq("cd_done");
    a.cmpi_b_abs(0x01, 0x0010_FD83);
    a.beq("cd_p2_usa");
    a.move_b_abs_d(0x00D0_0034, 0);
    a.andi_ccr(0x00);
    a.sbcd_d_d(1, 0);
    a.bcc_cc("cd_p2_shared_store");
    a.moveq(0, 0);
    a.label("cd_p2_shared_store");
    a.move_b_d_abs(0, 0x00D0_0034);
    a.move_b_d_abs(0, 0x0010_FE00);
    a.bra("cd_done");
    a.label("cd_p2_usa");
    a.move_b_abs_d(0x00D0_0035, 0);
    a.andi_ccr(0x00);
    a.sbcd_d_d(1, 0);
    a.bcc_cc("cd_p2_store");
    a.moveq(0, 0);
    a.label("cd_p2_store");
    a.move_b_d_abs(0, 0x00D0_0035);
    a.move_b_d_abs(0, 0x0010_FE01);
    a.label("cd_done");
    a.move_b_imm_abs(0x00, 0x003A_000D); // REG_SRAMLOCK
    a.pop_regs(0x0003);
    a.label("cd_ret");
    a.rts();

    // -------------------------------------------------------------------------
    // READ_CALENDAR ($C0045C) / SETUP_CALENDAR ($C00462)
    // Reads live deterministic BCD date/time from the NEC uPD4990A RTC into
    // $10FDD2..$10FDD8.
    // -------------------------------------------------------------------------
    a.label("read_calendar");
    a.push_regs(0x0100); // Save D7
    a.move_w_imm_d(cd_svc::READ_CALENDAR, 7);
    a.trap(15);
    a.pop_regs(0x0080); // Restore D7
    a.label("setup_calendar");
    a.rts();

    // -------------------------------------------------------------------------
    // CARD ($C00468) / CARD_ERROR ($C0046E)
    // Executes documented memory card commands ($10FDC4 -> $10FDC6) on the
    // 2 KiB memory card SRAM; CARD_ERROR mirrors $10FDC6 into $10FDC7.
    // -------------------------------------------------------------------------
    a.label("card_op");
    a.push_regs(0x0100); // Save D7
    a.move_w_imm_d(cd_svc::CARD_OP, 7);
    a.trap(15);
    a.pop_regs(0x0080); // Restore D7
    a.rts();

    a.label("card_error");
    a.push_regs(0x8000); // Save D0
    a.move_b_abs_d(0x0010_FDC6, 0);
    a.move_b_d_abs(0, 0x0010_FDC7);
    a.pop_regs(0x0001); // Restore D0
    a.rts();

    // -------------------------------------------------------------------------
    // HOW_TO_PLAY ($C00474) / CHECKSUM ($C0047A) / CONTROLLER_SETUP ($C004D4)
    // -------------------------------------------------------------------------
    a.label("how_to_play");
    a.label("checksum");
    a.label("ctrl_setup");
    a.rts();

    // -------------------------------------------------------------------------
    // FIX_CLEAR ($C004C2): Fill VRAM fix map ($7000..$74FF) per
    // wiki.neogeodev.org/index.php/FIX_CLEAR and forge-firmware boundary
    // watching on 2020bb, bakatono, and nitd:
    //   - $10FCEF = $FF
    //   - Column 0 ($7000..$701F) and Column 39 ($74E0..$74FF): $0020
    //   - Visible Columns 1..38 ($7020..$74DF): $00FF
    // Leaves D0=$00000020 (even; required by Nightmare in the Dark),
    // D1=$0000FFFF, and A0=$003C0002.
    // -------------------------------------------------------------------------
    a.label("fix_clear");
    a.move_b_imm_abs(0xFF, 0x0010_FCEF);
    a.lea_abs(0x003C_0002, 0); // A0 = REG_VRAMRW
    a.move_w_imm_abs(0x7000, 0x003C_0000); // REG_VRAMADDR = $7000
    a.move_w_imm_abs(0x0001, 0x003C_0004); // REG_VRAMMOD = 1
    // Column 0 (32 tiles): $0020
    a.move_l_imm_d(0x0000_0020, 0);
    a.move_w_imm_d(31, 1);
    a.label("fix_clear_col0");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "fix_clear_col0");
    // Columns 1..38 (1216 tiles): $00FF
    a.move_l_imm_d(0x0000_00FF, 0);
    a.move_w_imm_d(1215, 1);
    a.label("fix_clear_mid");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "fix_clear_mid");
    // Column 39 (32 tiles): $0020
    a.move_l_imm_d(0x0000_0020, 0);
    a.move_w_imm_d(31, 1);
    a.label("fix_clear_col39");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "fix_clear_col39");
    a.rts();

    // -------------------------------------------------------------------------
    // LSP_1st ($C004C8): Clear SCB2 ($8000..$81FF = $0FFF), SCB3 ($8200..$83FF
    // = $0000), and SCB4 ($8400..$85FF = $BE00, X=380 off-screen right), per
    // wiki.neogeodev.org/index.php/LSP_1st and forge-firmware boundary watching
    // on alpham2 and bakatono.
    // -------------------------------------------------------------------------
    a.label("lsp_1st");
    a.lea_abs(0x003C_0002, 0); // A0 = REG_VRAMRW
    a.move_w_imm_abs(0x8000, 0x003C_0000); // SCB2
    a.move_w_imm_abs(0x0001, 0x003C_0004); // mod = 1
    a.move_l_imm_d(0x0000_0FFF, 0); // Full scale
    a.move_w_imm_d(0x01FF, 1);
    a.label("lsp_scb2");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "lsp_scb2");

    a.move_w_imm_abs(0x8200, 0x003C_0000); // SCB3
    a.moveq(0, 0); // Height = 0 (disabled)
    a.move_w_imm_d(0x01FF, 1);
    a.label("lsp_scb3");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "lsp_scb3");

    a.move_w_imm_abs(0x8400, 0x003C_0000); // SCB4
    a.move_l_imm_d(0x0000_BE00, 0); // X = 380 (off-screen right)
    a.move_w_imm_d(0x01FF, 1);
    a.label("lsp_scb4");
    a.move_w_d_ind(0, 0);
    a.dbra(1, "lsp_scb4");
    a.move_l_imm_d(0x0000_00FF, 0);
    a.rts();

    // -------------------------------------------------------------------------
    // MESS_OUT ($C004CE): Execute queued VRAM command lists from
    // BIOS_MESS_BUFFER ($10FF00) up to BIOS_MESS_POINT ($10FDBE) when
    // BIOS_MESS_BUSY ($10FDC2) is clear.
    // -------------------------------------------------------------------------
    a.label("mess_out");
    a.push_regs(0x0100); // Save D7
    a.move_w_imm_d(cd_svc::MESS_OUT, 7);
    a.trap(15);
    a.pop_regs(0x0080); // Restore D7
    a.rts();

    crate::tables::emit_system_tables(&mut a);
    a.finish(MVS_AES_BIOS_SIZE)
}
