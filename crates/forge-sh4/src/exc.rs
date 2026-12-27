//! SH-4 exception and interrupt event codes (`EXPEVT` / `INTEVT`).
//!
//! Values from Hitachi's *SH7750 Series Hardware Manual*, Table 5.1 (Exception
//! Event Codes).

/// Power-on reset.
pub const POWER_ON_RESET: u32 = 0x000;
/// Manual reset.
pub const MANUAL_RESET: u32 = 0x020;
/// Instruction/data TLB miss on read.
pub const TLB_MISS_READ: u32 = 0x040;
/// Data TLB miss on write.
pub const TLB_MISS_WRITE: u32 = 0x060;
/// Initial page write exception.
pub const INITIAL_PAGE_WRITE: u32 = 0x080;
/// TLB protection violation on read.
pub const TLB_PROT_READ: u32 = 0x0A0;
/// TLB protection violation on write.
pub const TLB_PROT_WRITE: u32 = 0x0C0;
/// Address error on read / instruction fetch.
pub const ADDR_ERR_READ: u32 = 0x0E0;
/// Address error on write.
pub const ADDR_ERR_WRITE: u32 = 0x100;
/// Floating-point exception.
pub const FPU_EXCEPTION: u32 = 0x120;
/// TLB multiple-hit exception.
pub const TLB_MULTI_HIT: u32 = 0x140;
/// Unconditional trap (`TRAPA #imm`).
pub const TRAP: u32 = 0x160;
/// General illegal instruction.
pub const ILLEGAL_GENERAL: u32 = 0x180;
/// Slot illegal instruction.
pub const ILLEGAL_SLOT: u32 = 0x1A0;
/// General FPU disable exception.
pub const FPU_DISABLED: u32 = 0x800;
/// Slot FPU disable exception.
pub const SLOT_FPU_DISABLED: u32 = 0x820;

/// Non-maskable interrupt (`NMI`).
pub const INT_NMI: u32 = 0x1C0;
/// External `IRL` encoded interrupt base (`0x200 + (irl << 5)` for `irl` in `0..=14`).
pub const INT_IRL_BASE: u32 = 0x200;
/// TMU channel 0 underflow interrupt.
pub const INT_TMU0: u32 = 0x400;
/// TMU channel 1 underflow interrupt.
pub const INT_TMU1: u32 = 0x420;
/// TMU channel 2 underflow interrupt.
pub const INT_TMU2: u32 = 0x440;
/// TMU channel 2 input capture interrupt.
pub const INT_TMU2_TICPI: u32 = 0x460;
/// DMAC channel 0 transfer end interrupt.
pub const INT_DMAC_DMTE0: u32 = 0x640;
/// DMAC channel 1 transfer end interrupt.
pub const INT_DMAC_DMTE1: u32 = 0x660;
/// DMAC channel 2 transfer end interrupt.
pub const INT_DMAC_DMTE2: u32 = 0x680;
/// DMAC channel 3 transfer end interrupt.
pub const INT_DMAC_DMTE3: u32 = 0x6A0;
/// DMAC address error interrupt.
pub const INT_DMAC_DMAE: u32 = 0x6C0;
/// SCIF receive error interrupt.
pub const INT_SCIF_ERI: u32 = 0x700;
/// SCIF receive FIFO data full interrupt.
pub const INT_SCIF_RXI: u32 = 0x720;
/// SCIF break interrupt.
pub const INT_SCIF_BRI: u32 = 0x740;
/// SCIF transmit FIFO data empty interrupt.
pub const INT_SCIF_TXI: u32 = 0x760;

/// Computes the `INTEVT` code for an external encoded `IRL` level (`0..=14`).
#[inline]
#[must_use]
pub const fn irl_intevt(irl: u8) -> u32 {
    INT_IRL_BASE + ((irl as u32 & 0xF) << 5)
}
