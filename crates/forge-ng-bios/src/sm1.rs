//! Minimal built-in Z80 SM1 system sound driver.
//!
//! No bytes from SNK's SM1 ROM are used. Handles Z80 reset, NMI sound commands
//! from the 68000 (`$01` prepare for slot/ROM switch, `$03` reset, general echo
//! acknowledgement on port `$0C`), and clean handoff to the cartridge M1 ROM.

/// Size of the Neo Geo SM1 ROM (128 KiB).
pub const SM1_SIZE: usize = 0x20000;

/// Build our 128 KiB SM1 Z80 system sound ROM.
pub fn build_sm1() -> Vec<u8> {
    let mut rom = vec![0x00u8; SM1_SIZE];

    // $0000: Reset entry point
    //   DI                 ; F3
    //   LD SP, $FFF0       ; 31 F0 FF
    //   IM 1               ; ED 56
    //   XOR A              ; AF
    //   OUT ($0C), A       ; D3 0C  (initial ready reply = 0)
    //   OUT ($08), A       ; D3 08  (enable NMI)
    //   EI                 ; FB
    // loop:
    //   HALT               ; 76
    //   JR loop            ; 18 FD
    let reset_code: &[u8] =
        &[0xF3, 0x31, 0xF0, 0xFF, 0xED, 0x56, 0xAF, 0xD3, 0x0C, 0xD3, 0x08, 0xFB, 0x76, 0x18, 0xFD];
    rom[0x0000..reset_code.len()].copy_from_slice(reset_code);

    // $0038: IM 1 IRQ handler (YM2610 timer) -> RETI (ED 4D)
    rom[0x0038] = 0xED;
    rom[0x0039] = 0x4D;

    // $0066: NMI handler (68000 wrote command to REG_SOUND $320000)
    //   PUSH AF            ; F5
    //   IN A, ($00)        ; DB 00  (read command byte)
    //   CP $01             ; FE 01  (slot switch prepare?)
    //   JR Z, cmd_01       ; 28 0B
    //   CP $03             ; FE 03  (soft reset?)
    //   JR Z, cmd_03       ; 28 13
    //   OUT ($0C), A       ; D3 0C  (acknowledge command)
    //   OUT ($00), A       ; D3 00  (clear NMI latch)
    //   POP AF             ; F1
    //   RETN               ; ED 45
    // cmd_01 ($007B):
    //   XOR A              ; AF
    //   OUT ($18), A       ; D3 18  (disable NMI while 68k swaps to cart M1)
    //   LD A, $01          ; 3E 01
    //   OUT ($0C), A       ; D3 0C  (reply $01 = ready for switch)
    // wait_switch:
    //   JR wait_switch     ; 18 FE
    // cmd_03 ($0085):
    //   XOR A              ; AF
    //   OUT ($00), A       ; D3 00
    //   JP $0000           ; C3 00 00
    let nmi_code: &[u8] = &[
        0xF5, 0xDB, 0x00, 0xFE, 0x01, 0x28, 0x0A, 0xFE, 0x03, 0x28, 0x10, 0xD3, 0x0C, 0xD3, 0x00,
        0xF1, 0xED, 0x45, // cmd_01:
        0xAF, 0xD3, 0x18, 0x3E, 0x01, 0xD3, 0x0C, 0x18, 0xFE, // cmd_03:
        0xAF, 0xD3, 0x00, 0xC3, 0x00, 0x00,
    ];
    rom[0x0066..0x0066 + nmi_code.len()].copy_from_slice(nmi_code);

    rom
}
