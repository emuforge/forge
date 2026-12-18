//! Hitachi HD6309 and Konami `052001` custom 8/16-bit microprocessor core.
//!
//! Written from scratch from the *Hitachi HD6309 / HD63B09 / HD63C09 Technical Reference*
//! and *Motorola MC6809 Programming Manual*, plus clean-room Konami `052001` custom CPU
//! support for Konami 6809-derived arcade hardware.
//!
//! Follows the same bus-trait conventions as `forge-m6809`: every memory access invokes
//! [`Bus::read`] or [`Bus::write`] (1 E-clock cycle), opcode fetches go through
//! [`Bus::fetch_opcode`] (enabling board-level opcode descrambling without affecting data
//! or immediate operand reads), and internal CPU cycles invoke [`Bus::idle`].
#![forbid(unsafe_code)]

mod alu;
mod hd6309;
mod konami;
mod spin;

use forge_state::{StateIo, Stateful};

/// Condition code register (`CC`) bit masks.
pub mod cc {
    /// Entire state saved on stack (`0x80`).
    pub const E: u8 = 0x80;
    /// FIRQ interrupt mask (`0x40`).
    pub const F: u8 = 0x40;
    /// Half-carry from bit 3 to bit 4 (`0x20`).
    pub const H: u8 = 0x20;
    /// IRQ interrupt mask (`0x10`).
    pub const I: u8 = 0x10;
    /// Negative (`0x08`).
    pub const N: u8 = 0x08;
    /// Zero (`0x04`).
    pub const Z: u8 = 0x04;
    /// Two's-complement overflow (`0x02`).
    pub const V: u8 = 0x02;
    /// Carry / borrow (`0x01`).
    pub const C: u8 = 0x01;
}

/// HD6309 Mode and Error register (`MD`) bit masks.
pub mod md {
    /// Divide-by-zero trap occurred (`0x80`, cleared by `BITMD`).
    pub const DIV0: u8 = 0x80;
    /// Illegal instruction trap occurred (`0x40`, cleared by `BITMD`).
    pub const ILLEGAL: u8 = 0x40;
    /// FIRQ stacking mode (`0x02`): 0 = CC+PC only (6809), 1 = entire register set like IRQ.
    pub const FIRQ_MODE: u8 = 0x02;
    /// Execution mode (`0x01`): 0 = MC6809 emulation mode, 1 = HD6309 native mode.
    pub const NATIVE: u8 = 0x01;
}

/// Hardware interrupt and trap vectors at the top of the 64 KiB address space.
pub mod vector {
    /// HD6309 Division-by-zero / Illegal-instruction trap (`$FFF0`).
    pub const TRAP: u16 = 0xFFF0;
    /// Software Interrupt 3 (`SWI3`, `$FFF2`).
    pub const SWI3: u16 = 0xFFF2;
    /// Software Interrupt 2 (`SWI2`, `$FFF4`).
    pub const SWI2: u16 = 0xFFF4;
    /// Fast Interrupt Request (`FIRQ`, `$FFF6`).
    pub const FIRQ: u16 = 0xFFF6;
    /// Interrupt Request (`IRQ`, `$FFF8`).
    pub const IRQ: u16 = 0xFFF8;
    /// Software Interrupt (`SWI`, `$FFFA`).
    pub const SWI: u16 = 0xFFFA;
    /// Non-Maskable Interrupt (`NMI`, `$FFFC`).
    pub const NMI: u16 = 0xFFFC;
    /// Reset vector (`RESET`, `$FFFE`).
    pub const RESET: u16 = 0xFFFE;
}

/// Processor variant implemented by [`Cpu`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variant {
    /// Hitachi HD6309 (starts in MC6809 emulation mode; switches to native mode via `LDMD`).
    #[default]
    Hd6309,
    /// Konami `052001` ("Konami-2") custom 6809-derived arcade CPU.
    Konami052001,
}

/// Memory, opcode-fetch, control-line, and timing interface between the CPU and a host bus.
pub trait Bus {
    /// Read one byte from `addr` (1 E-clock cycle).
    fn read(&mut self, addr: u16) -> u8;

    /// Fetch an instruction operand or immediate byte from `addr` (1 E-clock cycle).
    ///
    /// Defaults to [`Bus::read`].
    #[inline]
    fn fetch(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }

    /// Fetch an instruction opcode byte from `addr` (1 E-clock cycle).
    ///
    /// Defaults to [`Bus::fetch`]. Konami `052001` and Konami-1 boards override this method to
    /// descramble encrypted opcode fetches while leaving operand fetches and data reads intact.
    #[inline]
    fn fetch_opcode(&mut self, addr: u16) -> u8 {
        self.fetch(addr)
    }

    /// Write one byte `val` to `addr` (1 E-clock cycle).
    fn write(&mut self, addr: u16, val: u8);

    /// Advance `cycles` internal CPU E-clock cycles without a bus transfer.
    fn idle(&mut self, _cycles: u32) {}

    /// Output callback for the Konami `052001` `SETLINE` instruction.
    ///
    /// Drives external bank/control lines on Konami arcade PCBs. No-op by default.
    fn set_line(&mut self, _val: u8) {}

    /// True if reading or fetching `addr` has no side effect, advances nothing in the board, and
    /// gives the same value until this CPU writes or the cycles the board gives
    /// [`Cpu::pass_wait`] end: plain ROM, and RAM that nothing else writes meanwhile. `false`
    /// (the default) keeps every instruction stepped.
    fn read_is_pure(&self, _addr: u16) -> bool {
        false
    }
}

/// The bus a reference points to: with `dyn-bus`, the CPU runs on `&mut dyn Bus`, so
/// its code is built once rather than once for each bus.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read(&mut self, addr: u16) -> u8 {
        (**self).read(addr)
    }

    #[inline(always)]
    fn fetch(&mut self, addr: u16) -> u8 {
        (**self).fetch(addr)
    }

    #[inline(always)]
    fn fetch_opcode(&mut self, addr: u16) -> u8 {
        (**self).fetch_opcode(addr)
    }

    #[inline(always)]
    fn write(&mut self, addr: u16, val: u8) {
        (**self).write(addr, val)
    }

    #[inline(always)]
    fn idle(&mut self, cycles: u32) {
        (**self).idle(cycles)
    }

    #[inline(always)]
    fn set_line(&mut self, val: u8) {
        (**self).set_line(val)
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u16) -> bool {
        (**self).read_is_pure(addr)
    }
}

/// Hitachi HD6309 / Konami `052001` processor state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// Active processor variant (`Hd6309` or `Konami052001`).
    variant: Variant,
    /// 8-bit accumulator A (high byte of D, byte 3 of Q).
    pub a: u8,
    /// 8-bit accumulator B (low byte of D, byte 2 of Q).
    pub b: u8,
    /// 8-bit accumulator E (high byte of W, byte 1 of Q; HD6309).
    pub e: u8,
    /// 8-bit accumulator F (low byte of W, byte 0 of Q; HD6309).
    pub f: u8,
    /// 16-bit index register X.
    pub x: u16,
    /// 16-bit index register Y.
    pub y: u16,
    /// 16-bit user stack pointer U.
    pub u: u16,
    /// 16-bit hardware stack pointer S.
    pub s: u16,
    /// 16-bit auxiliary value register V (HD6309, preserved across reset).
    pub v: u16,
    /// 16-bit program counter PC.
    pub pc: u16,
    /// 8-bit direct page register DP.
    pub dp: u8,
    /// 8-bit condition code register CC.
    pub cc: u8,
    /// 8-bit HD6309 mode and error register MD.
    pub md: u8,
    /// NMI is inhibited after reset until the first load of S.
    pub(crate) nmi_armed: bool,
    /// Latched rising edge on NMI input.
    nmi_latched: bool,
    /// Previous NMI line level for edge detection.
    nmi_line: bool,
    /// Active-high internal representation of IRQ input (`true` = asserted).
    irq_line: bool,
    /// Active-high internal representation of FIRQ input (`true` = asserted).
    firq_line: bool,
    /// Waiting in `CWAI` (registers already stacked).
    pub(crate) cwai: bool,
    /// Waiting in `SYNC` for any interrupt edge/level.
    pub(crate) sync: bool,
    /// Loops found not to be waits (`spin.rs`).
    spin: spin::SpinCache,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Stateful for Cpu {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"6309", 1, |io, _| {
            let mut variant_id: u8 = match self.variant {
                Variant::Hd6309 => 0,
                Variant::Konami052001 => 1,
            };
            variant_id.state(io);
            self.variant = match variant_id {
                1 => Variant::Konami052001,
                _ => Variant::Hd6309,
            };
            self.a.state(io);
            self.b.state(io);
            self.e.state(io);
            self.f.state(io);
            self.x.state(io);
            self.y.state(io);
            self.u.state(io);
            self.s.state(io);
            self.v.state(io);
            self.pc.state(io);
            self.dp.state(io);
            self.cc.state(io);
            self.md.state(io);
            self.nmi_armed.state(io);
            self.nmi_latched.state(io);
            self.nmi_line.state(io);
            self.irq_line.state(io);
            self.firq_line.state(io);
            self.cwai.state(io);
            self.sync.state(io);
        });
    }
}

/// Addressing result: effective address plus extra E-cycles consumed by address calculation.
#[derive(Clone, Copy)]
pub(crate) struct Ea {
    pub(crate) addr: u16,
    pub(crate) cycles: u32,
}

impl Cpu {
    /// Construct an HD6309 CPU in its power-on state (call [`Cpu::reset`] to load the reset vector).
    #[must_use]
    pub const fn new() -> Self {
        Self::with_variant(Variant::Hd6309)
    }

    /// Construct a CPU with the selected [`Variant`] (`Hd6309` or `Konami052001`).
    #[must_use]
    pub const fn with_variant(variant: Variant) -> Self {
        Self {
            variant,
            a: 0,
            b: 0,
            e: 0,
            f: 0,
            x: 0,
            y: 0,
            u: 0,
            s: 0,
            v: 0,
            pc: 0,
            dp: 0,
            cc: cc::I | cc::F,
            md: 0,
            nmi_armed: false,
            nmi_latched: false,
            nmi_line: false,
            irq_line: false,
            firq_line: false,
            cwai: false,
            sync: false,
            spin: spin::SpinCache::NONE,
        }
    }

    /// Return the active [`Variant`] of this CPU.
    #[must_use]
    pub const fn variant(&self) -> Variant {
        self.variant
    }

    /// Perform a hardware reset: clear `DP` and `MD`, mask `I` and `F`, disarm `NMI`, and fetch
    /// `PC` from `$FFFE-$FFFF`. `V` is preserved across reset per the HD6309 specification.
    pub fn reset(&mut self, bus: &mut impl Bus) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.reset_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.reset_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn reset_body(&mut self, bus: &mut impl Bus) {
        self.dp = 0;
        self.md = 0;
        self.cc = cc::I | cc::F;
        self.nmi_armed = false;
        self.nmi_latched = false;
        self.cwai = false;
        self.sync = false;
        let hi = bus.read(vector::RESET);
        let lo = bus.read(vector::RESET.wrapping_add(1));
        self.pc = u16::from_be_bytes([hi, lo]);
    }

    /// Returns `true` when running in HD6309 native mode (`MD.NATIVE == 1`).
    #[must_use]
    pub const fn is_native(&self) -> bool {
        matches!(self.variant, Variant::Hd6309) && (self.md & md::NATIVE) != 0
    }

    /// Read the 16-bit combined accumulator `D = (A << 8) | B`.
    #[must_use]
    pub const fn d(&self) -> u16 {
        u16::from_be_bytes([self.a, self.b])
    }

    /// Write the 16-bit combined accumulator `D` (`A = high`, `B = low`).
    pub const fn set_d(&mut self, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.a = hi;
        self.b = lo;
    }

    /// Read the 16-bit combined accumulator `W = (E << 8) | F` (HD6309).
    #[must_use]
    pub const fn w(&self) -> u16 {
        u16::from_be_bytes([self.e, self.f])
    }

    /// Write the 16-bit combined accumulator `W` (`E = high`, `F = low`; HD6309).
    pub const fn set_w(&mut self, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.e = hi;
        self.f = lo;
    }

    /// Read the 32-bit combined quad accumulator `Q = (D << 16) | W` (HD6309).
    #[must_use]
    pub const fn q(&self) -> u32 {
        u32::from_be_bytes([self.a, self.b, self.e, self.f])
    }

    /// Write the 32-bit combined quad accumulator `Q` (`A:B:E:F`; HD6309).
    pub const fn set_q(&mut self, val: u32) {
        let [a, b, e, f] = val.to_be_bytes();
        self.a = a;
        self.b = b;
        self.e = e;
        self.f = f;
    }

    /// Set the IRQ input line (`true` = asserted / active low on pin).
    pub const fn set_irq(&mut self, asserted: bool) {
        self.irq_line = asserted;
    }

    /// Set the FIRQ input line (`true` = asserted / active low on pin).
    pub const fn set_firq(&mut self, asserted: bool) {
        self.firq_line = asserted;
    }

    /// Set the edge-triggered NMI input line (`true` = asserted; rising edge latches NMI).
    pub const fn set_nmi(&mut self, asserted: bool) {
        if asserted && !self.nmi_line && self.nmi_armed {
            self.nmi_latched = true;
        }
        self.nmi_line = asserted;
    }

    /// Returns `true` if the CPU is halted in `CWAI` or `SYNC`.
    #[must_use]
    pub const fn is_waiting(&self) -> bool {
        self.cwai || self.sync
    }

    /// Execute one instruction (or service a pending interrupt / waiting cycle) and return
    /// the exact number of E-clock cycles consumed.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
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
    fn step_body(&mut self, bus: &mut impl Bus) -> u32 {
        // Handle pending interrupts in priority order: NMI > FIRQ > IRQ.
        if self.nmi_latched {
            self.nmi_latched = false;
            return self.service_interrupt(bus, vector::NMI, true, cc::I | cc::F);
        }
        if self.firq_line && (self.cc & cc::F) == 0 {
            let entire = matches!(self.variant, Variant::Hd6309) && (self.md & md::FIRQ_MODE) != 0;
            return self.service_interrupt(bus, vector::FIRQ, entire, cc::I | cc::F);
        }
        if self.irq_line && (self.cc & cc::I) == 0 {
            return self.service_interrupt(bus, vector::IRQ, true, cc::I);
        }

        if self.sync {
            if self.irq_line || self.firq_line {
                self.sync = false;
                bus.idle(1);
                return 1;
            }
            bus.idle(1);
            return 1;
        }

        if self.cwai {
            bus.idle(1);
            return 1;
        }

        match self.variant {
            Variant::Hd6309 => self.step_hd6309(bus),
            Variant::Konami052001 => self.step_konami(bus),
        }
    }

    // ---- Shared internal helpers ----

    #[inline]
    pub(crate) fn has_pending_interrupt(&self) -> bool {
        self.nmi_latched
            || (self.firq_line && (self.cc & cc::F) == 0)
            || (self.irq_line && (self.cc & cc::I) == 0)
    }

    #[inline]
    pub(crate) fn fetch_opcode8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.fetch_opcode(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    pub(crate) fn fetch8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.fetch(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    pub(crate) fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let hi = self.fetch8(bus);
        let lo = self.fetch8(bus);
        u16::from_be_bytes([hi, lo])
    }

    #[inline]
    pub(crate) fn read16(bus: &mut impl Bus, addr: u16) -> u16 {
        let hi = bus.read(addr);
        let lo = bus.read(addr.wrapping_add(1));
        u16::from_be_bytes([hi, lo])
    }

    #[inline]
    pub(crate) fn write16(bus: &mut impl Bus, addr: u16, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        bus.write(addr, hi);
        bus.write(addr.wrapping_add(1), lo);
    }

    #[inline]
    pub(crate) fn ea_direct(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch8(bus);
        u16::from_be_bytes([self.dp, lo])
    }

    #[inline]
    pub(crate) fn ea_extended(&mut self, bus: &mut impl Bus) -> u16 {
        self.fetch16(bus)
    }

    #[inline]
    pub(crate) fn get_idx_reg(&self, rr: u8) -> u16 {
        match rr & 3 {
            0 => self.x,
            1 => self.y,
            2 => self.u,
            _ => self.s,
        }
    }

    #[inline]
    pub(crate) fn set_idx_reg(&mut self, rr: u8, val: u16) {
        match rr & 3 {
            0 => self.x = val,
            1 => self.y = val,
            2 => self.u = val,
            _ => {
                self.s = val;
                self.nmi_armed = true;
            }
        }
    }

    #[inline]
    pub(crate) fn push_s8(&mut self, bus: &mut impl Bus, val: u8) {
        self.s = self.s.wrapping_sub(1);
        bus.write(self.s, val);
    }

    #[inline]
    pub(crate) fn push_s16(&mut self, bus: &mut impl Bus, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.push_s8(bus, lo);
        self.push_s8(bus, hi);
    }

    #[inline]
    pub(crate) fn pull_s8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.s);
        self.s = self.s.wrapping_add(1);
        v
    }

    #[inline]
    pub(crate) fn pull_s16(&mut self, bus: &mut impl Bus) -> u16 {
        let hi = self.pull_s8(bus);
        let lo = self.pull_s8(bus);
        u16::from_be_bytes([hi, lo])
    }

    #[inline]
    pub(crate) fn push_u8(&mut self, bus: &mut impl Bus, val: u8) {
        self.u = self.u.wrapping_sub(1);
        bus.write(self.u, val);
    }

    #[inline]
    pub(crate) fn push_u16(&mut self, bus: &mut impl Bus, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.push_u8(bus, lo);
        self.push_u8(bus, hi);
    }

    #[inline]
    pub(crate) fn pull_u8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.u);
        self.u = self.u.wrapping_add(1);
        v
    }

    #[inline]
    pub(crate) fn pull_u16(&mut self, bus: &mut impl Bus) -> u16 {
        let hi = self.pull_u8(bus);
        let lo = self.pull_u8(bus);
        u16::from_be_bytes([hi, lo])
    }

    pub(crate) fn exec_pshs(&mut self, bus: &mut impl Bus, mask: u8) -> u32 {
        let mut bytes = 0;
        if (mask & 0x80) != 0 {
            self.push_s16(bus, self.pc);
            bytes += 2;
        }
        if (mask & 0x40) != 0 {
            self.push_s16(bus, self.u);
            bytes += 2;
        }
        if (mask & 0x20) != 0 {
            self.push_s16(bus, self.y);
            bytes += 2;
        }
        if (mask & 0x10) != 0 {
            self.push_s16(bus, self.x);
            bytes += 2;
        }
        if (mask & 0x08) != 0 {
            self.push_s8(bus, self.dp);
            bytes += 1;
        }
        if (mask & 0x04) != 0 {
            self.push_s8(bus, self.b);
            bytes += 1;
        }
        if (mask & 0x02) != 0 {
            self.push_s8(bus, self.a);
            bytes += 1;
        }
        if (mask & 0x01) != 0 {
            self.push_s8(bus, self.cc);
            bytes += 1;
        }
        bytes
    }

    pub(crate) fn exec_puls(&mut self, bus: &mut impl Bus, mask: u8) -> u32 {
        let mut bytes = 0;
        if (mask & 0x01) != 0 {
            self.cc = self.pull_s8(bus);
            bytes += 1;
        }
        if (mask & 0x02) != 0 {
            self.a = self.pull_s8(bus);
            bytes += 1;
        }
        if (mask & 0x04) != 0 {
            self.b = self.pull_s8(bus);
            bytes += 1;
        }
        if (mask & 0x08) != 0 {
            self.dp = self.pull_s8(bus);
            bytes += 1;
        }
        if (mask & 0x10) != 0 {
            self.x = self.pull_s16(bus);
            bytes += 2;
        }
        if (mask & 0x20) != 0 {
            self.y = self.pull_s16(bus);
            bytes += 2;
        }
        if (mask & 0x40) != 0 {
            self.u = self.pull_s16(bus);
            bytes += 2;
        }
        if (mask & 0x80) != 0 {
            self.pc = self.pull_s16(bus);
            bytes += 2;
        }
        bytes
    }

    pub(crate) fn exec_pshu(&mut self, bus: &mut impl Bus, mask: u8) -> u32 {
        let mut bytes = 0;
        if (mask & 0x80) != 0 {
            self.push_u16(bus, self.pc);
            bytes += 2;
        }
        if (mask & 0x40) != 0 {
            self.push_u16(bus, self.s);
            bytes += 2;
        }
        if (mask & 0x20) != 0 {
            self.push_u16(bus, self.y);
            bytes += 2;
        }
        if (mask & 0x10) != 0 {
            self.push_u16(bus, self.x);
            bytes += 2;
        }
        if (mask & 0x08) != 0 {
            self.push_u8(bus, self.dp);
            bytes += 1;
        }
        if (mask & 0x04) != 0 {
            self.push_u8(bus, self.b);
            bytes += 1;
        }
        if (mask & 0x02) != 0 {
            self.push_u8(bus, self.a);
            bytes += 1;
        }
        if (mask & 0x01) != 0 {
            self.push_u8(bus, self.cc);
            bytes += 1;
        }
        bytes
    }

    pub(crate) fn exec_pulu(&mut self, bus: &mut impl Bus, mask: u8) -> u32 {
        let mut bytes = 0;
        if (mask & 0x01) != 0 {
            self.cc = self.pull_u8(bus);
            bytes += 1;
        }
        if (mask & 0x02) != 0 {
            self.a = self.pull_u8(bus);
            bytes += 1;
        }
        if (mask & 0x04) != 0 {
            self.b = self.pull_u8(bus);
            bytes += 1;
        }
        if (mask & 0x08) != 0 {
            self.dp = self.pull_u8(bus);
            bytes += 1;
        }
        if (mask & 0x10) != 0 {
            self.x = self.pull_u16(bus);
            bytes += 2;
        }
        if (mask & 0x20) != 0 {
            self.y = self.pull_u16(bus);
            bytes += 2;
        }
        if (mask & 0x40) != 0 {
            self.s = self.pull_u16(bus);
            self.nmi_armed = true;
            bytes += 2;
        }
        if (mask & 0x80) != 0 {
            self.pc = self.pull_u16(bus);
            bytes += 2;
        }
        bytes
    }

    pub(crate) fn push_entire(&mut self, bus: &mut impl Bus) {
        self.cc |= cc::E;
        self.push_s16(bus, self.pc);
        self.push_s16(bus, self.u);
        self.push_s16(bus, self.y);
        self.push_s16(bus, self.x);
        self.push_s8(bus, self.dp);
        if self.is_native() {
            self.push_s8(bus, self.f);
            self.push_s8(bus, self.e);
        }
        self.push_s8(bus, self.b);
        self.push_s8(bus, self.a);
        self.push_s8(bus, self.cc);
    }

    pub(crate) fn exec_rti(&mut self, bus: &mut impl Bus) -> u32 {
        self.cc = self.pull_s8(bus);
        if (self.cc & cc::E) != 0 {
            self.a = self.pull_s8(bus);
            self.b = self.pull_s8(bus);
            let native = self.is_native();
            if native {
                self.e = self.pull_s8(bus);
                self.f = self.pull_s8(bus);
            }
            self.dp = self.pull_s8(bus);
            self.x = self.pull_s16(bus);
            self.y = self.pull_s16(bus);
            self.u = self.pull_s16(bus);
            self.pc = self.pull_s16(bus);
            bus.idle(2);
            if native { 17 } else { 15 }
        } else {
            self.pc = self.pull_s16(bus);
            bus.idle(2);
            6
        }
    }

    pub(crate) fn trigger_trap(&mut self, bus: &mut impl Bus, md_flag: u8) -> u32 {
        self.md |= md_flag;
        self.service_interrupt(bus, vector::TRAP, true, cc::I | cc::F)
    }

    pub(crate) fn service_interrupt(
        &mut self,
        bus: &mut impl Bus,
        vec_addr: u16,
        entire: bool,
        mask: u8,
    ) -> u32 {
        let was_cwai = self.cwai;
        self.cwai = false;
        self.sync = false;

        let cycles = if was_cwai {
            bus.idle(7);
            9
        } else if entire {
            let native = self.is_native();
            bus.idle(5);
            self.push_entire(bus);
            if native { 21 } else { 19 }
        } else {
            bus.idle(5);
            self.cc &= !cc::E;
            self.push_s16(bus, self.pc);
            self.push_s8(bus, self.cc);
            10
        };

        self.cc |= mask;
        self.pc = Self::read16(bus, vec_addr);
        cycles
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestBus {
        mem: [u8; 0x10000],
        idle_cycles: u32,
        xor_opcode: u8,
        last_line: Option<u8>,
        line_writes: Vec<u8>,
    }

    impl TestBus {
        fn new() -> Self {
            Self {
                mem: [0; 0x10000],
                idle_cycles: 0,
                xor_opcode: 0,
                last_line: None,
                line_writes: Vec::new(),
            }
        }

        fn load(&mut self, addr: u16, bytes: &[u8]) {
            let start = usize::from(addr);
            self.mem[start..start + bytes.len()].copy_from_slice(bytes);
        }

        fn set_vec(&mut self, vec: u16, target: u16) {
            let [hi, lo] = target.to_be_bytes();
            self.mem[usize::from(vec)] = hi;
            self.mem[usize::from(vec.wrapping_add(1))] = lo;
        }
    }

    impl Bus for TestBus {
        fn read(&mut self, addr: u16) -> u8 {
            self.mem[usize::from(addr)]
        }

        fn fetch_opcode(&mut self, addr: u16) -> u8 {
            self.mem[usize::from(addr)] ^ self.xor_opcode
        }

        fn write(&mut self, addr: u16, val: u8) {
            self.mem[usize::from(addr)] = val;
        }

        fn idle(&mut self, cycles: u32) {
            self.idle_cycles += cycles;
        }

        fn set_line(&mut self, val: u8) {
            self.last_line = Some(val);
            self.line_writes.push(val);
        }
    }

    #[test]
    fn hd6309_reset_and_native_mode_switch() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        // LDMD #$03 (native mode + FIRQ full stack), NOP
        bus.load(0x1000, &[0x11, 0x3D, 0x03, 0x12]);

        let mut cpu = Cpu::new();
        cpu.v = 0xCAFE;
        cpu.reset(&mut bus);
        assert_eq!(cpu.pc, 0x1000);
        assert_eq!(cpu.v, 0xCAFE, "V register must be preserved across reset");
        assert!(!cpu.is_native());

        let c1 = cpu.step(&mut bus);
        assert_eq!(c1, 5);
        assert!(cpu.is_native());
        assert_eq!(cpu.md, md::NATIVE | md::FIRQ_MODE);

        // NOP takes 1 cycle in native mode vs 2 in emulation mode.
        let c2 = cpu.step(&mut bus);
        assert_eq!(c2, 1);
    }

    #[test]
    fn hd6309_quad_and_w_registers_and_sexw() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x2000);
        // LDQ #$12345678
        // STQ $3000
        // LDW #$8001
        // SEXW -> D = $FFFF, Q = $FFFF8001
        // ADDW #$0002 -> W = $8003
        // SUBW #$0003 -> W = $8000
        bus.load(
            0x2000,
            &[
                0xCD, 0x12, 0x34, 0x56, 0x78, // LDQ #$12345678
                0x10, 0xFD, 0x30, 0x00, // STQ $3000
                0x10, 0x86, 0x80, 0x01, // LDW #$8001
                0x14, // SEXW
                0x10, 0x8B, 0x00, 0x02, // ADDW #$0002
                0x10, 0x80, 0x00, 0x03, // SUBW #$0003
            ],
        );

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);

        cpu.step(&mut bus);
        assert_eq!(cpu.q(), 0x1234_5678);
        assert_eq!((cpu.a, cpu.b, cpu.e, cpu.f), (0x12, 0x34, 0x56, 0x78));

        cpu.step(&mut bus);
        assert_eq!(&bus.mem[0x3000..0x3004], &[0x12, 0x34, 0x56, 0x78]);

        cpu.step(&mut bus);
        assert_eq!(cpu.w(), 0x8001);

        cpu.step(&mut bus);
        assert_eq!(cpu.d(), 0xFFFF);
        assert_ne!(cpu.cc & cc::N, 0);
        assert_eq!(cpu.cc & cc::Z, 0);

        cpu.step(&mut bus);
        assert_eq!(cpu.w(), 0x8003);

        cpu.step(&mut bus);
        assert_eq!(cpu.w(), 0x8000);
    }

    #[test]
    fn hd6309_muld_divd_divq_and_div0_trap() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.set_vec(vector::TRAP, 0x4000);
        // LDD #-300 ($FED4), MULD #1000 ($03E8) -> Q = -300_000 ($FFFB_6C20)
        // DIVQ #1000 ($03E8) -> W = -300 ($FED4), D = 0
        // LDD #-100 ($FF9C), DIVD #7 -> B = -14 ($F2), A = -2 ($FE)
        // DIVD #0 -> TRAP to $4000 with MD.DIV0 set
        bus.load(
            0x1000,
            &[
                0xCC, 0xFE, 0xD4, // LDD #-300
                0x11, 0x8F, 0x03, 0xE8, // MULD #1000
                0x11, 0x8E, 0x03, 0xE8, // DIVQ #1000
                0xCC, 0xFF, 0x9C, // LDD #-100
                0x11, 0x8D, 0x07, // DIVD #7
                0x11, 0x8D, 0x00, // DIVD #0 -> trap
            ],
        );
        // At trap handler: BITMD #$80 (checks DIV0 and clears it)
        bus.load(0x4000, &[0x11, 0x3C, 0x80]);

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.s = 0x0800;

        cpu.step(&mut bus); // LDD
        cpu.step(&mut bus); // MULD
        assert_eq!(cpu.q() as i32, -300_000);
        assert_ne!(cpu.cc & cc::N, 0);

        cpu.step(&mut bus); // DIVQ
        assert_eq!(cpu.w() as i16, -300);
        assert_eq!(cpu.d(), 0);
        assert_eq!(cpu.cc & cc::V, 0);

        cpu.step(&mut bus); // LDD
        cpu.step(&mut bus); // DIVD #7
        assert_eq!(cpu.b as i8, -14);
        assert_eq!(cpu.a as i8, -2);
        assert_eq!(cpu.cc & cc::V, 0);

        cpu.step(&mut bus); // DIVD #0 -> TRAP
        assert_eq!(cpu.pc, 0x4000);
        assert_ne!(cpu.md & md::DIV0, 0);

        cpu.step(&mut bus); // BITMD #$80
        assert_eq!(cpu.cc & cc::Z, 0, "DIV0 was set so Z must be 0");
        assert_eq!(cpu.md & md::DIV0, 0, "BITMD must clear DIV0");
    }

    #[test]
    fn hd6309_illegal_opcode_trap() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.set_vec(vector::TRAP, 0x5000);
        bus.load(0x1000, &[0x15]); // Illegal Page 1 opcode
        bus.load(0x5000, &[0x11, 0x3C, 0x40]); // BITMD #$40

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.s = 0x0400;

        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x5000);
        assert_ne!(cpu.md & md::ILLEGAL, 0);

        cpu.step(&mut bus);
        assert_eq!(cpu.cc & cc::Z, 0);
        assert_eq!(cpu.md & md::ILLEGAL, 0);
    }

    #[test]
    fn hd6309_tfm_all_four_modes() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.load(0x2000, &[0x11, 0x22, 0x33, 0x44]);

        // 1) TFM X+, Y+ ($11 $38 $12)
        // 2) TFM X-, Y- ($11 $39 $12)
        // 3) TFM X+, Y  ($11 $3A $12)
        // 4) TFM X, Y+  ($11 $3B $12)
        bus.load(
            0x1000,
            &[
                0x11, 0x38, 0x12, // X+ -> Y+
                0x11, 0x39, 0x12, // X- -> Y-
                0x11, 0x3A, 0x12, // X+ -> Y
                0x11, 0x3B, 0x12, // X  -> Y+
            ],
        );

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);

        // Mode 1: copy 4 bytes 0x2000..0x2004 -> 0x2100..0x2104
        cpu.x = 0x2000;
        cpu.y = 0x2100;
        cpu.set_w(4);
        let c = cpu.step(&mut bus);
        assert_eq!(c, 6 + 3 * 4);
        assert_eq!(&bus.mem[0x2100..0x2104], &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!((cpu.x, cpu.y, cpu.w()), (0x2004, 0x2104, 0));

        // Mode 2: copy backwards from 0x2003 down to 0x2203
        cpu.x = 0x2003;
        cpu.y = 0x2203;
        cpu.set_w(4);
        cpu.step(&mut bus);
        assert_eq!(&bus.mem[0x2200..0x2204], &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!((cpu.x, cpu.y, cpu.w()), (0x1FFF, 0x21FF, 0));

        // Mode 3: X+ -> fixed Y (final byte 0x44 lands at 0x2300)
        cpu.x = 0x2000;
        cpu.y = 0x2300;
        cpu.set_w(4);
        cpu.step(&mut bus);
        assert_eq!(bus.mem[0x2300], 0x44);
        assert_eq!((cpu.x, cpu.y, cpu.w()), (0x2004, 0x2300, 0));

        // Mode 4: fixed X (0x2001 = 0x22) -> Y+ (fill 3 bytes at 0x2400..0x2403)
        cpu.x = 0x2001;
        cpu.y = 0x2400;
        cpu.set_w(3);
        cpu.step(&mut bus);
        assert_eq!(&bus.mem[0x2400..0x2403], &[0x22, 0x22, 0x22]);
        assert_eq!((cpu.x, cpu.y, cpu.w()), (0x2001, 0x2403, 0));
    }

    #[test]
    fn hd6309_bit_ops_aim_oim_eim_tim_and_band_stbt() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.mem[0x0040] = 0b1010_0101;
        // OIM #$0F, <$40 -> 0b1010_1111
        // AIM #$F0, <$40 -> 0b1010_0000
        // EIM #$FF, <$40 -> 0b0101_1111
        // TIM #$80, <$40 -> Z=1, memory unchanged
        // LDBT A, 2, 0, <$40 (post = (1<<6)|(2<<3)|0 = 0x50): A[2] = mem[0] (1)
        // BAND A, 2, 7, <$40 (post = (1<<6)|(2<<3)|7 = 0x57): A[2] &= mem[7] (0) -> 0
        // BOR  A, 3, 1, <$40 (post = (1<<6)|(3<<3)|1 = 0x59): A[3] |= mem[1] (1) -> 1
        // STBT A, 3, 7, <$40 (post = (1<<6)|(3<<3)|7 = 0x5F): mem[7] = A[3] (1) -> 0b1101_1111
        bus.load(
            0x1000,
            &[
                0x01, 0x0F, 0x40, // OIM
                0x02, 0xF0, 0x40, // AIM
                0x05, 0xFF, 0x40, // EIM
                0x0B, 0x80, 0x40, // TIM
                0x11, 0x36, 0x50, 0x40, // LDBT
                0x11, 0x30, 0x57, 0x40, // BAND
                0x11, 0x32, 0x59, 0x40, // BOR
                0x11, 0x37, 0x5F, 0x40, // STBT
            ],
        );

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.a = 0;

        cpu.step(&mut bus);
        assert_eq!(bus.mem[0x0040], 0b1010_1111);

        cpu.step(&mut bus);
        assert_eq!(bus.mem[0x0040], 0b1010_0000);

        cpu.step(&mut bus);
        assert_eq!(bus.mem[0x0040], 0b0101_1111);

        cpu.step(&mut bus);
        assert_ne!(cpu.cc & cc::Z, 0);
        assert_eq!(bus.mem[0x0040], 0b0101_1111);

        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0b0000_0100);

        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0b0000_0000);

        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0b0000_1000);

        cpu.step(&mut bus);
        assert_eq!(bus.mem[0x0040], 0b1101_1111);
    }

    #[test]
    fn hd6309_inter_register_ops_and_v_zero_regs() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        // ADDR D, X ($10 $30 $01): X = X + D
        // SUBR W, V ($10 $32 $67): V = V - W
        // ORR  E, F ($10 $35 $EF): F = F | E
        // EORR A, A ($10 $36 $88): A = A ^ A = 0
        // CMPR X, Y ($10 $37 $12): compare Y - X
        // TFR  0, X ($1F $C1): X = 0
        bus.load(
            0x1000,
            &[
                0x10, 0x30, 0x01, // ADDR D, X
                0x10, 0x32, 0x67, // SUBR W, V
                0x10, 0x35, 0xEF, // ORR E, F
                0x10, 0x36, 0x88, // EORR A, A
                0x10, 0x37, 0x12, // CMPR X, Y
                0x1F, 0xC1, // TFR 0, X
            ],
        );

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.set_d(0x0100);
        cpu.x = 0x1234;
        cpu.y = 0x1334;
        cpu.set_w(0x0050);
        cpu.v = 0x0250;

        cpu.step(&mut bus);
        assert_eq!(cpu.x, 0x1334);

        cpu.step(&mut bus);
        assert_eq!(cpu.v, 0x0200);

        cpu.e = 0xA0;
        cpu.f = 0x05;
        cpu.step(&mut bus);
        assert_eq!(cpu.f, 0xA5);

        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0);
        assert_ne!(cpu.cc & cc::Z, 0);

        cpu.step(&mut bus);
        assert_ne!(cpu.cc & cc::Z, 0, "Y == X should set Z");

        cpu.step(&mut bus);
        assert_eq!(cpu.x, 0);
    }

    #[test]
    fn hd6309_native_mode_interrupt_stacks_e_and_f() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.set_vec(vector::IRQ, 0x2000);
        bus.load(0x1000, &[0x11, 0x3D, 0x01, 0x1C, 0xEF, 0x12]); // LDMD #$01, ANDCC #$EF, NOP
        // IRQ handler: clobber E and F, then RTI
        bus.load(0x2000, &[0x11, 0x4F, 0x11, 0x5F, 0x3B]); // CLRE, CLRF, RTI

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.s = 0x0500;
        cpu.e = 0xAB;
        cpu.f = 0xCD;

        cpu.step(&mut bus); // LDMD #$01
        cpu.step(&mut bus); // ANDCC #$EF (enable IRQ)
        cpu.set_irq(true);

        let c = cpu.step(&mut bus); // Service IRQ
        assert_eq!(c, 21);
        assert_eq!(cpu.pc, 0x2000);
        assert_eq!(cpu.s, 0x0500 - 14, "Native mode pushes 14 bytes including E and F");

        cpu.set_irq(false);
        cpu.step(&mut bus); // CLRE
        cpu.step(&mut bus); // CLRF
        assert_eq!((cpu.e, cpu.f), (0, 0));

        let c_rti = cpu.step(&mut bus); // RTI
        assert_eq!(c_rti, 17);
        assert_eq!((cpu.e, cpu.f), (0xAB, 0xCD), "RTI must restore E and F in native mode");
        assert_eq!(cpu.s, 0x0500);
    }

    #[test]
    fn hd6309_w_and_efw_indexed_addressing() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.mem[0x3000] = 0x42;
        bus.mem[0x3002] = 0x99;
        bus.mem[0x3010] = 0x77;
        // LDA ,W++ (A6 CF) -> A = 0x42, W = 0x3002
        // LDB ,W   (E6 8F) -> B = 0x99
        // LDA E,X  (A6 87) -> X=0x3000, E=0x10 -> A = 0x77
        bus.load(0x1000, &[0xA6, 0xCF, 0xE6, 0x8F, 0xA6, 0x87]);

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.set_w(0x3000);
        cpu.x = 0x3000;

        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0x42);
        assert_eq!(cpu.w(), 0x3002);

        cpu.step(&mut bus);
        assert_eq!(cpu.b, 0x99);

        cpu.e = 0x10;
        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0x77);
    }

    #[test]
    fn konami_052001_opcode_descramble_and_setline() {
        let mut bus = TestBus::new();
        bus.xor_opcode = 0xA5;
        bus.set_vec(vector::RESET, 0x1000);
        // Program:
        //   $10 $55 -> LDA #$55 (only opcode $10 is scrambled with ^0xA5; immediate $55 is raw!)
        //   $38 $07 -> SETLINE #$07
        //   $39 $07 $20 $00 -> SETLINE >$2000 (extended addressing postbyte $07)
        bus.mem[0x2000] = 0x1B;
        bus.load(0x1000, &[0x10 ^ 0xA5, 0x55, 0x38 ^ 0xA5, 0x07, 0x39 ^ 0xA5, 0x07, 0x20, 0x00]);

        let mut cpu = Cpu::with_variant(Variant::Konami052001);
        cpu.reset(&mut bus);

        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0x55, "Immediate operand must not be descrambled");

        cpu.step(&mut bus);
        assert_eq!(bus.last_line, Some(0x07));

        cpu.step(&mut bus);
        assert_eq!(bus.line_writes, vec![0x07, 0x1B]);
    }

    #[test]
    fn konami_052001_lmul_divx_bmove_move_bset() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.load(0x2000, &[0xAA, 0xBB, 0xCC, 0xDD]);
        bus.load(
            0x1000,
            &[
                0xB0, // ABX: X += B
                0xB2, // SEX: sign-extend B into A
                0xB3, // MUL: D = A * B
                0xB4, // LMUL: X * Y -> X:Y
                0xB5, // DIVX: X / B -> X=quot, B=rem
                0xB7, // MOVE: 1 byte [Y++] -> [X++], U--
                0xB6, // BMOVE: U bytes [Y++] -> [X++]
                0xCF, // BSET: fill U bytes at [X++] with A
                0xD0, // BSETW: fill U words at [X+=2] with D
            ],
        );

        let mut cpu = Cpu::with_variant(Variant::Konami052001);
        cpu.reset(&mut bus);

        // ABX
        cpu.x = 0x1000;
        cpu.b = 0x23;
        cpu.step(&mut bus);
        assert_eq!(cpu.x, 0x1023);

        // SEX
        cpu.b = 0x80;
        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0xFF);

        // MUL
        cpu.a = 0x10;
        cpu.b = 0x20;
        cpu.step(&mut bus);
        assert_eq!(cpu.d(), 0x0200);

        // LMUL: 0x1234 * 0x5678 = 0x0626_0060
        cpu.x = 0x1234;
        cpu.y = 0x5678;
        cpu.step(&mut bus);
        assert_eq!((cpu.x, cpu.y), (0x0626, 0x0060));

        // DIVX: 1000 / 7 = 142 rem 6
        cpu.x = 1000;
        cpu.b = 7;
        cpu.step(&mut bus);
        assert_eq!((cpu.x, cpu.b), (142, 6));

        // MOVE: 1 byte from 0x2000 -> 0x2100
        cpu.y = 0x2000;
        cpu.x = 0x2100;
        cpu.u = 4;
        cpu.step(&mut bus);
        assert_eq!(bus.mem[0x2100], 0xAA);
        assert_eq!((cpu.y, cpu.x, cpu.u), (0x2001, 0x2101, 3));

        // BMOVE: remaining 3 bytes from 0x2001 -> 0x2101
        cpu.step(&mut bus);
        assert_eq!(&bus.mem[0x2100..0x2104], &[0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(cpu.u, 0);

        // BSET: fill 3 bytes at 0x2200 with 0x5A
        cpu.x = 0x2200;
        cpu.u = 3;
        cpu.a = 0x5A;
        cpu.step(&mut bus);
        assert_eq!(&bus.mem[0x2200..0x2203], &[0x5A, 0x5A, 0x5A]);

        // BSETW: fill 2 words at 0x2300 with 0xBEEF
        cpu.x = 0x2300;
        cpu.u = 2;
        cpu.set_d(0xBEEF);
        cpu.step(&mut bus);
        assert_eq!(&bus.mem[0x2300..0x2304], &[0xBE, 0xEF, 0xBE, 0xEF]);
    }

    #[test]
    fn konami_052001_shifts_loops_and_abs() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.mem[0x2500] = 0x00;
        bus.mem[0x2501] = 0x05;
        // BE 04       -> ASLD #4
        // B8 02       -> LSRD #2
        // BF 07 25 00 -> ASLW >$2500, A (indexed shifts memory word by A & 0x0F)
        // CC          -> ABSA
        // CD          -> ABSB
        // CE          -> ABSD
        // AC FE       -> DECBJNZ -2 (loops until B == 0)
        // AD FE       -> DECXJNZ -2 (loops until X == 0)
        bus.load(
            0x1000,
            &[
                0xBE, 0x04, 0xB8, 0x02, 0xBF, 0x07, 0x25, 0x00, 0xCC, 0xCD, 0xCE, 0xAC, 0xFE, 0xAD,
                0xFE,
            ],
        );

        let mut cpu = Cpu::with_variant(Variant::Konami052001);
        cpu.reset(&mut bus);
        cpu.set_d(0x0015);

        cpu.step(&mut bus); // ASLD #4 -> 0x0150
        assert_eq!(cpu.d(), 0x0150);

        cpu.step(&mut bus); // LSRD #2 -> 0x0054
        assert_eq!(cpu.d(), 0x0054);

        cpu.a = 0x13; // masked to 3 bits: 0x0005 << 3 = 0x0028
        cpu.step(&mut bus); // ASLW >$2500, A
        assert_eq!((bus.mem[0x2500], bus.mem[0x2501]), (0x00, 0x28));

        cpu.a = (-42i8) as u8;
        cpu.step(&mut bus); // ABSA -> 42
        assert_eq!(cpu.a, 42);

        cpu.b = (-17i8) as u8;
        cpu.step(&mut bus); // ABSB -> 17
        assert_eq!(cpu.b, 17);

        cpu.set_d((-1234i16) as u16);
        cpu.step(&mut bus); // ABSD -> 1234
        assert_eq!(cpu.d(), 1234);

        cpu.b = 3;
        cpu.step(&mut bus); // B=2, loops back
        assert_eq!(cpu.pc, 0x100B);
        cpu.step(&mut bus); // B=1, loops back
        assert_eq!(cpu.pc, 0x100B);
        cpu.step(&mut bus); // B=0, falls through
        assert_eq!(cpu.pc, 0x100D);
        assert_eq!(cpu.b, 0);

        cpu.x = 2;
        cpu.step(&mut bus); // X=1, loops back
        assert_eq!(cpu.pc, 0x100D);
        cpu.step(&mut bus); // X=0, falls through
        assert_eq!(cpu.pc, 0x100F);
        assert_eq!(cpu.x, 0);
    }

    #[test]
    fn savestate_round_trip_both_variants() {
        for variant in [Variant::Hd6309, Variant::Konami052001] {
            let mut cpu = Cpu::with_variant(variant);
            cpu.a = 0x11;
            cpu.b = 0x22;
            cpu.e = 0x33;
            cpu.f = 0x44;
            cpu.x = 0x5566;
            cpu.y = 0x7788;
            cpu.u = 0x99AA;
            cpu.s = 0xBBCC;
            cpu.v = 0xDDEE;
            cpu.pc = 0x1234;
            cpu.dp = 0x56;
            cpu.cc = cc::I | cc::N | cc::C;
            cpu.md = md::NATIVE | md::FIRQ_MODE;
            cpu.set_irq(true);

            let mut save = StateIo::save();
            cpu.state(&mut save);
            let bytes = save.into_bytes();

            let mut restored = Cpu::new();
            let mut load = StateIo::load(bytes);
            restored.state(&mut load);
            assert!(load.failed().is_none());
            assert_eq!(cpu, restored);
        }
    }

    #[test]
    fn hd6309_e_f_and_d_memory_alu_and_stack_w() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.load(
            0x1000,
            &[
                0x11, 0x86, 0x20, // LDE #$20
                0x11, 0x8B, 0x15, // ADDE #$15 -> E=$35
                0x11, 0x80, 0x05, // SUBE #$05 -> E=$30
                0x11, 0x97, 0x40, // STE <$40
                0x11, 0xC6, 0x10, // LDF #$10
                0x11, 0xCB, 0x08, // ADDF #$08 -> F=$18
                0x11, 0xC0, 0x03, // SUBF #$03 -> F=$15
                0x11, 0xD7, 0x41, // STF <$41
                0x10, 0x38, // PSHSW
                0x10, 0x5F, // CLRW
                0x10, 0x39, // PULSW -> restores W=$3015
                0x10, 0x3A, // PSHUW
                0x10, 0x53, // COMW -> $CFEA
                0x10, 0x3B, // PULUW -> restores W=$3015
            ],
        );

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.s = 0x0400;
        cpu.u = 0x0500;

        for _ in 0..8 {
            cpu.step(&mut bus);
        }
        assert_eq!((cpu.e, cpu.f), (0x30, 0x15));
        assert_eq!((bus.mem[0x0040], bus.mem[0x0041]), (0x30, 0x15));

        cpu.step(&mut bus); // PSHSW
        assert_eq!(cpu.s, 0x03FE);
        cpu.step(&mut bus); // CLRW
        assert_eq!(cpu.w(), 0);
        cpu.step(&mut bus); // PULSW
        assert_eq!(cpu.w(), 0x3015);

        cpu.step(&mut bus); // PSHUW
        cpu.step(&mut bus); // COMW
        assert_eq!(cpu.w(), !0x3015);
        cpu.step(&mut bus); // PULUW
        assert_eq!(cpu.w(), 0x3015);
    }

    #[test]
    fn hd6309_d_alu_and_inherent_d_w_e_f_ops() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.load(
            0x1000,
            &[
                0xCC, 0x0F, 0xF0, // LDD #$0FF0
                0x10, 0x84, 0x00, 0xFF, // ANDD #$00FF -> $00F0
                0x10, 0x8A, 0xF0, 0x00, // ORD  #$F000 -> $F0F0
                0x10, 0x88, 0xFF, 0xFF, // EORD #$FFFF -> $0F0F
                0x10, 0x89, 0x00, 0x01, // ADCD #$0001 -> $0F10 (C=0)
                0x10, 0x82, 0x00, 0x10, // SBCD #$0010 -> $0F00
                0x10, 0x48, // ASLD -> $1E00
                0x10, 0x44, // LSRD -> $0F00
                0x10, 0x4C, // INCD -> $0F01
                0x10, 0x4A, // DECD -> $0F00
                0x10, 0x40, // NEGD -> $F100
                0x10, 0x47, // ASRD -> $F880
                0x10, 0x5C, // INCW -> $0001
                0x10, 0x5A, // DECW -> $0000
                0x11, 0x4C, // INCE -> $01
                0x11, 0x5C, // INCF -> $01
            ],
        );

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.cc &= !cc::C;

        for _ in 0..6 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.d(), 0x0F00);

        cpu.step(&mut bus); // ASLD
        assert_eq!(cpu.d(), 0x1E00);
        cpu.step(&mut bus); // LSRD
        assert_eq!(cpu.d(), 0x0F00);
        cpu.step(&mut bus); // INCD
        assert_eq!(cpu.d(), 0x0F01);
        cpu.step(&mut bus); // DECD
        assert_eq!(cpu.d(), 0x0F00);
        cpu.step(&mut bus); // NEGD
        assert_eq!(cpu.d(), 0xF100);
        cpu.step(&mut bus); // ASRD
        assert_eq!(cpu.d(), 0xF880);

        cpu.step(&mut bus); // INCW
        assert_eq!(cpu.w(), 1);
        cpu.step(&mut bus); // DECW
        assert_eq!(cpu.w(), 0);
        assert_ne!(cpu.cc & cc::Z, 0);

        cpu.step(&mut bus); // INCE
        cpu.step(&mut bus); // INCF
        assert_eq!((cpu.e, cpu.f), (1, 1));
    }

    #[test]
    fn hd6309_firq_mode_fast_vs_full_stack() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.set_vec(vector::FIRQ, 0x3000);
        // Enable FIRQ in emulation mode (fast stack = 3 bytes)
        bus.load(0x1000, &[0x1C, 0xBF, 0x12, 0x11, 0x3D, 0x03, 0x1C, 0xBF, 0x12]);
        bus.load(0x3000, &[0x3B]); // RTI

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.s = 0x0600;

        cpu.step(&mut bus); // ANDCC #$BF (unmask FIRQ)
        cpu.set_firq(true);
        let c1 = cpu.step(&mut bus); // Fast FIRQ
        assert_eq!(c1, 10);
        assert_eq!(cpu.s, 0x0600 - 3, "MD.FIRQ_MODE=0 stacks only CC+PC");
        assert_eq!(cpu.cc & cc::E, 0);

        cpu.set_firq(false);
        cpu.step(&mut bus); // RTI
        assert_eq!(cpu.s, 0x0600);

        cpu.step(&mut bus); // NOP
        cpu.step(&mut bus); // LDMD #$03 (native + FIRQ full stack)
        cpu.step(&mut bus); // ANDCC #$BF
        cpu.set_firq(true);
        let c2 = cpu.step(&mut bus); // Full-stack native FIRQ
        assert_eq!(c2, 21);
        assert_eq!(cpu.s, 0x0600 - 14, "MD.FIRQ_MODE=1 + native stacks all 14 bytes");
        assert_ne!(cpu.cc & cc::E, 0);
    }

    #[test]
    fn hd6309_divd_and_divq_overflows() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        // DIVD soft overflow: 200 / 1 = 200 (fits unsigned 8-bit, overflows signed i8 -> V=1, B=200)
        // DIVD hard overflow: 1000 / 1 = 1000 (> 255 -> V=1, D unchanged)
        // DIVQ soft overflow: 40000 / 1 = 40000 (V=1, W=40000, D=0)
        // DIVQ hard overflow: 100000 / 1 = 100000 (V=1, Q unchanged)
        bus.load(
            0x1000,
            &[
                0x11, 0x8D, 0x01, // DIVD #1
                0x11, 0x8D, 0x01, // DIVD #1
                0x11, 0x8E, 0x00, 0x01, // DIVQ #1
                0x11, 0x8E, 0x00, 0x01, // DIVQ #1
            ],
        );

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);

        cpu.set_d(200);
        cpu.step(&mut bus);
        assert_ne!(cpu.cc & cc::V, 0);
        assert_eq!((cpu.a, cpu.b), (0, 200));

        cpu.set_d(1000);
        cpu.step(&mut bus);
        assert_ne!(cpu.cc & cc::V, 0);
        assert_eq!(cpu.d(), 1000, "Hard overflow must leave D unchanged");

        cpu.set_q(40_000);
        cpu.step(&mut bus);
        assert_ne!(cpu.cc & cc::V, 0);
        assert_eq!((cpu.d(), cpu.w()), (0, 40_000));

        cpu.set_q(100_000);
        cpu.step(&mut bus);
        assert_ne!(cpu.cc & cc::V, 0);
        assert_eq!(cpu.q(), 100_000, "Hard overflow must leave Q unchanged");
    }

    #[test]
    fn hd6309_biand_bior_beor_bieor_and_indexed_aim_oim() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.mem[0x0020] = 0b0000_0101; // bit0=1, bit1=0, bit2=1
        bus.mem[0x2000] = 0x0F;
        bus.load(
            0x1000,
            &[
                // BIAND A, 0, 1, <$20: A[0] &= !mem[1] (!0=1) -> keeps 1
                0x11, 0x31, 0x41, 0x20,
                // BIOR  A, 1, 1, <$20: A[1] |= !mem[1] (!0=1) -> sets bit 1
                0x11, 0x33, 0x49, 0x20,
                // BEOR  A, 0, 0, <$20: A[0] ^= mem[0] (1^1=0) -> clears bit 0
                0x11, 0x34, 0x40, 0x20,
                // BIEOR A, 2, 1, <$20: A[2] ^= !mem[1] (0^1=1) -> sets bit 2
                0x11, 0x35, 0x51, 0x20,
                // OIM #$F0, ,X ($61 $F0 $84) -> mem[0x2000] = 0xFF
                0x61, 0xF0, 0x84,
                // AIM #$55, $2000 ($72 $55 $20 $00) -> mem[0x2000] = 0x55
                0x72, 0x55, 0x20, 0x00,
            ],
        );

        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.a = 0b0000_0001;
        cpu.x = 0x2000;

        cpu.step(&mut bus); // BIAND -> A=0b001
        assert_eq!(cpu.a, 0b0000_0001);
        cpu.step(&mut bus); // BIOR -> A=0b011
        assert_eq!(cpu.a, 0b0000_0011);
        cpu.step(&mut bus); // BEOR -> A=0b010
        assert_eq!(cpu.a, 0b0000_0010);
        cpu.step(&mut bus); // BIEOR -> A=0b110
        assert_eq!(cpu.a, 0b0000_0110);
        cpu.step(&mut bus); // OIM idx
        assert_eq!(bus.mem[0x2000], 0xFF);
        cpu.step(&mut bus); // AIM ext
        assert_eq!(bus.mem[0x2000], 0x55);
    }

    #[test]
    fn konami_052001_indexed_modes_and_16bit_mem_ops() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.mem[0x3000] = 0x12;
        bus.mem[0x3001] = 0x34;
        // Pointer at 0x3100 -> 0x3000
        bus.mem[0x3100] = 0x30;
        bus.mem[0x3101] = 0x00;
        // Direct-page pointer at DP=0x08, offset 0x63 -> 0x0863 -> 0x3001
        bus.mem[0x0863] = 0x30;
        bus.mem[0x0864] = 0x01;
        bus.load(
            0x1000,
            &[
                // $12 $20 -> LDA ,X+ (post=$20: reg=X, auto-inc 1)
                0x12, 0x20,
                // $13 $0F $31 $00 -> LDB [$3100] (post=$0F: extended $07 | indirect $08)
                0x13, 0x0F, 0x31, 0x00,
                // $A6 $07 $30 $00 -> ASLW >$3000 (0x1234 << 1 = 0x2468)
                0xA6, 0x07, 0x30, 0x00, // $C7 $07 $30 $00 -> INCW >$3000 (0x2469)
                0xC7, 0x07, 0x30, 0x00,
                // $12 $CC $63 -> LDA [<$63] (direct $C4 | indirect $08 -> [0x0863] = [0x3001] = 0x69)
                0x12, 0xCC, 0x63, // $B5 -> DIVX with B=0 -> X=0xFFFF, B=0, C=1
                0xB5,
            ],
        );

        let mut cpu = Cpu::with_variant(Variant::Konami052001);
        cpu.reset(&mut bus);
        cpu.x = 0x3000;
        cpu.dp = 0x08;

        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0x12);
        assert_eq!(cpu.x, 0x3001);

        cpu.step(&mut bus);
        assert_eq!(cpu.b, 0x12);

        cpu.step(&mut bus);
        assert_eq!((bus.mem[0x3000], bus.mem[0x3001]), (0x24, 0x68));

        cpu.step(&mut bus);
        assert_eq!((bus.mem[0x3000], bus.mem[0x3001]), (0x24, 0x69));

        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0x69);

        cpu.b = 0;
        cpu.step(&mut bus);
        assert_eq!((cpu.x, cpu.b), (0xFFFF, 0));
        assert_ne!(cpu.cc & cc::C, 0);
    }

    #[test]
    fn konami_052001_all_indexed_postbytes_and_real_rom_traces() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x8000);
        // Real traces from Aliens & Haunted Castle reset sequences + PC-relative & accum offsets:
        // $8000: 10 11          -> LDA #$11
        // $8002: 3A 07 7C 00    -> STA >$7C00 (extended $07)
        // $8006: 3A C4 63       -> STA <$63   (direct $C4, DP=$08 -> $0863)
        // $8009: 3A 50          -> STA ,U+    (U auto-inc $50)
        // $800B: 08 24 FF       -> LEAX -1,X  (n8,X $24)
        // $800E: 3A 26          -> STA ,X     (zero offset ,X $26)
        // $8010: 36 20          -> CMPA ,X+   (auto-inc ,X+ $20)
        // $8012: 3A 22          -> STA ,-X    (pre-dec ,-X $22)
        // $8014: 09 35 01 00    -> LEAY $0100,Y (n16,Y $35)
        // $8018: 08 74 08       -> LEAX 8,PC  (PC-rel n8: base PC is $801A before fetching $08 -> $8022)
        // $801B: 09 75 00 10    -> LEAY $10,PC (PC-rel n16: base PC is $801D before fetching $0010 -> $802D)
        // $801F: 12 A0          -> LDA A,X    (signed A offset from X: $A0)
        // $8021: 13 B1          -> LDB B,Y    (signed B offset from Y: $B1)
        // $8023: 12 D7          -> LDA D,U    (16-bit D offset from U: $D7)
        // $8025: 13 61          -> LDB ,S++   (S double auto-inc $61)
        // $8027: 12 63          -> LDA ,--S   (S double pre-dec $63)
        bus.load(
            0x8000,
            &[
                0x10, 0x11, 0x3A, 0x07, 0x7C, 0x00, 0x3A, 0xC4, 0x63, 0x3A, 0x50, 0x08, 0x24, 0xFF,
                0x3A, 0x26, 0x36, 0x20, 0x3A, 0x22, 0x09, 0x35, 0x01, 0x00, 0x08, 0x74, 0x08, 0x09,
                0x75, 0x00, 0x10, 0x12, 0xA0, 0x13, 0xB1, 0x12, 0xD7, 0x13, 0x61, 0x12, 0x63,
            ],
        );

        let mut cpu = Cpu::with_variant(Variant::Konami052001);
        cpu.reset(&mut bus);
        cpu.dp = 0x08;
        cpu.u = 0x2000;
        cpu.x = 0x2101;
        cpu.y = 0x3000;
        cpu.s = 0x4000;

        cpu.step(&mut bus); // LDA #$11
        assert_eq!(cpu.a, 0x11);
        cpu.step(&mut bus); // STA >$7C00
        assert_eq!(bus.mem[0x7C00], 0x11);
        cpu.step(&mut bus); // STA <$63
        assert_eq!(bus.mem[0x0863], 0x11);
        cpu.step(&mut bus); // STA ,U+
        assert_eq!(bus.mem[0x2000], 0x11);
        assert_eq!(cpu.u, 0x2001);
        cpu.step(&mut bus); // LEAX -1,X
        assert_eq!(cpu.x, 0x2100);
        cpu.step(&mut bus); // STA ,X
        assert_eq!(bus.mem[0x2100], 0x11);
        cpu.step(&mut bus); // CMPA ,X+
        assert_ne!(cpu.cc & cc::Z, 0);
        assert_eq!(cpu.x, 0x2101);
        cpu.a = 0x22;
        cpu.step(&mut bus); // STA ,-X
        assert_eq!(cpu.x, 0x2100);
        assert_eq!(bus.mem[0x2100], 0x22);
        cpu.step(&mut bus); // LEAY $0100,Y
        assert_eq!(cpu.y, 0x3100);
        cpu.step(&mut bus); // LEAX 8,PC (base $801A + 8 = $8022)
        assert_eq!(cpu.x, 0x8022);
        cpu.step(&mut bus); // LEAY $10,PC (base $801D + $10 = $802D)
        assert_eq!(cpu.y, 0x802D);

        // Accumulator offsets A,X / B,Y / D,U
        cpu.x = 0x5000;
        cpu.a = (-2i8) as u8;
        bus.mem[0x4FFE] = 0x05;
        cpu.step(&mut bus); // LDA A,X
        assert_eq!(cpu.a, 0x05);

        cpu.y = 0x5100;
        cpu.b = 0x04;
        bus.mem[0x5104] = 0x03;
        cpu.step(&mut bus); // LDB B,Y
        assert_eq!(cpu.b, 0x03);

        // Now D = 0x0503, U = 0x2001 -> U + D = 0x2504
        bus.mem[0x2504] = 0x99;
        cpu.step(&mut bus); // LDA D,U
        assert_eq!(cpu.a, 0x99);

        // ,S++ and ,--S
        bus.mem[0x4000] = 0x77;
        cpu.step(&mut bus); // LDB ,S++
        assert_eq!(cpu.b, 0x77);
        assert_eq!(cpu.s, 0x4002);
        cpu.step(&mut bus); // LDA ,--S
        assert_eq!(cpu.a, 0x77);
        assert_eq!(cpu.s, 0x4000);
    }

    #[test]
    fn konami_052001_exg_tfr_register_encoding() {
        let mut bus = TestBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        // Konami EXG/TFR: bit7=0 is EXG, bit7=1 is TFR; low nibble=src, high nibble=dst.
        // Regs: 0=A (reads 0x1000|A), 1=D(read)/B(write), 2=X, 3=Y, 4=DP, 5=U, 6=S, 7=PC.
        bus.load(
            0x1000,
            &[
                0x3F, 0xA1, // TFR D, X (bit7=1, src=1(D), dst=2(X)) -> X = D
                0x3F, 0x92, // TFR X, B (bit7=1, src=2(X), dst=1(B)) -> B = X as u8
                0x3E, 0x32, // EXG X, Y (bit7=0, r1=2(X), r2=3(Y)) -> swap X and Y
                0x3E, 0x10, // EXG A, B (bit7=0, r1=0(A), r2=1(B)) -> swap A and B
                0x3F, 0xE5, // TFR U, S (bit7=1, src=5(U), dst=6(S)) -> S = U
                0x3F, 0xA0, // TFR A, X (bit7=1, src=0(A), dst=2(X)) -> X = 0x1000 | A
                0x3F, 0xC0, // TFR A, DP (bit7=1, src=0(A), dst=4(DP)) -> DP = A
                0x3F, 0xF3, // TFR Y, PC (bit7=1, src=3(Y), dst=7(PC)) -> PC = Y
            ],
        );

        let mut cpu = Cpu::with_variant(Variant::Konami052001);
        cpu.reset(&mut bus);
        cpu.a = 0x12;
        cpu.b = 0x34;
        cpu.y = 0x5678;
        cpu.u = 0x9ABC;

        cpu.step(&mut bus); // TFR D, X
        assert_eq!(cpu.x, 0x1234);

        cpu.x = 0xAA55;
        cpu.step(&mut bus); // TFR X, B
        assert_eq!(cpu.b, 0x55);
        assert_eq!(cpu.a, 0x12);

        cpu.step(&mut bus); // EXG X, Y
        assert_eq!((cpu.x, cpu.y), (0x5678, 0xAA55));

        cpu.step(&mut bus); // EXG A, B
        assert_eq!((cpu.a, cpu.b), (0x55, 0x12));

        cpu.step(&mut bus); // TFR U, S
        assert_eq!(cpu.s, 0x9ABC);
        assert!(cpu.nmi_armed);

        cpu.step(&mut bus); // TFR A, X -> 0x1055
        assert_eq!(cpu.x, 0x1055);

        cpu.step(&mut bus); // TFR A, DP -> DP = 0x55
        assert_eq!(cpu.dp, 0x55);

        cpu.step(&mut bus); // TFR Y, PC -> PC = 0xAA55
        assert_eq!(cpu.pc, 0xAA55);
    }
}
