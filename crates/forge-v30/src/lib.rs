//! NEC V20 / V30 / V33 / V25 / V35 / V30MZ 16-bit microprocessor and microcontroller core.
//!
//! Written from public NEC uPD70108 / uPD70116 / uPD70136 / uPD70320 / uPD70330 / V30MZ and Intel
//! 80186 programmer's reference manuals. Supports:
//! - Full NEC V20 / V30 / V33 ISA ([`Model::V20`], [`Model::V30`], [`Model::V33`]) including the
//!   `0x0F` extensions (`TEST1`/`SET1`/`CLR1`/`NOT1`, packed BCD `ADD4S`/`SUB4S`/`CMP4S`/`ROL4`/
//!   `ROR4`, bitfields `INS`/`EXT`, `BRKEM`/`RETEM`/`CALLN` with 8080 emulation hook),
//!   `REPC`/`REPNC` (`0x65`/`0x64`), and `FPO1`/`FPO2` (`0xD8..=0xDF`, `0x66`/`0x67`) coprocessor
//!   hooks, suitable for Irem M72, Seibu Raiden 1/2, and Toaplan V30 arcade hardware.
//! - NEC V25 / V35 single-chip microcontrollers ([`Model::V25`], [`Model::V35`]) adding
//!   opcode-vs-operand fetch separation ([`Bus::fetch_op_u8`]), 256-byte internal RAM with 8
//!   32-byte register banks, relocatable `IDB` internal data area, SFRs, parallel ports
//!   (`P0`/`P1`/`P2`/`PT`), dual 16-bit timers (`TM0`/`MD0`/`TM1`/`MD1`), on-chip priority
//!   interrupt controller (`EXIC0..2`, `TMIC0..2`, `DIC0..1`, `SEIC`/`SRIC`/`STIC`, `TBIC`,
//!   `ISPR`), and V25/V35 extended instructions (`FINT`, `BTCLR`, `BRKCS`, `RETRBI`, `TSKSW`,
//!   `MOVSPA`, `MOVSPB`, `STOP`), suitable for Irem M90/M92/M107 and Toaplan V25 arcade hardware.
//! - NEC V30MZ ([`Model::V30mz`], Bandai WonderSwan / WonderSwan Color / SwanCrystal) implementing
//!   the Intel 80186 real-mode instruction set without NEC `0x0F` / `0x64..0x67` extensions, plus
//!   WonderSwan `HLT` wake-on-pending-IRQ semantics and optional `OUT` prefetch snapshot hook.
//!
//! Safe Rust (`#![forbid(unsafe_code)]`), zero per-step heap allocations, and full `forge-state`
//! serialization (`V30C` v3, backward-compatible with v1 and v2).
//!
//! The V20, V30 and V33 count clocks as MAME 0.289 does (`nec_timing`, following MAME's
//! BSD-3-Clause `src/devices/cpu/nec` by Bryan McPhail): per-instruction clocks, the
//! prefetch queue, and `REP` instructions that stop at the end of a [`V30::run`].
#![forbid(unsafe_code)]

mod execute;
pub mod i80186;
mod i8088;
mod nec_timing;
mod spin;
mod state;
pub mod v25;

pub use i8088::{I808x, I8086, I8088, I80186};
pub use v25::V25Irq;

/// Bit positions in the 16-bit processor status word (`FLAGS`).
pub mod flag {
    /// Carry flag (bit 0).
    pub const CF: u16 = 1 << 0;
    /// I/O break / register-bank flag on NEC V25/V35 (bit 1; fixed 1 on V20/V30/V33/V30MZ).
    pub const IBRK: u16 = 1 << 1;
    /// Parity flag (bit 2).
    pub const PF: u16 = 1 << 2;
    /// User flag 0 on NEC V25/V35 (bit 3).
    pub const F0: u16 = 1 << 3;
    /// Auxiliary carry flag (bit 4).
    pub const AF: u16 = 1 << 4;
    /// User flag 1 on NEC V25/V35 (bit 5).
    pub const F1: u16 = 1 << 5;
    /// Zero flag (bit 6).
    pub const ZF: u16 = 1 << 6;
    /// Sign flag (bit 7).
    pub const SF: u16 = 1 << 7;
    /// Trap / single-step flag (bit 8).
    pub const TF: u16 = 1 << 8;
    /// Interrupt enable flag (bit 9).
    pub const IF: u16 = 1 << 9;
    /// Direction flag (bit 10).
    pub const DF: u16 = 1 << 10;
    /// Overflow flag (bit 11).
    pub const OF: u16 = 1 << 11;
    /// Register bank selector mask (`RB2..RB0`, bits 14..=12) on NEC V25/V35.
    pub const RB_MASK: u16 = 0x7000;
    /// Mode flag (bit 15) on NEC V20/V30: `1` = native mode, `0` = 8080 emulation mode.
    pub const MD: u16 = 1 << 15;
    /// Fixed-one bits excluding `MD` (bits 12..=14 and bit 1).
    pub const FIXED_ONE_NON_MD: u16 = 0x7002;
    /// Bits forced to 1 in `FLAGS` on V30MZ / 80186 and native-mode V20/V30 (bits 12..=15 and 1).
    pub const FIXED_ONE: u16 = 0xF002;
    /// Writable flag bits in `FLAGS` (`POPF`) on V20/V30/V33/V30MZ.
    pub const WRITABLE: u16 = CF | PF | AF | ZF | SF | TF | IF | DF | OF;
    /// Writable flag bits in `PSW` (`POPF`) on V25/V35 (includes user flags `F0` and `F1`,
    /// excludes `RB2..RB0`, `IBRK`, and `MD`).
    pub const V25_WRITABLE: u16 = WRITABLE | F0 | F1;
}

/// General-purpose 16-bit register indices matching ModR/M encoding.
pub mod reg16 {
    /// Accumulator (`AX` / `AW`).
    pub const AX: usize = 0;
    /// Counter (`CX` / `CW`).
    pub const CX: usize = 1;
    /// Data (`DX` / `DW`).
    pub const DX: usize = 2;
    /// Base (`BX` / `BW`).
    pub const BX: usize = 3;
    /// Stack pointer (`SP`).
    pub const SP: usize = 4;
    /// Base pointer (`BP`).
    pub const BP: usize = 5;
    /// Source index (`SI` / `IX`).
    pub const SI: usize = 6;
    /// Destination index (`DI` / `IY`).
    pub const DI: usize = 7;
}

/// Segment register indices matching ModR/M and prefix encoding.
pub mod seg {
    /// Extra segment (`ES` / `DS1`).
    pub const ES: usize = 0;
    /// Code segment (`CS` / `PS`).
    pub const CS: usize = 1;
    /// Stack segment (`SS`).
    pub const SS: usize = 2;
    /// Data segment (`DS` / `DS0`).
    pub const DS: usize = 3;
}

/// NEC V-series CPU variant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Model {
    /// NEC V20 (uPD70108): 8-bit external data bus, full NEC V-series extended ISA.
    V20,
    /// NEC V30 (uPD70116): 16-bit external data bus, full NEC V-series extended ISA.
    #[default]
    V30,
    /// NEC V33 / V33A (uPD70136): hardwired V30 with full NEC V-series extended ISA.
    V33,
    /// NEC V25 (uPD70320): 8-bit external data bus microcontroller with V30 ISA, internal
    /// RAM/register banks, SFRs, timers, parallel I/O ports, and V25/V35 extended instructions.
    V25,
    /// NEC V35 (uPD70330): 16-bit external data bus microcontroller with V30 ISA, internal
    /// RAM/register banks, SFRs, timers, parallel I/O ports, and V25/V35 extended instructions.
    V35,
    /// NEC V25S (uPD70322): Software Guard V25 microcontroller (`MD=0` Security / decrypted
    /// opcode fetch at reset; `0x63` `BRKN` enters Normal `MD=1` unencrypted mode; `0xF1` `BRKS`
    /// enters Security `MD=0` mode).
    V25S,
    /// NEC V35S (uPD70332): Software Guard V35 microcontroller (`MD=0` Security / decrypted
    /// opcode fetch at reset; `0x63` `BRKN` enters Normal `MD=1` unencrypted mode; `0xF1` `BRKS`
    /// enters Security `MD=0` mode).
    V35S,
    /// NEC V30MZ (Bandai WonderSwan SoC): Intel 80186 ISA without NEC `0x0F` / `0x64..0x67`
    /// extensions, plus WonderSwan `HLT` wake-on-pending-IRQ semantics.
    V30mz,
}

impl Model {
    /// Returns `true` if this model implements NEC V20/V30 extended instructions (`0x0F` bit/BCD/
    /// bitfield/`BRKEM`, `REPC`/`REPNC`, `FPO1`/`FPO2`, and 8080 emulation mode `MD` flag).
    #[inline]
    #[must_use]
    pub const fn has_nec_extensions(self) -> bool {
        !matches!(self, Self::V30mz)
    }

    /// Returns `true` if this model is a NEC V25 or V35 microcontroller (`uPD70320` / `uPD70330` /
    /// `uPD70322` / `uPD70332`) with internal RAM/register banks, `IDB` SFR window, timers,
    /// parallel I/O ports, on-chip interrupt controller, and V25/V35 extended instructions.
    #[inline]
    #[must_use]
    pub const fn is_v25_family(self) -> bool {
        matches!(self, Self::V25 | Self::V35 | Self::V25S | Self::V35S)
    }

    /// Returns `true` if this model is a NEC V25S or V35S Software Guard microcontroller
    /// (`uPD70322` / `uPD70332`) where `MD` selects Security (`0`, decrypted opcodes) vs Normal
    /// (`1`, unencrypted opcodes) mode via `BRKN` (`0x63`) and `BRKS` (`0xF1`).
    #[inline]
    #[must_use]
    pub const fn is_v25_security(self) -> bool {
        matches!(self, Self::V25S | Self::V35S)
    }

    /// Returns `true` if `HLT` wakes when a maskable IRQ is pending even while `IF == 0`
    /// (WonderSwan V30MZ behavior).
    #[inline]
    #[must_use]
    pub const fn hlt_wakes_on_masked_irq(self) -> bool {
        matches!(self, Self::V30mz)
    }
}

/// Memory, I/O, interrupt, DMA, and coprocessor bus interface driven by a [`V30`] CPU.
pub trait Bus {
    /// Read one byte from the 20-bit physical address space.
    fn read_u8(&mut self, addr: u32) -> u8;

    /// Write one byte to the 20-bit physical address space.
    fn write_u8(&mut self, addr: u32, val: u8);

    /// Read a little-endian 16-bit word at `addr` (within a segment, the CPU handles offset
    /// `0xFFFF` wraparound explicitly).
    fn read_u16(&mut self, addr: u32) -> u16 {
        let lo = self.read_u8(addr);
        let hi = self.read_u8((addr + 1) & 0xF_FFFF);
        u16::from_le_bytes([lo, hi])
    }

    /// Write a little-endian 16-bit word at `addr`.
    fn write_u16(&mut self, addr: u32, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.write_u8(addr, lo);
        self.write_u8((addr + 1) & 0xF_FFFF, hi);
    }

    /// Fetch an instruction operand byte (ModR/M, displacement, immediate, far pointer, `0x0F`
    /// secondary opcode byte, or 8080 emulation mode byte) from the 20-bit physical address space.
    ///
    /// Defaults to [`Bus::read_u8`]. Primary native opcode and prefix bytes use
    /// [`Bus::fetch_op_u8`], which defaults to calling this method.
    fn fetch_u8(&mut self, addr: u32) -> u8 {
        self.read_u8(addr)
    }

    /// Fetch a primary native instruction opcode or prefix byte from the 20-bit physical address
    /// space.
    ///
    /// Defaults to [`Bus::fetch_u8`]. Called ONLY for primary native opcodes and prefix bytes
    /// (`0x26`/`0x2E`/`0x36`/`0x3E`/`0x64`/`0x65`/`0xF0`/`0xF2`/`0xF3`). NEC V25/V35 hardware
    /// Software Guard (e.g. Irem M90/M92/M107, Toaplan V25) encrypts only these primary opcode and
    /// prefix bytes; `0x0F` secondary bytes (such as `FINT`/`BTCLR`), ModR/M bytes, displacements,
    /// immediate operands, and 8080 emulation mode (`MD=0`) fetches all remain unencrypted and use
    /// [`Bus::fetch_u8`].
    fn fetch_op_u8(&mut self, addr: u32) -> u8 {
        self.fetch_u8(addr)
    }

    /// Fetch a little-endian 16-bit instruction immediate/displacement at `addr`.
    fn fetch_u16(&mut self, addr: u32) -> u16 {
        let lo = self.fetch_u8(addr);
        let hi = self.fetch_u8((addr + 1) & 0xF_FFFF);
        u16::from_le_bytes([lo, hi])
    }

    /// Read one byte from a V25/V35 on-chip parallel I/O port (`0` = `P0`, `1` = `P1`, `2` = `P2`,
    /// `3` = `PT`). Defaults to `0xFF`.
    fn read_port(&mut self, _port: u8) -> u8 {
        0xFF
    }

    /// Write one byte to a V25/V35 on-chip parallel I/O port (`0` = `P0`, `1` = `P1`, `2` = `P2`).
    /// Defaults to a no-op.
    fn write_port(&mut self, _port: u8, _val: u8) {}

    /// Read one byte from a 16-bit I/O port address. Defaults to `0xFF` (open bus).
    fn in_u8(&mut self, _port: u16) -> u8 {
        0xFF
    }

    /// Write one byte to a 16-bit I/O port address. Defaults to a no-op.
    fn out_u8(&mut self, _port: u16, _val: u8) {}

    /// Read a 16-bit word from `port` (low byte at `port`, high byte at `port + 1`).
    fn in_u16(&mut self, port: u16) -> u16 {
        let lo = self.in_u8(port);
        let hi = self.in_u8(port.wrapping_add(1));
        u16::from_le_bytes([lo, hi])
    }

    /// Write a 16-bit word to `port`.
    fn out_u16(&mut self, port: u16, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.out_u8(port, lo);
        self.out_u8(port.wrapping_add(1), hi);
    }

    /// Non-destructively query whether an external maskable hardware interrupt (`INTR`) is
    /// currently asserted, returning its 8-bit vector number if pending.
    ///
    /// When the CPU accepts the interrupt, it invokes [`Bus::ack_irq`] with the returned vector.
    fn poll_irq(&mut self) -> Option<u8> {
        None
    }

    /// Interrupt-acknowledge (`INTA`) callback invoked when the CPU accepts a maskable IRQ
    /// reported by [`Bus::poll_irq`]. Interrupt controllers (such as an 8259A PIC) or
    /// edge-latched IRQ lines should acknowledge/clear the request here.
    fn ack_irq(&mut self, _vec: u8) {}

    /// Query whether an external non-maskable interrupt (`NMI`) is pending.
    fn poll_nmi(&mut self) -> bool {
        false
    }

    /// Acknowledge callback invoked when the CPU accepts an `NMI` reported by [`Bus::poll_nmi`].
    fn ack_nmi(&mut self) {}

    /// Return and clear any burst DMA stall cycles stolen from the CPU before the next step
    /// (e.g. WonderSwan GDMA/SDMA or Irem M72/M92 sprite/palette DMA).
    fn take_dma_cycles(&mut self) -> u32 {
        0
    }

    /// Level-sensitive external bus `HOLD` pin: while `true`, the CPU idles 1 cycle (`HLDA`)
    /// without executing instructions.
    fn bus_hold(&mut self) -> bool {
        false
    }

    /// NEC `FPO1` (`group = 1`, opcodes `0xD8..=0xDF`) / `FPO2` (`group = 2`, opcodes
    /// `0x66`/`0x67`) coprocessor escape callback. `op` is the 6-bit (`FPO1`) or 4-bit (`FPO2`)
    /// coprocessor sub-opcode, and `ea` is `Some(phys_addr)` for memory operands.
    fn fpo(&mut self, _group: u8, _op: u8, _ea: Option<u32>) {}

    /// Optional 8080 emulation mode hook invoked when `MD == 0` (after `BRKEM`).
    ///
    /// Return `Some(cycles)` if the host handled the 8080 instruction; return `None` to fall back
    /// to the built-in `RETEM` / `CALLN` / `HLT` handler.
    fn step_8080(&mut self, _cpu: &mut V30) -> Option<u32> {
        None
    }

    /// Optional hook queried before executing an `OUT` instruction (`0xE6`/`0xE7`/`0xEE`/`0xEF`).
    /// If `true`, the CPU snapshots up to 8 prefetched bytes at `CS:IP` prior to performing the
    /// port write so self-unmapping ROM bank switches (e.g. WonderSwan `OUT 0xC0, AL; JMP FAR`)
    /// continue executing from the prefetch queue.
    fn should_prefetch_on_out(&self, _port: u16, _is_word: bool, _exec_phys: u32) -> bool {
        false
    }

    /// Optional fast bulk fill for `REP STOS` (`DF == 0`, no segment wraparound). Returns `true`
    /// if `count` elements (bytes when `!word`, little-endian words when `word`) were filled
    /// without observable side effects; `false` falls back to single-iteration stepping.
    fn try_rep_stos(&mut self, _dst_phys: u32, _val: u16, _word: bool, _count: usize) -> bool {
        false
    }

    /// Optional fast bulk copy for `REP MOVS` (`DF == 0`, no segment wraparound). Returns `true`
    /// if `count` elements were copied without observable side effects; `false` falls back to
    /// single-iteration stepping.
    fn try_rep_movs(&mut self, _src_phys: u32, _dst_phys: u32, _word: bool, _count: usize) -> bool {
        false
    }

    /// True if reading or fetching `addr` has no side effect and gives the same value until
    /// this CPU writes to the bus or its run ends: plain ROM, and RAM that nothing else writes
    /// while this CPU runs. A board that answers `true` for any address also promises that its
    /// interrupt, NMI, DMA and hold inputs do not change within a [`V30::run`] while the CPU
    /// only reads such addresses. It lets `run` pass wait loops at once (`spin.rs`); `false`
    /// (the default) keeps every instruction stepped.
    fn read_is_pure(&self, _addr: u32) -> bool {
        false
    }

    /// The `TEST` pin (NEC: `POLL`): true when it is active (low), which ends a `WAIT`. It must
    /// not change by itself during a run.
    fn test_pin(&mut self) -> bool {
        true
    }

    /// Asked by [`I8088::run`] after each instruction: true ends the run there, so that a board
    /// can bring another chip up to the moment of a write. The NEC models do not ask.
    #[inline(always)]
    fn stop_run(&self) -> bool {
        false
    }
}

/// The bus a reference points to: with `dyn-bus`, the CPU runs on `&mut dyn Bus`, so
/// its code is built once rather than once for each bus.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read_u8(&mut self, addr: u32) -> u8 {
        (**self).read_u8(addr)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        (**self).write_u8(addr, val)
    }

    #[inline(always)]
    fn read_u16(&mut self, addr: u32) -> u16 {
        (**self).read_u16(addr)
    }

    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16) {
        (**self).write_u16(addr, val)
    }

    #[inline(always)]
    fn fetch_u8(&mut self, addr: u32) -> u8 {
        (**self).fetch_u8(addr)
    }

    #[inline(always)]
    fn fetch_op_u8(&mut self, addr: u32) -> u8 {
        (**self).fetch_op_u8(addr)
    }

    #[inline(always)]
    fn fetch_u16(&mut self, addr: u32) -> u16 {
        (**self).fetch_u16(addr)
    }

    #[inline(always)]
    fn read_port(&mut self, port: u8) -> u8 {
        (**self).read_port(port)
    }

    #[inline(always)]
    fn write_port(&mut self, port: u8, val: u8) {
        (**self).write_port(port, val)
    }

    #[inline(always)]
    fn in_u8(&mut self, port: u16) -> u8 {
        (**self).in_u8(port)
    }

    #[inline(always)]
    fn out_u8(&mut self, port: u16, val: u8) {
        (**self).out_u8(port, val)
    }

    #[inline(always)]
    fn in_u16(&mut self, port: u16) -> u16 {
        (**self).in_u16(port)
    }

    #[inline(always)]
    fn out_u16(&mut self, port: u16, val: u16) {
        (**self).out_u16(port, val)
    }

    #[inline(always)]
    fn poll_irq(&mut self) -> Option<u8> {
        (**self).poll_irq()
    }

    #[inline(always)]
    fn ack_irq(&mut self, vec: u8) {
        (**self).ack_irq(vec)
    }

    #[inline(always)]
    fn poll_nmi(&mut self) -> bool {
        (**self).poll_nmi()
    }

    #[inline(always)]
    fn ack_nmi(&mut self) {
        (**self).ack_nmi()
    }

    #[inline(always)]
    fn take_dma_cycles(&mut self) -> u32 {
        (**self).take_dma_cycles()
    }

    #[inline(always)]
    fn bus_hold(&mut self) -> bool {
        (**self).bus_hold()
    }

    #[inline(always)]
    fn fpo(&mut self, group: u8, op: u8, ea: Option<u32>) {
        (**self).fpo(group, op, ea)
    }

    #[inline(always)]
    fn step_8080(&mut self, cpu: &mut V30) -> Option<u32> {
        (**self).step_8080(cpu)
    }

    #[inline(always)]
    fn should_prefetch_on_out(&self, port: u16, is_word: bool, exec_phys: u32) -> bool {
        (**self).should_prefetch_on_out(port, is_word, exec_phys)
    }

    #[inline(always)]
    fn try_rep_stos(&mut self, dst_phys: u32, val: u16, word: bool, count: usize) -> bool {
        (**self).try_rep_stos(dst_phys, val, word, count)
    }

    #[inline(always)]
    fn try_rep_movs(&mut self, src_phys: u32, dst_phys: u32, word: bool, count: usize) -> bool {
        (**self).try_rep_movs(src_phys, dst_phys, word, count)
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u32) -> bool {
        (**self).read_is_pure(addr)
    }

    #[inline(always)]
    fn test_pin(&mut self) -> bool {
        (**self).test_pin()
    }
    #[inline(always)]
    fn stop_run(&self) -> bool {
        (**self).stop_run()
    }
}

/// Precomputed `SF | ZF | PF` flags for every 8-bit result `0..=255`.
pub(crate) const SZP8_TABLE: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut f = 0u16;
        if i == 0 {
            f |= flag::ZF;
        }
        if i & 0x80 != 0 {
            f |= flag::SF;
        }
        if (i as u8).count_ones() & 1 == 0 {
            f |= flag::PF;
        }
        table[i] = f;
        i += 1;
    }
    table
};

/// Active `REP` prefix mode for string instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepMode {
    None,
    RepNe,
    RepE,
    RepNc,
    RepC,
}

/// Decoded ModR/M operand location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RmLoc {
    Reg(u8),
    Mem { seg: u8, off: u16 },
}

/// Convenience alias for WonderSwan V30MZ consumers.
pub type V30mz = V30;

/// State of a NEC V20 / V30 / V33 / V25 / V35 / V30MZ 16-bit CPU/MCU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct V30 {
    /// Selected NEC V-series CPU variant.
    model: Model,
    /// General-purpose 16-bit registers (`AX`, `CX`, `DX`, `BX`, `SP`, `BP`, `SI`, `DI`).
    pub gpr: [u16; 8],
    /// Segment registers (`ES`, `CS`, `SS`, `DS`).
    pub sreg: [u16; 4],
    /// Instruction pointer (`IP`).
    pub ip: u16,
    /// Processor status word (`FLAGS`), keeping fixed bits (`0xF002` in native mode).
    pub flags: u16,
    /// True while halted by `HLT` or `STOP` waiting for an interrupt.
    pub halted: bool,
    /// Interrupt-inhibition shadow (set after `STI`, `MOV SS`, `POP SS`).
    pub irq_inhibit: bool,
    /// Internal edge-triggered NMI latch set by [`V30::raise_nmi`].
    pub nmi_pending: bool,
    /// Total CPU cycles executed since creation/reset.
    cycles: u64,
    /// Snapshot of up to 8 prefetched instruction bytes captured when [`Bus::should_prefetch_on_out`]
    /// returns `true`.
    prefetch: [u8; 8],
    prefetch_cs: u16,
    prefetch_ip: u16,
    prefetch_pos: u8,
    prefetch_len: u8,
    /// NEC V20/V30/V33 prefetch queue: bytes held (negative: fetched beyond it), as MAME's
    /// `m_prefetch_count`.
    pf_count: i32,
    /// The queue is emptied after the instruction (a jump, call, return or interrupt).
    pf_reset: bool,
    /// String opcode of a NEC `REP` stopped at the end of a run (0: none), resumed next step.
    rep_op: u8,
    /// That `REP`'s mode (`RepMode` as 1..=4).
    rep_mode: u8,
    /// That `REP`'s segment override plus one (0: none).
    rep_seg: u8,
    /// Where that `REP` resumes: the offset after its string opcode.
    rep_ip: u16,
    /// Instruction bytes fetched by the instruction now running.
    fetched: u32,
    /// Operand the last ModR/M byte named, for the clock counts.
    t_loc: RmLoc,
    /// The last ModR/M byte's `reg` field.
    t_reg: u8,
    /// A conditional branch or loop of this instruction was taken.
    t_taken: bool,
    /// Shift or ENTER count as the instruction gave it.
    t_count: u32,
    /// Port or direct address of this instruction.
    t_addr: u16,
    /// Second opcode byte after `0x0F`.
    t_op2: u8,
    /// Clocks of interrupts this instruction raised.
    t_int: u32,
    /// This instruction was a `POLL` whose pin was not active.
    t_polled: bool,
    /// On-chip NEC V25 / V35 microcontroller peripheral state (internal RAM, SFRs, timers, INTC).
    pub(crate) v25: v25::V25State,
    /// Cached physical base of the 512-byte V25/V35 Internal Data Area (`IDB:E00`), or
    /// `0x2000_0000` (outside the 20-bit address space) on non-V25 models.
    pub(crate) ida_window: u32,
    /// Cached `flag::MD` on models that support 8080 emulation mode, or `0` on V25S/V35S/V30MZ.
    emul_8080_mask: u16,
    /// Cached `model.is_v25_security()` for fast opcode fetch dispatch.
    is_v25s: bool,
    /// The last loop that was not a wait (`spin`).
    spin: spin::SpinCache,
}

impl Default for V30 {
    fn default() -> Self {
        Self::new()
    }
}

impl V30 {
    /// Create a new NEC V30 (`Model::V30`) in hardware power-on reset state
    /// (`CS = 0xFFFF`, `IP = 0x0000`, `FLAGS = 0xF002`).
    #[must_use]
    pub const fn new() -> Self {
        Self::with_model(Model::V30)
    }

    /// Create a new NEC V25 (`Model::V25`) microcontroller in hardware power-on reset state.
    #[must_use]
    pub const fn v25() -> Self {
        Self::with_model(Model::V25)
    }

    /// Create a new NEC V35 (`Model::V35`) microcontroller in hardware power-on reset state.
    #[must_use]
    pub const fn v35() -> Self {
        Self::with_model(Model::V35)
    }

    /// Create a new NEC V25S (`Model::V25S`) Software Guard microcontroller at reset (`MD=0`).
    #[must_use]
    pub const fn v25s() -> Self {
        Self::with_model(Model::V25S)
    }

    /// Create a new NEC V35S (`Model::V35S`) Software Guard microcontroller at reset (`MD=0`).
    #[must_use]
    pub const fn v35s() -> Self {
        Self::with_model(Model::V35S)
    }

    /// Create a new NEC V30MZ (`Model::V30mz`) in hardware power-on reset state.
    #[must_use]
    pub const fn v30mz() -> Self {
        Self::with_model(Model::V30mz)
    }

    /// Create a new CPU of the specified [`Model`] in hardware power-on reset state
    /// (`CS = 0xFFFF`, `IP = 0x0000`, `FLAGS = 0xF002`).
    #[must_use]
    pub const fn with_model(model: Model) -> Self {
        let v25 = v25::V25State::new();
        let ida_window = if model.is_v25_family() { v25.ida_base() } else { 0x2000_0000 };
        let emul_8080_mask =
            if !model.is_v25_security() && model.has_nec_extensions() { flag::MD } else { 0 };
        let is_v25s = model.is_v25_security();
        Self {
            model,
            gpr: [0; 8],
            sreg: [0, 0xFFFF, 0, 0],
            ip: 0x0000,
            flags: if is_v25s { flag::FIXED_ONE_NON_MD } else { flag::FIXED_ONE },
            halted: false,
            irq_inhibit: false,
            nmi_pending: false,
            cycles: 0,
            prefetch: [0; 8],
            prefetch_cs: 0,
            prefetch_ip: 0,
            prefetch_pos: 0,
            prefetch_len: 0,
            pf_count: 0,
            pf_reset: false,
            rep_op: 0,
            rep_mode: 0,
            rep_seg: 0,
            rep_ip: 0,
            fetched: 0,
            t_loc: RmLoc::Reg(0),
            t_reg: 0,
            t_taken: false,
            t_count: 0,
            t_addr: 0,
            t_op2: 0,
            t_int: 0,
            t_polled: false,
            v25,
            ida_window,
            emul_8080_mask,
            is_v25s,
            spin: spin::SpinCache::NONE,
        }
    }

    #[inline]
    pub(crate) fn refresh_model_caches(&mut self) {
        self.ida_window =
            if self.model.is_v25_family() { self.v25.ida_base() } else { 0x2000_0000 };
        self.emul_8080_mask = if !self.model.is_v25_security() && self.model.has_nec_extensions() {
            flag::MD
        } else {
            0
        };
        self.is_v25s = self.model.is_v25_security();
    }

    /// Returns the configured CPU [`Model`].
    #[inline]
    #[must_use]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Changes the CPU [`Model`].
    #[inline]
    pub fn set_model(&mut self, model: Model) {
        self.model = model;
        if !model.has_nec_extensions() {
            self.flags |= flag::MD;
        }
        self.refresh_model_caches();
    }

    /// Returns the total number of CPU cycles elapsed since creation or [`V30::reset`].
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Returns `true` if the CPU is currently in 8080 emulation mode (`MD == 0` on non-V25S/V35S).
    #[inline(always)]
    #[must_use]
    pub const fn is_8080_mode(&self) -> bool {
        (self.flags & self.emul_8080_mask) != self.emul_8080_mask
    }

    /// Latches an edge-triggered non-maskable interrupt (`NMI`) to be serviced on the next step.
    #[inline]
    pub fn raise_nmi(&mut self) {
        self.nmi_pending = true;
    }

    /// Clear any buffered instruction-prefetch snapshot (e.g. on savestate load).
    #[inline]
    pub fn clear_prefetch(&mut self) {
        self.prefetch = [0; 8];
        self.prefetch_cs = 0;
        self.prefetch_ip = 0;
        self.prefetch_pos = 0;
        self.prefetch_len = 0;
    }

    /// Reset CPU registers to hardware power-on defaults (preserving the selected [`Model`]).
    pub fn reset(&mut self) {
        *self = Self::with_model(self.model);
    }

    /// Read an 8-bit general-purpose register (`0..=3` = `AL..BL`, `4..=7` = `AH..BH`).
    #[inline]
    #[must_use]
    pub fn r8(&self, idx: usize) -> u8 {
        let word = self.gpr[idx & 3];
        if idx & 4 == 0 { word as u8 } else { (word >> 8) as u8 }
    }

    /// Write an 8-bit general-purpose register.
    #[inline]
    pub fn set_r8(&mut self, idx: usize, val: u8) {
        let r = &mut self.gpr[idx & 3];
        if idx & 4 == 0 {
            *r = (*r & 0xFF00) | u16::from(val);
        } else {
            *r = (*r & 0x00FF) | (u16::from(val) << 8);
        }
    }

    /// Read a 16-bit general-purpose register.
    #[inline]
    #[must_use]
    pub fn r16(&self, idx: usize) -> u16 {
        self.gpr[idx & 7]
    }

    /// Write a 16-bit general-purpose register.
    #[inline]
    pub fn set_r16(&mut self, idx: usize, val: u16) {
        self.gpr[idx & 7] = val;
    }

    /// Set `FLAGS` as performed by `POPF`, preserving fixed bits and the current `MD` mode bit
    /// (and `RB2..RB0` / `IBRK` on NEC V25/V35).
    #[inline]
    pub fn set_flags(&mut self, val: u16) {
        if self.model.is_v25_family() {
            let keep = self.flags & (flag::MD | flag::RB_MASK | flag::IBRK);
            self.flags = (val & flag::V25_WRITABLE) | keep;
        } else {
            let md = if self.model.has_nec_extensions() { self.flags & flag::MD } else { flag::MD };
            self.flags = (val & flag::WRITABLE) | flag::FIXED_ONE_NON_MD | md;
        }
    }

    /// Set `FLAGS` as performed by `IRET` or `RETEM`, restoring `MD` on NEC V20/V30/V33/V25/V35
    /// (while preserving `RB2..RB0` on V25/V35).
    #[inline]
    pub fn set_flags_iret(&mut self, val: u16) {
        if self.model.is_v25_family() {
            let rb = self.flags & flag::RB_MASK;
            self.flags = (val & (flag::V25_WRITABLE | flag::IBRK | flag::MD)) | rb;
        } else if self.model.has_nec_extensions() {
            self.flags = (val & (flag::WRITABLE | flag::MD)) | flag::FIXED_ONE_NON_MD;
        } else {
            self.flags = (val & flag::WRITABLE) | flag::FIXED_ONE;
        }
    }

    /// Test whether a flag bit is set.
    #[inline]
    #[must_use]
    pub fn has_flag(&self, bit: u16) -> bool {
        self.flags & bit != 0
    }

    /// Set or clear a single flag bit.
    #[inline]
    pub fn put_flag(&mut self, bit: u16, set: bool) {
        if set {
            self.flags |= bit;
        } else {
            self.flags &= !bit;
        }
    }

    /// Compute the 20-bit physical address `((seg << 4) + off) & 0xFFFFF`.
    #[inline]
    #[must_use]
    pub const fn phys(seg_val: u16, off: u16) -> u32 {
        (((seg_val as u32) << 4) + (off as u32)) & 0xF_FFFF
    }

    #[inline]
    pub(crate) fn mem_read_u8<B: Bus>(&self, bus: &mut B, s: usize, off: u16) -> u8 {
        let phys = Self::phys(self.sreg[s], off);
        if (phys & 0xF_FE00) == self.ida_window {
            self.v25_read_ida_u8(bus, phys)
        } else {
            bus.read_u8(phys)
        }
    }

    #[inline]
    pub(crate) fn mem_write_u8<B: Bus>(&mut self, bus: &mut B, s: usize, off: u16, val: u8) {
        let phys = Self::phys(self.sreg[s], off);
        if (phys & 0xF_FE00) == self.ida_window {
            self.v25_write_ida_u8(bus, phys, val);
        } else {
            bus.write_u8(phys, val);
        }
    }

    #[inline]
    pub(crate) fn mem_read_u16<B: Bus>(&self, bus: &mut B, s: usize, off: u16) -> u16 {
        if off == 0xFFFF {
            let lo = self.mem_read_u8(bus, s, 0xFFFF);
            let hi = self.mem_read_u8(bus, s, 0x0000);
            u16::from_le_bytes([lo, hi])
        } else {
            let phys = Self::phys(self.sreg[s], off);
            if phys.wrapping_sub(self.ida_window.wrapping_sub(1)) <= 0x200 {
                let phys_hi = (phys + 1) & 0xF_FFFF;
                let lo = self.v25_read_phys_u8(bus, phys);
                let hi = self.v25_read_phys_u8(bus, phys_hi);
                return u16::from_le_bytes([lo, hi]);
            }
            bus.read_u16(phys)
        }
    }

    #[inline]
    pub(crate) fn mem_write_u16<B: Bus>(&mut self, bus: &mut B, s: usize, off: u16, val: u16) {
        if off == 0xFFFF {
            let [lo, hi] = val.to_le_bytes();
            self.mem_write_u8(bus, s, 0xFFFF, lo);
            self.mem_write_u8(bus, s, 0x0000, hi);
        } else {
            let phys = Self::phys(self.sreg[s], off);
            if phys.wrapping_sub(self.ida_window.wrapping_sub(1)) <= 0x200 {
                let phys_hi = (phys + 1) & 0xF_FFFF;
                let [lo, hi] = val.to_le_bytes();
                self.v25_write_phys_u8(bus, phys, lo);
                self.v25_write_phys_u8(bus, phys_hi, hi);
                return;
            }
            bus.write_u16(phys, val);
        }
    }

    #[cold]
    fn fetch_prefetch_byte(&mut self) -> Option<u8> {
        if self.sreg[seg::CS] == self.prefetch_cs && self.ip == self.prefetch_ip {
            let v = self.prefetch[usize::from(self.prefetch_pos)];
            self.prefetch_pos += 1;
            self.prefetch_ip = self.prefetch_ip.wrapping_add(1);
            self.ip = self.ip.wrapping_add(1);
            if self.prefetch_pos >= self.prefetch_len {
                self.clear_prefetch();
            }
            return Some(v);
        }
        self.clear_prefetch();
        None
    }

    #[cold]
    fn fetch_u16_cold<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let lo = self.fetch_u8(bus);
        let hi = self.fetch_u8(bus);
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    pub(crate) fn fetch_op_u8<B: Bus>(&mut self, bus: &mut B) -> u8 {
        self.fetched = self.fetched.wrapping_add(1);
        if self.prefetch_len != 0
            && let Some(v) = self.fetch_prefetch_byte()
        {
            return v;
        }
        let phys = Self::phys(self.sreg[seg::CS], self.ip);
        let v = if self.is_v25s && (self.flags & flag::MD) != 0 {
            bus.fetch_u8(phys)
        } else {
            bus.fetch_op_u8(phys)
        };
        self.ip = self.ip.wrapping_add(1);
        v
    }

    #[inline(always)]
    pub(crate) fn fetch_u8<B: Bus>(&mut self, bus: &mut B) -> u8 {
        self.fetched = self.fetched.wrapping_add(1);
        if self.prefetch_len != 0
            && let Some(v) = self.fetch_prefetch_byte()
        {
            return v;
        }
        let v = bus.fetch_u8(Self::phys(self.sreg[seg::CS], self.ip));
        self.ip = self.ip.wrapping_add(1);
        v
    }

    #[inline(always)]
    pub(crate) fn fetch_u16<B: Bus>(&mut self, bus: &mut B) -> u16 {
        if self.prefetch_len != 0 || self.ip == 0xFFFF {
            return self.fetch_u16_cold(bus);
        }
        self.fetched = self.fetched.wrapping_add(2);
        let v = bus.fetch_u16(Self::phys(self.sreg[seg::CS], self.ip));
        self.ip = self.ip.wrapping_add(2);
        v
    }

    /// Snapshot up to 8 bytes of the instruction prefetch queue when [`Bus::should_prefetch_on_out`]
    /// indicates the `OUT` port write unmaps the currently executing code bank.
    #[inline]
    pub(crate) fn maybe_capture_prefetch<B: Bus>(&mut self, bus: &mut B, port: u16, is_word: bool) {
        let exec_phys = Self::phys(self.sreg[seg::CS], self.ip);
        if bus.should_prefetch_on_out(port, is_word, exec_phys) {
            self.capture_prefetch_cold(bus);
        }
    }

    #[cold]
    fn capture_prefetch_cold<B: Bus>(&mut self, bus: &mut B) {
        let cs = self.sreg[seg::CS];
        let ip = self.ip;
        for (i, slot) in self.prefetch.iter_mut().enumerate() {
            *slot = bus.fetch_u8(Self::phys(cs, ip.wrapping_add(i as u16)));
        }
        self.prefetch_cs = cs;
        self.prefetch_ip = ip;
        self.prefetch_pos = 0;
        self.prefetch_len = 8;
    }

    #[inline]
    pub(crate) fn push<B: Bus>(&mut self, bus: &mut B, val: u16) {
        self.gpr[reg16::SP] = self.gpr[reg16::SP].wrapping_sub(2);
        self.mem_write_u16(bus, seg::SS, self.gpr[reg16::SP], val);
    }

    #[inline]
    pub(crate) fn pop<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let sp = self.gpr[reg16::SP];
        let v = self.mem_read_u16(bus, seg::SS, sp);
        self.gpr[reg16::SP] = sp.wrapping_add(2);
        v
    }

    /// Dispatch a software or hardware interrupt vector `vec` (`0..=255`).
    ///
    /// On NEC V20/V30/V33/V25, sets `MD = 1` so interrupt handlers execute in native mode even if
    /// triggered during 8080 emulation mode. Returns the interrupt entry cycle cost.
    pub fn interrupt<B: Bus>(&mut self, bus: &mut B, vec: u8) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.interrupt_body(&mut bus, vec)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.interrupt_body(bus, vec)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn interrupt_body<B: Bus>(&mut self, bus: &mut B, vec: u8) -> u32 {
        self.halted = false;
        self.v25.stopped = false;
        self.push(bus, self.flags);
        self.push(bus, self.sreg[seg::CS]);
        self.push(bus, self.ip);
        if self.model.is_v25_security() {
            self.flags &= !(flag::IF | flag::TF | flag::MD);
        } else {
            self.flags = (self.flags & !(flag::IF | flag::TF)) | flag::MD;
        }
        let ivt_addr = u32::from(vec) * 4;
        self.ip = bus.read_u16(ivt_addr);
        self.sreg[seg::CS] = bus.read_u16(ivt_addr + 2);
        self.rep_op = 0;
        match self.nec_col() {
            Some(col) => {
                // MAME `nec_interrupt`: only its `PUSHF` costs clocks; the queue is emptied.
                let c = [12, 8, 3][col];
                self.pf_reset = true;
                self.t_int += c;
                c
            }
            None => 32,
        }
    }

    /// Execute NEC `RETEM` (return from 8080 emulation mode, popping `IP`, `CS`, and `FLAGS`
    /// including the `MD` flag). Returns the cycle cost.
    pub fn retem<B: Bus>(&mut self, bus: &mut B) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.retem_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.retem_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn retem_body<B: Bus>(&mut self, bus: &mut B) -> u32 {
        self.ip = self.pop(bus);
        self.sreg[seg::CS] = self.pop(bus);
        let f = self.pop(bus);
        self.set_flags_iret(f);
        12
    }

    /// Execute NEC `CALLN imm8` (call native interrupt handler `vec` from 8080 emulation mode,
    /// saving `FLAGS` with `MD = 0` and entering native mode with `MD = 1`). Returns the cycle cost.
    pub fn calln<B: Bus>(&mut self, bus: &mut B, vec: u8) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.calln_body(&mut bus, vec)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.calln_body(bus, vec)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn calln_body<B: Bus>(&mut self, bus: &mut B, vec: u8) -> u32 {
        self.interrupt(bus, vec);
        38
    }

    /// Execute one instruction (or service a pending DMA stall / bus hold / interrupt / idle
    /// while halted) and return the number of CPU cycles elapsed.
    ///
    /// On the V20, V30 and V33 an interrupt is taken together with the first instruction of its
    /// handler, and a `REP` string instruction runs to its end, as MAME's `execute_run` does with
    /// time to spare.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_body<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let ran = self.step_inner(bus, 0, u32::MAX);
        if self.model.is_v25_family() {
            self.v25_tick_timers(ran);
        }
        self.cycles = self.cycles.wrapping_add(u64::from(ran));
        ran
    }

    /// Execute one instruction, allowing `REP MOVS`/`REP STOS` to batch multiple iterations
    /// strictly within `rep_budget` cycles when the bus confirms no side effects occur.
    ///
    /// On the V20, V30 and V33, `rep_budget` is the time left (0: unlimited): a `REP` string
    /// instruction stops when it is used up and goes on at the next step, as in [`V30::run`].
    pub fn step_batched<B: Bus>(&mut self, bus: &mut B, rep_budget: u32) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_batched_body(&mut bus, rep_budget)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_batched_body(bus, rep_budget)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_batched_body<B: Bus>(&mut self, bus: &mut B, rep_budget: u32) -> u32 {
        let left = if rep_budget == 0 { u32::MAX } else { rep_budget };
        let ran = self.step_inner(bus, rep_budget, left);
        if self.model.is_v25_family() {
            self.v25_tick_timers(ran);
        }
        self.cycles = self.cycles.wrapping_add(u64::from(ran));
        ran
    }

    /// Execute instructions until at least `budget` CPU cycles have elapsed, returning the actual
    /// number of cycles executed.
    ///
    /// On the V20, V30 and V33 this is MAME's `execute_run` with `budget` as its count: a `REP`
    /// string instruction stops when the count runs out and goes on in the next run, and `HLT`
    /// (or a halted CPU) uses up the rest of the run.
    pub fn run<B: Bus>(&mut self, bus: &mut B, budget: u32) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, budget)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, budget)
    }

    #[inline(never)]
    fn run_body<B: Bus>(&mut self, bus: &mut B, budget: u32) -> u32 {
        let mut spent = 0u32;
        if self.nec_col().is_some() {
            while spent < budget {
                let ip = self.ip;
                let ran = self.step_inner(bus, 0, budget - spent);
                self.cycles = self.cycles.wrapping_add(u64::from(ran));
                spent = spent.saturating_add(ran);
                if spent < budget && self.jumped_back(ip) {
                    spent += self.spin(bus, spin::RunMode::Nec, budget - spent);
                }
            }
            return spent;
        }
        if self.model.is_v25_family() {
            while spent < budget {
                if self.halted && !self.irq_inhibit {
                    let dma = bus.take_dma_cycles();
                    if dma != 0 {
                        self.v25_tick_timers(dma);
                        self.cycles = self.cycles.wrapping_add(u64::from(dma));
                        spent = spent.saturating_add(dma);
                        continue;
                    }
                    if !bus.bus_hold()
                        && !self.nmi_pending
                        && !bus.poll_nmi()
                        && !(self.has_flag(flag::IF)
                            && (bus.poll_irq().is_some() || self.v25.irq_ready_mask != 0))
                    {
                        let rem = budget - spent;
                        let skip = if self.v25.stopped || !self.v25.timers_active {
                            rem
                        } else {
                            rem.min(self.v25.next_timer_event.saturating_sub(self.v25.timer_accum))
                                .max(1)
                        };
                        self.v25_tick_timers(skip);
                        self.cycles = self.cycles.wrapping_add(u64::from(skip));
                        spent = spent.saturating_add(skip);
                        continue;
                    }
                }
                let ip = self.ip;
                let ran = self.step_inner(bus, 0, u32::MAX);
                self.v25_tick_timers(ran);
                self.cycles = self.cycles.wrapping_add(u64::from(ran));
                spent = spent.saturating_add(ran);
                if spent < budget && self.jumped_back(ip) {
                    spent += self.spin(bus, spin::RunMode::V25, budget - spent);
                }
            }
            return spent;
        }
        while spent < budget {
            let ip = self.ip;
            let ran = self.step_inner(bus, 0, u32::MAX);
            self.cycles = self.cycles.wrapping_add(u64::from(ran));
            spent = spent.saturating_add(ran);
            if spent < budget && self.jumped_back(ip) {
                spent += self.spin(bus, spin::RunMode::Plain, budget - spent);
            }
        }
        spent
    }

    /// One step of [`V30::run`] with `left` clocks left in the run: the same instruction (or `REP`
    /// part, interrupt or halted span) that `run` would take next, for a developer trace that
    /// writes a line before each.
    pub fn run_one<B: Bus>(&mut self, bus: &mut B, left: u32) -> u32 {
        if self.nec_col().is_none() {
            return self.step(bus);
        }
        let ran = self.step_inner(bus, 0, left);
        self.cycles = self.cycles.wrapping_add(u64::from(ran));
        ran
    }

    /// Takes a pending interrupt, if one may be taken now, and returns its clocks.
    #[inline(always)]
    fn dispatch_interrupt<B: Bus>(&mut self, bus: &mut B) -> Option<u32> {
        if self.nmi_pending {
            self.nmi_pending = false;
            return Some(self.interrupt(bus, 2));
        }
        if bus.poll_nmi() {
            bus.ack_nmi();
            return Some(self.interrupt(bus, 2));
        }
        if self.has_flag(flag::IF) {
            if let Some(vec) = bus.poll_irq() {
                bus.ack_irq(vec);
                return Some(self.interrupt(bus, vec));
            }
            if self.model.is_v25_family()
                && let Some((irq, prio, bank_switch)) = self.v25_poll_pending_irq()
            {
                return Some(self.v25_service_irq(bus, irq, prio, bank_switch));
            }
        } else if (self.model.hlt_wakes_on_masked_irq() || self.nec_col().is_some())
            && self.halted
            && bus.poll_irq().is_some()
        {
            // On WonderSwan V30MZ, any enabled pending interrupt wakes the CPU from HLT
            // even when IF == 0 (resuming without acknowledging or entering the ISR); so does
            // an asserted INT line on the V20/V30/V33 (MAME `set_int_line`).
            self.halted = false;
        }
        None
    }

    #[cold]
    fn step_8080_cold<B: Bus>(&mut self, bus: &mut B, irq: u32) -> u32 {
        if let Some(c) = bus.step_8080(self) {
            return irq + c;
        }
        irq + self.exec_8080_fallback(bus)
    }

    #[cold]
    fn trap_int1_cold<B: Bus>(&mut self, bus: &mut B, cycles: u32) -> u32 {
        cycles + self.interrupt(bus, 1)
    }

    /// One step; `left` is the time left in the run on the V20/V30/V33 (`u32::MAX`: unlimited).
    #[inline(always)]
    fn step_inner<B: Bus>(&mut self, bus: &mut B, rep_budget: u32, left: u32) -> u32 {
        let dma = bus.take_dma_cycles();
        if dma != 0 {
            return dma;
        }
        if bus.bus_hold() {
            return 1;
        }

        // Check interrupts unless inhibited by the previous instruction (STI / MOV SS / POP SS).
        let inhibit = self.irq_inhibit;
        self.irq_inhibit = false;

        let col = self.nec_col();
        let mut irq = 0;
        if !inhibit && let Some(c) = self.dispatch_interrupt(bus) {
            if col.is_none() {
                return c;
            }
            irq = c;
        }

        if self.halted {
            return match col {
                Some(_) if left != u32::MAX => left.max(1),
                _ => 1,
            };
        }

        if self.is_8080_mode() {
            return self.step_8080_cold(bus, irq);
        }

        let tf_before = self.has_flag(flag::TF);
        let cycles = match col {
            Some(col) => self.nec_step(bus, col, irq, left),
            None => {
                let budget = if tf_before { 0 } else { rep_budget };
                self.exec_instruction(bus, budget, i64::MAX)
            }
        };

        // Single-step trap (INT 1) fires after an instruction if TF was set
        // before it and interrupts are not inhibited by MOV SS / POP SS / STI.
        if tf_before && !self.irq_inhibit && self.has_flag(flag::TF) {
            return self.trap_int1_cold(bus, cycles);
        }
        cycles
    }

    /// One V20/V30/V33 instruction with MAME's clocks and prefetch queue (`nec.cpp`
    /// `execute_run`): `irq` is the clocks of an interrupt just taken, `left` the time left in
    /// the run before it. Returns all clocks, `irq` included.
    #[inline(always)]
    fn nec_step<B: Bus>(&mut self, bus: &mut B, col: usize, irq: u32, left: u32) -> u32 {
        let icount = if left == u32::MAX { i64::MAX } else { i64::from(left) - i64::from(irq) };
        self.fetched = 0;
        let cycles = if self.rep_op != 0 {
            self.nec_rep_resume(bus, col, icount)
        } else {
            self.exec_instruction(bus, 0, icount)
        };
        let extra = self.nec_prefetch(col, cycles);
        if (self.halted || std::mem::take(&mut self.t_polled)) && left != u32::MAX {
            // `HLT` ends the run (`m_icount = 0`); the queue is still charged after it. So does a
            // `POLL` that waits, as its pin does not change during a run.
            return left.max(irq + cycles) + extra;
        }
        irq + cycles + extra
    }
}

#[cfg(test)]
mod tests {
    use forge_state::{StateIo, Stateful};

    use super::*;

    struct FlatBus {
        ram: Vec<u8>,
        ports: [u8; 256],
        pending_irq: Option<u8>,
        acked_irqs: Vec<u8>,
        pending_nmi: bool,
        acked_nmis: u32,
        dma_stall: u32,
        hold: bool,
        fpo_log: Vec<(u8, u8, Option<u32>)>,
        test: bool,
    }

    impl FlatBus {
        fn new() -> Self {
            Self {
                ram: vec![0; 1 << 20],
                ports: [0; 256],
                pending_irq: None,
                acked_irqs: Vec::new(),
                pending_nmi: false,
                acked_nmis: 0,
                dma_stall: 0,
                hold: false,
                fpo_log: Vec::new(),
                test: true,
            }
        }

        fn load(&mut self, addr: u32, bytes: &[u8]) {
            let a = addr as usize;
            self.ram[a..a + bytes.len()].copy_from_slice(bytes);
        }
    }

    impl Bus for FlatBus {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.ram[(addr & 0xF_FFFF) as usize]
        }

        fn write_u8(&mut self, addr: u32, val: u8) {
            self.ram[(addr & 0xF_FFFF) as usize] = val;
        }

        fn in_u8(&mut self, port: u16) -> u8 {
            self.ports[(port & 0xFF) as usize]
        }

        fn out_u8(&mut self, port: u16, val: u8) {
            self.ports[(port & 0xFF) as usize] = val;
        }

        fn poll_irq(&mut self) -> Option<u8> {
            self.pending_irq
        }

        fn ack_irq(&mut self, vec: u8) {
            self.pending_irq = None;
            self.acked_irqs.push(vec);
        }

        fn poll_nmi(&mut self) -> bool {
            self.pending_nmi
        }

        fn test_pin(&mut self) -> bool {
            self.test
        }

        fn ack_nmi(&mut self) {
            self.pending_nmi = false;
            self.acked_nmis += 1;
        }

        fn take_dma_cycles(&mut self) -> u32 {
            core::mem::take(&mut self.dma_stall)
        }

        fn bus_hold(&mut self) -> bool {
            self.hold
        }

        fn fpo(&mut self, group: u8, op: u8, ea: Option<u32>) {
            self.fpo_log.push((group, op, ea));
        }
    }

    #[test]
    fn reset_state_matches_v30_power_on_defaults() {
        let cpu = V30::new();
        assert_eq!(cpu.model(), Model::V30);
        assert_eq!(cpu.sreg[seg::CS], 0xFFFF);
        assert_eq!(cpu.ip, 0x0000);
        assert_eq!(cpu.flags, 0xF002);
        assert!(cpu.has_flag(flag::MD));
        assert!(!cpu.is_8080_mode());
    }

    #[test]
    fn poll_waits_until_the_test_pin_is_active() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        bus.load(0, &[0x9B, 0x40]); // POLL; INC AX
        bus.test = false;
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!((cpu.ip, cpu.gpr[reg16::AX]), (0, 0));
        bus.test = true;
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!((cpu.ip, cpu.gpr[reg16::AX]), (2, 1));
    }

    #[test]
    fn push_sp_pushes_original_pre_decrement_sp_like_80186() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::SS] = 0;
        cpu.gpr[reg16::SP] = 0x1000;
        bus.load(0, &[0x54]); // PUSH SP
        cpu.step(&mut bus);
        assert_eq!(cpu.gpr[reg16::SP], 0x0FFE);
        assert_eq!(bus.read_u16(0x0FFE), 0x1000);
    }

    #[test]
    fn shift_count_is_masked_to_five_bits() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        cpu.set_r16(reg16::AX, 0x0001);
        cpu.set_r8(1, 33); // CL = 33 -> masked to 1
        bus.load(0, &[0xD3, 0xE0]); // SHL AX, CL
        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::AX), 0x0002);
    }

    #[test]
    fn imul_three_operand_and_push_imm_work_as_80186() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::SS] = 0;
        cpu.gpr[reg16::SP] = 0x2000;
        cpu.set_r16(reg16::BX, (-7i16) as u16);
        // IMUL AX, BX, 6 ; PUSH -2 ; POP CX
        bus.load(0, &[0x6B, 0xC3, 0x06, 0x6A, 0xFE, 0x59]);
        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::AX) as i16, -42);
        assert!(!cpu.has_flag(flag::OF));
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::CX), 0xFFFE);
    }

    #[test]
    fn div_by_zero_triggers_interrupt_zero() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::SS] = 0;
        cpu.ip = 0x0100;
        cpu.gpr[reg16::SP] = 0x1000;
        bus.write_u16(0, 0x0200);
        bus.write_u16(2, 0x0000);
        cpu.set_r16(reg16::AX, 100);
        cpu.set_r8(1, 0); // CL = 0
        bus.load(0x0100, &[0xF6, 0xF1]); // DIV CL
        cpu.step(&mut bus);
        assert_eq!(cpu.ip, 0x0200);
        assert_eq!(cpu.sreg[seg::CS], 0x0000);
        assert!(!cpu.has_flag(flag::IF));
    }

    #[test]
    fn rep_movsw_copies_memory_and_stops_when_cx_reaches_zero() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::DS] = 0;
        cpu.sreg[seg::ES] = 0;
        cpu.gpr[reg16::SI] = 0x0100;
        cpu.gpr[reg16::DI] = 0x0200;
        cpu.gpr[reg16::CX] = 3;
        bus.load(0x0100, &[1, 2, 3, 4, 5, 6]);
        bus.load(0, &[0xF3, 0xA5]); // REP MOVSW
        // The V30 runs the whole REP in one step when time is not limited.
        cpu.step(&mut bus);
        assert_eq!(cpu.gpr[reg16::CX], 0);
        assert_eq!(cpu.ip, 2);
        assert_eq!(&bus.ram[0x0200..0x0206], &[1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn sti_inhibits_hardware_interrupt_for_one_instruction_and_acks_irq() {
        let mut bus = FlatBus::new();
        // The V30MZ; the V20/V30/V33 take the interrupt right after `EI` (MAME `i_ei`).
        let mut cpu = V30::v30mz();
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::SS] = 0;
        cpu.gpr[reg16::SP] = 0x1000;
        bus.write_u16(8 * 4, 0x0400);
        bus.write_u16(8 * 4 + 2, 0x0000);
        // STI ; INC AX ; NOP
        bus.load(0, &[0xFB, 0x40, 0x90]);
        cpu.step(&mut bus); // STI
        bus.pending_irq = Some(8);
        cpu.step(&mut bus); // INC AX must execute before IRQ 8
        assert_eq!(cpu.r16(reg16::AX), 1);
        assert_eq!(cpu.ip, 2);
        assert!(bus.acked_irqs.is_empty());
        cpu.step(&mut bus); // IRQ 8 now fires and is acknowledged
        assert_eq!(cpu.ip, 0x0400);
        assert_eq!(bus.acked_irqs, vec![8]);
    }

    #[test]
    fn nmi_and_dma_and_bus_hold_work_cleanly() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::SS] = 0;
        cpu.gpr[reg16::SP] = 0x1000;
        bus.write_u16(2 * 4, 0x0600); // NMI vector 2 -> 0000:0600
        bus.load(0, &[0x40, 0x40]); // INC AX; INC AX

        // DMA stall steals 17 cycles without executing INC AX.
        bus.dma_stall = 17;
        assert_eq!(cpu.step(&mut bus), 17);
        assert_eq!(cpu.ip, 0);
        assert_eq!(cpu.r16(reg16::AX), 0);

        // Bus HOLD stalls 1 cycle per step.
        bus.hold = true;
        assert_eq!(cpu.step(&mut bus), 1);
        assert_eq!(cpu.ip, 0);
        bus.hold = false;

        // NMI fires even with IF == 0 and acknowledges.
        assert!(!cpu.has_flag(flag::IF));
        bus.pending_nmi = true;
        cpu.step(&mut bus);
        // The V30 runs the handler's first instruction (ADD [BW+IX],AL) with the NMI.
        assert_eq!(cpu.ip, 0x0602);
        assert_eq!(bus.acked_nmis, 1);
    }

    #[test]
    fn pusha_popa_and_enter_leave_preserve_frames() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::SS] = 0;
        cpu.gpr[reg16::SP] = 0x2000;
        cpu.gpr[reg16::AX] = 0x1111;
        cpu.gpr[reg16::BX] = 0x2222;
        cpu.gpr[reg16::CX] = 0x3333;
        cpu.gpr[reg16::DX] = 0x4444;
        cpu.gpr[reg16::BP] = 0x5555;
        cpu.gpr[reg16::SI] = 0x6666;
        cpu.gpr[reg16::DI] = 0x7777;
        // PUSHA ; ENTER 8, 0 ; LEAVE ; POPA
        bus.load(0, &[0x60, 0xC8, 0x08, 0x00, 0x00, 0xC9, 0x61]);
        cpu.step(&mut bus); // PUSHA
        assert_eq!(cpu.gpr[reg16::SP], 0x1FF0);
        cpu.step(&mut bus); // ENTER 8, 0
        assert_eq!(cpu.gpr[reg16::BP], 0x1FEE);
        assert_eq!(cpu.gpr[reg16::SP], 0x1FE6);
        cpu.step(&mut bus); // LEAVE
        assert_eq!(cpu.gpr[reg16::BP], 0x5555);
        assert_eq!(cpu.gpr[reg16::SP], 0x1FF0);
        cpu.gpr[reg16::AX] = 0;
        cpu.step(&mut bus); // POPA
        assert_eq!(cpu.gpr[reg16::AX], 0x1111);
        assert_eq!(cpu.gpr[reg16::DI], 0x7777);
        assert_eq!(cpu.gpr[reg16::SP], 0x2000);
    }

    #[test]
    fn hlt_wakes_on_masked_irq_on_v30_and_v30mz() {
        // On the V30 an asserted INT wakes HLT even with IF == 0 (MAME `set_int_line`).
        let mut bus = FlatBus::new();
        let mut v30 = V30::with_model(Model::V30);
        v30.sreg[seg::CS] = 0;
        v30.sreg[seg::SS] = 0;
        v30.gpr[reg16::SP] = 0x1000;
        bus.load(0, &[0xF4, 0x40]); // HLT ; INC AX
        v30.step(&mut bus);
        assert!(v30.halted);
        bus.pending_irq = Some(0x20);
        v30.step(&mut bus);
        assert!(!v30.halted);
        assert_eq!(v30.ip, 2);
        assert!(bus.acked_irqs.is_empty());

        // On WonderSwan V30MZ, pending IRQ wakes HLT even when IF == 0 without acking.
        let mut mz = V30::v30mz();
        mz.sreg[seg::CS] = 0;
        mz.sreg[seg::SS] = 0;
        mz.gpr[reg16::SP] = 0x1000;
        mz.step(&mut bus); // HLT
        assert!(mz.halted);
        mz.step(&mut bus); // Wakes and executes INC AX
        assert!(!mz.halted);
        assert_eq!(mz.ip, 2);
        assert_eq!(mz.r16(reg16::AX), 1);
        assert!(bus.acked_irqs.is_empty());
    }

    #[test]
    fn nec_test1_set1_clr1_not1_byte_and_word_work() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::with_model(Model::V30);
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::DS] = 0;
        cpu.set_r8(0, 0x00); // AL = 0
        cpu.set_r8(1, 3); // CL = 3
        cpu.set_r16(reg16::BX, 0x0000);

        // 0F 14 C0 -> SET1 AL, CL (bit 3 -> AL = 0x08)
        // 0F 10 C0 -> TEST1 AL, CL (bit 3 is 1 -> ZF = 0, CF = 0, OF = 0)
        // 0F 1E C0 03 -> NOT1 AL, 3 (bit 3 -> AL = 0x00)
        // 0F 18 C0 03 -> TEST1 AL, 3 (bit 3 is 0 -> ZF = 1)
        // 0F 1D C3 0C -> SET1 BX, 12 (BX = 0x1000)
        // 0F 19 C3 0C -> TEST1 BX, 12 (ZF = 0)
        // 0F 1B C3 0C -> CLR1 BX, 12 (BX = 0x0000)
        // 0F 19 C3 0C -> TEST1 BX, 12 (ZF = 1)
        let code: &[u8] = &[
            0x0F, 0x14, 0xC0, // SET1 AL, CL
            0x0F, 0x10, 0xC0, // TEST1 AL, CL
            0x0F, 0x1E, 0xC0, 0x03, // NOT1 AL, 3
            0x0F, 0x18, 0xC0, 0x03, // TEST1 AL, 3
            0x0F, 0x1D, 0xC3, 0x0C, // SET1 BX, 12
            0x0F, 0x19, 0xC3, 0x0C, // TEST1 BX, 12
            0x0F, 0x1B, 0xC3, 0x0C, // CLR1 BX, 12
            0x0F, 0x19, 0xC3, 0x0C, // TEST1 BX, 12
        ];
        bus.load(0, code);

        cpu.put_flag(flag::CF, true);
        cpu.put_flag(flag::OF, true);

        cpu.step(&mut bus);
        assert_eq!(cpu.r8(0), 0x08);
        cpu.step(&mut bus);
        assert!(!cpu.has_flag(flag::ZF));
        assert!(!cpu.has_flag(flag::CF));
        assert!(!cpu.has_flag(flag::OF));

        cpu.step(&mut bus);
        assert_eq!(cpu.r8(0), 0x00);
        cpu.step(&mut bus);
        assert!(cpu.has_flag(flag::ZF));

        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::BX), 0x1000);
        cpu.step(&mut bus);
        assert!(!cpu.has_flag(flag::ZF));

        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::BX), 0x0000);
        cpu.step(&mut bus);
        assert!(cpu.has_flag(flag::ZF));
    }

    #[test]
    fn nec_add4s_sub4s_cmp4s_and_rol4_ror4_packed_bcd_work() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::with_model(Model::V30);
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::DS] = 0;
        cpu.sreg[seg::ES] = 0;

        // 4-digit BCD (2 bytes, little-endian): 1234 + 8766 = 10000 -> 0000 with CF=1, ZF=1!
        bus.load(0x0100, &[0x66, 0x87]); // src = 8766
        bus.load(0x0200, &[0x34, 0x12]); // dst = 1234
        cpu.gpr[reg16::SI] = 0x0100;
        cpu.gpr[reg16::DI] = 0x0200;
        cpu.set_r8(1, 4); // CL = 4 digits

        // ADD4S ; SUB4S ; CMP4S
        bus.load(0, &[0x0F, 0x20, 0x0F, 0x22, 0x0F, 0x26]);
        cpu.step(&mut bus); // ADD4S: 1234 + 8766 = 0000, CF=1, ZF=1
        assert_eq!(&bus.ram[0x0200..0x0202], &[0x00, 0x00]);
        assert!(cpu.has_flag(flag::CF));
        assert!(cpu.has_flag(flag::ZF));
        assert_eq!(cpu.gpr[reg16::SI], 0x0100);
        assert_eq!(cpu.gpr[reg16::DI], 0x0200);

        // SUB4S: 0000 - 8766 = 1234 with CF=1 (borrow), ZF=0
        cpu.step(&mut bus);
        assert_eq!(&bus.ram[0x0200..0x0202], &[0x34, 0x12]);
        assert!(cpu.has_flag(flag::CF));
        assert!(!cpu.has_flag(flag::ZF));

        // CMP4S: 1234 - 8766 -> CF=1, ZF=0, dst untouched
        cpu.step(&mut bus);
        assert_eq!(&bus.ram[0x0200..0x0202], &[0x34, 0x12]);
        assert!(cpu.has_flag(flag::CF));
        assert!(!cpu.has_flag(flag::ZF));

        // ROL4 / ROR4 roundtrip on BL with AL = 0xAB, BL = 0xCD.
        cpu.set_r8(0, 0xAB); // AL
        cpu.set_r8(3, 0xCD); // BL
        // 0F 28 C3 (ROL4 BL) ; 0F 2A C3 (ROR4 BL)
        bus.load(6, &[0x0F, 0x28, 0xC3, 0x0F, 0x2A, 0xC3]);
        cpu.step(&mut bus);
        assert_eq!(cpu.r8(3), 0xDB);
        assert_eq!(cpu.r8(0), 0xAC);
        cpu.step(&mut bus);
        assert_eq!(cpu.r8(3), 0xCD);
        assert_eq!(cpu.r8(0), 0xAB);
    }

    #[test]
    fn nec_ins_and_ext_bitfields_handle_word_spanning_and_pointer_advance() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::with_model(Model::V30);
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::DS] = 0;
        cpu.sreg[seg::ES] = 0;

        // Pre-fill destination buffer at 0x0300 with 0xFFFF_FFFF.
        bus.write_u16(0x0300, 0xFFFF);
        bus.write_u16(0x0302, 0xFFFF);

        // Insert 10-bit value 0x02A5 starting at bit offset 12 (spans into word at 0x0302!).
        // 12 + 10 = 22 -> DI advances by 2 (0x0302), offset register becomes 22 - 16 = 6.
        cpu.gpr[reg16::AX] = 0xF2A5; // only low 10 bits (0x02A5) should be inserted
        cpu.gpr[reg16::DI] = 0x0300;
        cpu.set_r8(1, 12); // CL = bit offset 12
        cpu.set_r8(2, 9); // DL = len - 1 = 9 (10 bits)

        // 0F 31 D1: INS CL, DL (mod=11, reg=2(DL), rm=1(CL))
        // 0F 3B C3 09: EXT BL, 9 (mod=11, reg=0, rm=3(BL), imm=9 -> 10 bits)
        bus.load(0, &[0x0F, 0x31, 0xD1, 0x0F, 0x3B, 0xC3, 0x09]);
        cpu.step(&mut bus);

        assert_eq!(cpu.gpr[reg16::DI], 0x0302);
        assert_eq!(cpu.r8(1), 6);
        let w0 = bus.read_u16(0x0300);
        let w1 = bus.read_u16(0x0302);
        let combined = (u32::from(w1) << 16) | u32::from(w0);
        // Bits 0..12 untouched (0xFFF), bits 12..22 = 0x2A5, bits 22..32 untouched (0x3FF).
        let expected = 0x0000_0FFF | (0x02A5u32 << 12) | (0x3FFu32 << 22);
        assert_eq!(combined, expected);

        // Now extract those exact 10 bits back from 0x0300 at offset 12 into AX!
        cpu.gpr[reg16::SI] = 0x0300;
        cpu.set_r8(3, 12); // BL = bit offset 12
        cpu.gpr[reg16::AX] = 0x9999;
        cpu.step(&mut bus);
        assert_eq!(cpu.gpr[reg16::AX], 0x02A5);
        assert_eq!(cpu.gpr[reg16::SI], 0x0302);
        assert_eq!(cpu.r8(3), 6);
    }

    #[test]
    fn nec_repc_repnc_and_fpo1_fpo2_work() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::with_model(Model::V30);
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::DS] = 0;
        cpu.sreg[seg::ES] = 0;

        // REPNC SCASB: scans ES:[DI] comparing AL - [DI], stops when CF == 1 (i.e. AL < [DI]).
        // Array: [0x10, 0x20, 0x50, 0x60], AL = 0x30 ->
        //   0x30 - 0x10 (CF=0, continue)
        //   0x30 - 0x20 (CF=0, continue)
        //   0x30 - 0x50 (CF=1, STOP!)
        bus.load(0x0400, &[0x10, 0x20, 0x50, 0x60]);
        cpu.set_r8(0, 0x30);
        cpu.gpr[reg16::DI] = 0x0400;
        cpu.gpr[reg16::CX] = 4;

        // 64 AE (REPNC SCASB) ; D8 06 20 00 (FPO1 op=0, [0x0020]) ; 67 D0 (FPO2 op=10, reg)
        bus.load(0, &[0x64, 0xAE, 0xD8, 0x06, 0x20, 0x00, 0x67, 0xD0]);
        cpu.step(&mut bus); // the whole REPNC SCASB
        assert_eq!(cpu.gpr[reg16::DI], 0x0403);
        assert_eq!(cpu.gpr[reg16::CX], 1);
        assert!(cpu.has_flag(flag::CF));
        assert_eq!(cpu.ip, 2);

        cpu.step(&mut bus); // FPO1
        cpu.step(&mut bus); // FPO2
        assert_eq!(bus.fpo_log, vec![(1, 0, Some(0x0020)), (2, 10, None)]);
    }

    #[test]
    fn nec_brkem_calln_iret_and_retem_switch_8080_emulation_mode() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::with_model(Model::V30);
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::SS] = 0;
        cpu.gpr[reg16::SP] = 0x1000;

        // IVT[0x40] -> 0000:0200 (8080 routine)
        // IVT[0x41] -> 0000:0300 (native routine called from 8080 via CALLN)
        bus.write_u16(0x40 * 4, 0x0200);
        bus.write_u16(0x41 * 4, 0x0300);

        // Native code at 0000:0000: BRKEM 0x40 ; INC AX
        bus.load(0x0000, &[0x0F, 0xFF, 0x40, 0x40]);
        // 8080 code at 0000:0200: CALLN 0x41 (ED ED 41) ; RETEM (ED FD)
        bus.load(0x0200, &[0xED, 0xED, 0x41, 0xED, 0xFD]);
        // Native routine at 0000:0300: MOV AX, 0x1234 ; IRET
        bus.load(0x0300, &[0xB8, 0x34, 0x12, 0xCF]);

        cpu.step(&mut bus); // BRKEM 0x40 -> enters 8080 mode at 0200
        assert!(cpu.is_8080_mode());
        assert_eq!(cpu.ip, 0x0200);

        cpu.step(&mut bus); // CALLN 0x41 -> enters native mode at 0300
        assert!(!cpu.is_8080_mode());
        assert_eq!(cpu.ip, 0x0300);

        cpu.step(&mut bus); // MOV AX, 0x1234
        assert_eq!(cpu.r16(reg16::AX), 0x1234);

        cpu.step(&mut bus); // IRET -> returns to 8080 mode at 0203
        assert!(cpu.is_8080_mode());
        assert_eq!(cpu.ip, 0x0203);

        cpu.step(&mut bus); // RETEM -> returns to native mode at 0003
        assert!(!cpu.is_8080_mode());
        assert_eq!(cpu.ip, 0x0003);

        cpu.step(&mut bus); // INC AX -> 0x1235
        assert_eq!(cpu.r16(reg16::AX), 0x1235);
    }

    #[test]
    fn alu_flags_bcd_adjust_and_segment_wraparound_work() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::new();
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::DS] = 0x1000;

        // 0x7FFF + 1 = 0x8000 -> OF=1, SF=1, AF=1, ZF=0, CF=0, PF=1 (low byte 0x00 has even parity)
        cpu.set_r16(reg16::AX, 0x7FFF);
        // 05 01 00 (ADD AX, 1) ; 35 FF 7F (XOR AX, 0x7FFF) ; F7 D8 (NEG AX)
        bus.load(0, &[0x05, 0x01, 0x00, 0x35, 0xFF, 0x7F, 0xF7, 0xD8]);
        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::AX), 0x8000);
        assert!(cpu.has_flag(flag::OF));
        assert!(cpu.has_flag(flag::SF));
        assert!(cpu.has_flag(flag::AF));
        assert!(!cpu.has_flag(flag::CF));
        assert!(!cpu.has_flag(flag::ZF));
        assert!(cpu.has_flag(flag::PF));

        // XOR clears CF and OF.
        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::AX), 0xFFFF);
        assert!(!cpu.has_flag(flag::CF));
        assert!(!cpu.has_flag(flag::OF));

        // NEG 0xFFFF = 0x0001 -> CF=1, SF=0, ZF=0, OF=0
        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::AX), 0x0001);
        assert!(cpu.has_flag(flag::CF));
        assert!(!cpu.has_flag(flag::ZF));

        // SALC + DAA + DAS + AAM + AAD
        cpu.put_flag(flag::CF, true);
        bus.load(
            8,
            &[0xD6, 0xB0, 0x15, 0x04, 0x27, 0x27, 0x2C, 0x15, 0x2F, 0xD4, 0x0A, 0xD5, 0x0A],
        );
        cpu.step(&mut bus); // SALC -> AL = 0xFF
        assert_eq!(cpu.r8(0), 0xFF);
        cpu.step(&mut bus); // MOV AL, 0x15
        cpu.step(&mut bus); // ADD AL, 0x27 -> 0x3C
        cpu.step(&mut bus); // DAA -> 0x42
        assert_eq!(cpu.r8(0), 0x42);
        cpu.step(&mut bus); // SUB AL, 0x15 -> 0x2D
        cpu.step(&mut bus); // DAS -> 0x27
        assert_eq!(cpu.r8(0), 0x27);
        cpu.step(&mut bus); // AAM 10 -> AH = 3, AL = 9 (0x27 == 39)
        assert_eq!(cpu.r8(4), 3);
        assert_eq!(cpu.r8(0), 9);
        cpu.step(&mut bus); // AAD 10 -> AX = 0x0027
        assert_eq!(cpu.r16(reg16::AX), 0x0027);

        // Segment wraparound: MOV AX, [0xFFFF] reads DS:FFFF and DS:0000.
        bus.write_u8(0x1FFFF, 0x34);
        bus.write_u8(0x10000, 0x12);
        bus.load(21, &[0xA1, 0xFF, 0xFF]);
        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::AX), 0x1234);
    }

    #[test]
    fn nec_memory_bit_ops_repc_cmpsb_and_custom_8080_hook_work() {
        struct HookBus {
            ram: Vec<u8>,
            emul_calls: u32,
        }
        impl Bus for HookBus {
            fn read_u8(&mut self, addr: u32) -> u8 {
                self.ram[(addr & 0xF_FFFF) as usize]
            }
            fn write_u8(&mut self, addr: u32, val: u8) {
                self.ram[(addr & 0xF_FFFF) as usize] = val;
            }
            fn step_8080(&mut self, cpu: &mut V30) -> Option<u32> {
                self.emul_calls += 1;
                // Execute one custom 8080 hook step then return to native mode via RETEM.
                cpu.set_r8(0, 0x77);
                Some(cpu.retem(self))
            }
        }

        let mut bus = HookBus { ram: vec![0; 1 << 20], emul_calls: 0 };
        let mut cpu = V30::with_model(Model::V30);
        cpu.sreg[seg::CS] = 0;
        cpu.sreg[seg::DS] = 0;
        cpu.sreg[seg::ES] = 0;
        cpu.sreg[seg::SS] = 0;
        cpu.gpr[reg16::SP] = 0x1000;

        // Memory SET1 word ptr [0x0500], 15 ; NOT1 word ptr [0x0500], 15 ; TEST1 word ptr [0x0500], 15
        // REPC CMPSB: compares [SI] - [DI], continues while CF == 1 ([SI] < [DI]).
        // BRKEM 0x50 -> invokes step_8080 hook.
        bus.write_u16(0x50 * 4, 0x0700);
        bus.ram[0x0510..0x0513].copy_from_slice(&[1, 2, 9]);
        bus.ram[0x0520..0x0523].copy_from_slice(&[5, 6, 3]);
        cpu.gpr[reg16::SI] = 0x0510;
        cpu.gpr[reg16::DI] = 0x0520;
        cpu.gpr[reg16::CX] = 3;

        let code: &[u8] = &[
            0x0F, 0x1D, 0x06, 0x00, 0x05, 0x0F, // SET1 word [0x0500], 15
            0x0F, 0x1F, 0x06, 0x00, 0x05, 0x0F, // NOT1 word [0x0500], 15
            0x0F, 0x19, 0x06, 0x00, 0x05, 0x0F, // TEST1 word [0x0500], 15
            0x65, 0xA6, // REPC CMPSB
            0x0F, 0xFF, 0x50, // BRKEM 0x50
        ];
        bus.ram[..code.len()].copy_from_slice(code);

        cpu.step(&mut bus);
        assert_eq!(bus.read_u16(0x0500), 0x8000);
        cpu.step(&mut bus);
        assert_eq!(bus.read_u16(0x0500), 0x0000);
        cpu.step(&mut bus);
        assert!(cpu.has_flag(flag::ZF));

        // REPC CMPSB: 1<5 (CF=1, cont), 2<6 (CF=1, cont), 9>=3 (CF=0, stop!), in one step.
        cpu.step(&mut bus);
        assert_eq!(cpu.gpr[reg16::CX], 0);
        assert!(!cpu.has_flag(flag::CF));

        // BRKEM 0x50 -> enters 8080 mode -> next step calls step_8080 hook -> RETEM back!
        cpu.step(&mut bus);
        assert!(cpu.is_8080_mode());
        cpu.step(&mut bus);
        assert_eq!(bus.emul_calls, 1);
        assert!(!cpu.is_8080_mode());
        assert_eq!(cpu.r8(0), 0x77);
    }

    #[test]
    fn v30mz_treats_nec_extension_opcodes_as_one_cycle_nops() {
        let mut bus = FlatBus::new();
        let mut cpu = V30::v30mz();
        cpu.sreg[seg::CS] = 0;
        bus.load(0, &[0x0F, 0x64, 0x65, 0x66, 0x67, 0x40]); // 5 NOPs + INC AX
        for expected_ip in 1..=5 {
            assert_eq!(cpu.step(&mut bus), 1);
            assert_eq!(cpu.ip, expected_ip);
        }
        cpu.step(&mut bus);
        assert_eq!(cpu.r16(reg16::AX), 1);
    }

    #[test]
    fn out_to_rom_bank_preserves_prefetched_following_jump_via_bus_hook() {
        struct BankSwitchBus {
            mem: Vec<u8>,
            switched: bool,
        }
        impl Bus for BankSwitchBus {
            fn read_u8(&mut self, addr: u32) -> u8 {
                let a = (addr & 0xF_FFFF) as usize;
                if self.switched && a >= 0xF_0000 { 0xFF } else { self.mem[a] }
            }
            fn write_u8(&mut self, addr: u32, val: u8) {
                self.mem[(addr & 0xF_FFFF) as usize] = val;
            }
            fn out_u8(&mut self, port: u16, _val: u8) {
                if (port & 0xFF) == 0xC0 {
                    self.switched = true;
                }
            }
            fn should_prefetch_on_out(&self, port: u16, _is_word: bool, exec_phys: u32) -> bool {
                (port & 0xFF) == 0xC0 && (exec_phys >> 16) >= 4
            }
        }

        let mut bus = BankSwitchBus { mem: vec![0; 0x10_0000], switched: false };
        // At FFFE:0000 (phys FFFE0): MOV AL, 0x0E ; OUT 0xC0, AL ; JMP FAR 2000:0000
        let stub: &[u8] = &[0xB0, 0x0E, 0xE6, 0xC0, 0xEA, 0x00, 0x00, 0x00, 0x20];
        bus.mem[0xF_FFE0..0xF_FFE0 + stub.len()].copy_from_slice(stub);
        // At 2000:0000 (phys 20000): MOV AX, 0x1234
        bus.mem[0x2_0000..0x2_0003].copy_from_slice(&[0xB8, 0x34, 0x12]);

        let mut cpu = V30::v30mz();
        cpu.sreg[seg::CS] = 0xFFFE;
        cpu.ip = 0x0000;
        cpu.step(&mut bus); // MOV AL, 0x0E
        cpu.step(&mut bus); // OUT 0xC0, AL (unmaps segment 0xF!)
        assert!(bus.switched);
        cpu.step(&mut bus); // JMP FAR 2000:0000 fetched from prefetch queue
        assert_eq!(cpu.sreg[seg::CS], 0x2000);
        assert_eq!(cpu.ip, 0x0000);
        cpu.step(&mut bus); // MOV AX, 0x1234 from new target
        assert_eq!(cpu.r16(reg16::AX), 0x1234);
    }

    #[test]
    fn savestate_roundtrips_all_v30_fields() {
        let mut cpu = V30::with_model(Model::V33);
        cpu.gpr = [0x1111, 0x2222, 0x3333, 0x4444, 0x5555, 0x6666, 0x7777, 0x8888];
        cpu.sreg = [0x1000, 0x2000, 0x3000, 0x4000];
        cpu.ip = 0xABCD;
        cpu.set_flags(flag::CF | flag::ZF | flag::IF | flag::DF);
        cpu.halted = true;
        cpu.irq_inhibit = true;
        cpu.nmi_pending = true;
        cpu.cycles = 987_654;

        let mut io = StateIo::save();
        cpu.state(&mut io);
        let bytes = io.into_bytes();

        let mut loaded = V30::v30mz();
        let mut rd = StateIo::load(bytes);
        loaded.state(&mut rd);
        assert!(rd.failed().is_none());
        assert_eq!(loaded, cpu);

        let mut probe = StateIo::probe();
        cpu.state(&mut probe);
        assert!(!probe.shape().is_empty());
    }

    #[test]
    fn o1_shift8_and_shift16_match_iterative_reference_for_all_ops_and_counts() {
        fn ref_shift8(cpu: &mut V30, op: u8, mut val: u8, count: u8) -> u8 {
            if count == 0 {
                return val;
            }
            match op {
                0 => {
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 0x80 != 0;
                        val = (val << 1) | u8::from(cf);
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, (val & 0x80 != 0) ^ cf);
                }
                1 => {
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 1 != 0;
                        val = (val >> 1) | (u8::from(cf) << 7);
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, ((val ^ (val << 1)) & 0x80) != 0);
                }
                2 => {
                    let mut cf = cpu.has_flag(flag::CF);
                    for _ in 0..count {
                        let new_cf = val & 0x80 != 0;
                        val = (val << 1) | u8::from(cf);
                        cf = new_cf;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, (val & 0x80 != 0) ^ cf);
                }
                3 => {
                    let mut cf = cpu.has_flag(flag::CF);
                    for _ in 0..count {
                        let new_cf = val & 1 != 0;
                        val = (val >> 1) | (u8::from(cf) << 7);
                        cf = new_cf;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, ((val ^ (val << 1)) & 0x80) != 0);
                }
                4 | 6 => {
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 0x80 != 0;
                        val <<= 1;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, (val & 0x80 != 0) ^ cf);
                    cpu.flags = (cpu.flags & !(flag::SF | flag::ZF | flag::PF))
                        | SZP8_TABLE[usize::from(val)];
                }
                5 => {
                    let msb_before = val & 0x80 != 0;
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 1 != 0;
                        val >>= 1;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, msb_before);
                    cpu.flags = (cpu.flags & !(flag::SF | flag::ZF | flag::PF))
                        | SZP8_TABLE[usize::from(val)];
                }
                7 => {
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 1 != 0;
                        val = ((val as i8) >> 1) as u8;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, false);
                    cpu.flags = (cpu.flags & !(flag::SF | flag::ZF | flag::PF))
                        | SZP8_TABLE[usize::from(val)];
                }
                _ => unreachable!(),
            }
            val
        }

        fn ref_shift16(cpu: &mut V30, op: u8, mut val: u16, count: u8) -> u16 {
            if count == 0 {
                return val;
            }
            let set_szp16 = |c: &mut V30, v: u16| {
                let zf = if v == 0 { flag::ZF } else { 0 };
                let sf = if v & 0x8000 != 0 { flag::SF } else { 0 };
                let pf = SZP8_TABLE[usize::from(v as u8)] & flag::PF;
                c.flags = (c.flags & !(flag::SF | flag::ZF | flag::PF)) | zf | sf | pf;
            };
            match op {
                0 => {
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 0x8000 != 0;
                        val = (val << 1) | u16::from(cf);
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, (val & 0x8000 != 0) ^ cf);
                }
                1 => {
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 1 != 0;
                        val = (val >> 1) | (u16::from(cf) << 15);
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, ((val ^ (val << 1)) & 0x8000) != 0);
                }
                2 => {
                    let mut cf = cpu.has_flag(flag::CF);
                    for _ in 0..count {
                        let new_cf = val & 0x8000 != 0;
                        val = (val << 1) | u16::from(cf);
                        cf = new_cf;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, (val & 0x8000 != 0) ^ cf);
                }
                3 => {
                    let mut cf = cpu.has_flag(flag::CF);
                    for _ in 0..count {
                        let new_cf = val & 1 != 0;
                        val = (val >> 1) | (u16::from(cf) << 15);
                        cf = new_cf;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, ((val ^ (val << 1)) & 0x8000) != 0);
                }
                4 | 6 => {
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 0x8000 != 0;
                        val <<= 1;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, (val & 0x8000 != 0) ^ cf);
                    set_szp16(cpu, val);
                }
                5 => {
                    let msb_before = val & 0x8000 != 0;
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 1 != 0;
                        val >>= 1;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, msb_before);
                    set_szp16(cpu, val);
                }
                7 => {
                    let mut cf = false;
                    for _ in 0..count {
                        cf = val & 1 != 0;
                        val = ((val as i16) >> 1) as u16;
                    }
                    cpu.put_flag(flag::CF, cf);
                    cpu.put_flag(flag::OF, false);
                    set_szp16(cpu, val);
                }
                _ => unreachable!(),
            }
            val
        }

        for op in 0..8u8 {
            for count in 0..32u8 {
                for init_cf in [false, true] {
                    for val in 0..=255u8 {
                        let mut a = V30::new();
                        let mut b = V30::new();
                        a.put_flag(flag::CF, init_cf);
                        b.put_flag(flag::CF, init_cf);
                        let got = a.shift8(op, val, count);
                        let want = ref_shift8(&mut b, op, val, count);
                        assert_eq!(
                            (got, a.flags),
                            (want, b.flags),
                            "shift8 op={op} val={val:#04x} count={count} cf={init_cf}"
                        );
                    }
                }
            }
        }

        let mut samples = vec![
            0x0000u16, 0x0001, 0x0002, 0x007F, 0x0080, 0x00FF, 0x0100, 0x5555, 0x7FFF, 0x8000,
            0x8001, 0xAAAA, 0xC000, 0xFF00, 0xFFFE, 0xFFFF,
        ];
        let mut seed = 0x0123_4567_89AB_CDEFu64;
        for _ in 0..64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            samples.push((seed >> 48) as u16);
        }
        for op in 0..8u8 {
            for count in 0..32u8 {
                for init_cf in [false, true] {
                    for &val in &samples {
                        let mut a = V30::new();
                        let mut b = V30::new();
                        a.put_flag(flag::CF, init_cf);
                        b.put_flag(flag::CF, init_cf);
                        let got = a.shift16(op, val, count);
                        let want = ref_shift16(&mut b, op, val, count);
                        assert_eq!(
                            (got, a.flags),
                            (want, b.flags),
                            "shift16 op={op} val={val:#06x} count={count} cf={init_cf}"
                        );
                    }
                }
            }
        }
    }
}
