//! Motorola MC6809 / MC68A09 8-bit microprocessor core.
//!
//! Written from scratch from the *Motorola MC6809–MC6809E Microprocessor Programming Manual*
//! (M6809PM) and *MC6809 Data Sheet*.
//!
//! Every memory access invokes [`Bus::read`] or [`Bus::write`] (representing one E-clock bus
//! cycle), and internal CPU dead cycles invoke [`Bus::idle`], allowing exact E-cycle peripheral
//! synchronization while remaining fast for lazy-catchup buses.
#![forbid(unsafe_code)]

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

/// Hardware interrupt vectors at the top of the 64 KiB address space.
pub mod vector {
    /// Software Interrupt 3 (`SWI3`).
    pub const SWI3: u16 = 0xFFF2;
    /// Software Interrupt 2 (`SWI2`).
    pub const SWI2: u16 = 0xFFF4;
    /// Fast Interrupt Request (`FIRQ`).
    pub const FIRQ: u16 = 0xFFF6;
    /// Interrupt Request (`IRQ`).
    pub const IRQ: u16 = 0xFFF8;
    /// Software Interrupt (`SWI`).
    pub const SWI: u16 = 0xFFFA;
    /// Non-Maskable Interrupt (`NMI`).
    pub const NMI: u16 = 0xFFFC;
    /// Reset vector (`RESET`).
    pub const RESET: u16 = 0xFFFE;
}

/// Memory and timing interface between the MC6809 CPU and a host system bus.
pub trait Bus {
    /// Read one byte from `addr` (1 E-clock cycle).
    fn read(&mut self, addr: u16) -> u8;

    /// Fetch an instruction opcode or immediate byte from `addr` (1 E-clock cycle).
    ///
    /// Defaults to [`Bus::read`]; buses that distinguish code fetches from data reads (such as
    /// `forge-firmware` boundary watchers) may override this method.
    #[inline]
    fn fetch(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }

    /// Write one byte `val` to `addr` (1 E-clock cycle).
    fn write(&mut self, addr: u16, val: u8);

    /// Advance `cycles` internal CPU E-clock cycles without a bus transfer.
    fn idle(&mut self, _cycles: u32) {}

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
    fn write(&mut self, addr: u16, val: u8) {
        (**self).write(addr, val)
    }

    #[inline(always)]
    fn idle(&mut self, cycles: u32) {
        (**self).idle(cycles)
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u16) -> bool {
        (**self).read_is_pure(addr)
    }
}

/// Motorola MC6809 / MC68A09 processor state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// 8-bit accumulator A (high byte of D).
    pub a: u8,
    /// 8-bit accumulator B (low byte of D).
    pub b: u8,
    /// 16-bit index register X.
    pub x: u16,
    /// 16-bit index register Y.
    pub y: u16,
    /// 16-bit user stack pointer U.
    pub u: u16,
    /// 16-bit hardware stack pointer S.
    pub s: u16,
    /// 16-bit program counter PC.
    pub pc: u16,
    /// 8-bit direct page register DP.
    pub dp: u8,
    /// 8-bit condition code register CC.
    pub cc: u8,
    /// NMI is inhibited after reset until the first load of S (M6809PM).
    nmi_armed: bool,
    /// Latched negative edge on NMI input.
    nmi_latched: bool,
    /// Previous NMI line level for falling-edge detection.
    nmi_line: bool,
    /// Active-high internal representation of IRQ input (true = asserted).
    irq_line: bool,
    /// Active-high internal representation of FIRQ input (true = asserted).
    firq_line: bool,
    /// Waiting in `CWAI` (registers already stacked).
    cwai: bool,
    /// Waiting in `SYNC` for any interrupt edge/level.
    sync: bool,
    /// E-clock cycles since power on.
    cycles: u64,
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
        io.section(*b"6809", 2, |io, version| {
            self.a.state(io);
            self.b.state(io);
            self.x.state(io);
            self.y.state(io);
            self.u.state(io);
            self.s.state(io);
            self.pc.state(io);
            self.dp.state(io);
            self.cc.state(io);
            self.nmi_armed.state(io);
            self.nmi_latched.state(io);
            self.nmi_line.state(io);
            self.irq_line.state(io);
            self.firq_line.state(io);
            self.cwai.state(io);
            self.sync.state(io);
            if version >= 2 {
                self.cycles.state(io);
            }
        });
    }
}

/// Addressing result: effective address plus extra E-cycles consumed by address calculation.
#[derive(Clone, Copy)]
struct Ea {
    addr: u16,
    cycles: u32,
}

impl Cpu {
    /// Construct a CPU in its power-on state (call [`Cpu::reset`] to load the reset vector).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            a: 0,
            b: 0,
            x: 0,
            y: 0,
            u: 0,
            s: 0,
            pc: 0,
            dp: 0,
            cc: cc::I | cc::F,
            nmi_armed: false,
            nmi_latched: false,
            nmi_line: false,
            irq_line: false,
            firq_line: false,
            cwai: false,
            sync: false,
            cycles: 0,
            spin: spin::SpinCache::NONE,
        }
    }

    /// Perform a hardware reset: clear `DP`, mask `I` and `F`, disarm `NMI`, and fetch `PC`
    /// from `$FFFE–$FFFF`.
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
        self.cc = cc::I | cc::F;
        self.nmi_armed = false;
        self.nmi_latched = false;
        self.cwai = false;
        self.sync = false;
        let hi = bus.read(vector::RESET);
        let lo = bus.read(vector::RESET.wrapping_add(1));
        self.pc = u16::from_be_bytes([hi, lo]);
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
            let ran = self.step_body(&mut bus);
            self.cycles = self.cycles.wrapping_add(u64::from(ran));
            ran
        }
        #[cfg(not(feature = "dyn-bus"))]
        {
            let ran = self.step_body(bus);
            self.cycles = self.cycles.wrapping_add(u64::from(ran));
            ran
        }
    }

    /// E-clock cycles run since power on ([`Cpu::step`]'s results added up).
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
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
            return self.service_interrupt(bus, vector::FIRQ, false, cc::I | cc::F);
        }
        if self.irq_line && (self.cc & cc::I) == 0 {
            return self.service_interrupt(bus, vector::IRQ, true, cc::I);
        }

        if self.sync {
            if self.irq_line || self.firq_line {
                // Masked interrupt releases SYNC without vectoring (M6809PM).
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

        let op = self.fetch8(bus);
        match op {
            0x10 => {
                let op2 = self.fetch8(bus);
                self.exec_page2(bus, op2)
            }
            0x11 => {
                let op3 = self.fetch8(bus);
                self.exec_page3(bus, op3)
            }
            _ => self.exec_page1(bus, op),
        }
    }

    // ---- Bus & fetch helpers (every call accounts for its exact bus cycles) ----

    #[inline]
    fn fetch8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.fetch(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let hi = self.fetch8(bus);
        let lo = self.fetch8(bus);
        u16::from_be_bytes([hi, lo])
    }

    #[inline]
    fn read16(bus: &mut impl Bus, addr: u16) -> u16 {
        let hi = bus.read(addr);
        let lo = bus.read(addr.wrapping_add(1));
        u16::from_be_bytes([hi, lo])
    }

    #[inline]
    fn write16(bus: &mut impl Bus, addr: u16, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        bus.write(addr, hi);
        bus.write(addr.wrapping_add(1), lo);
    }

    #[inline]
    fn push_s8(&mut self, bus: &mut impl Bus, val: u8) {
        self.s = self.s.wrapping_sub(1);
        bus.write(self.s, val);
    }

    #[inline]
    fn push_s16(&mut self, bus: &mut impl Bus, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.push_s8(bus, lo);
        self.push_s8(bus, hi);
    }

    #[inline]
    fn pull_s8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.s);
        self.s = self.s.wrapping_add(1);
        v
    }

    #[inline]
    fn pull_s16(&mut self, bus: &mut impl Bus) -> u16 {
        let hi = self.pull_s8(bus);
        let lo = self.pull_s8(bus);
        u16::from_be_bytes([hi, lo])
    }

    #[inline]
    fn push_u8(&mut self, bus: &mut impl Bus, val: u8) {
        self.u = self.u.wrapping_sub(1);
        bus.write(self.u, val);
    }

    #[inline]
    fn push_u16(&mut self, bus: &mut impl Bus, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.push_u8(bus, lo);
        self.push_u8(bus, hi);
    }

    #[inline]
    fn pull_u8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.u);
        self.u = self.u.wrapping_add(1);
        v
    }

    #[inline]
    fn pull_u16(&mut self, bus: &mut impl Bus) -> u16 {
        let hi = self.pull_u8(bus);
        let lo = self.pull_u8(bus);
        u16::from_be_bytes([hi, lo])
    }

    fn push_entire(&mut self, bus: &mut impl Bus) {
        self.cc |= cc::E;
        self.push_s16(bus, self.pc);
        self.push_s16(bus, self.u);
        self.push_s16(bus, self.y);
        self.push_s16(bus, self.x);
        self.push_s8(bus, self.dp);
        self.push_s8(bus, self.b);
        self.push_s8(bus, self.a);
        self.push_s8(bus, self.cc);
    }

    fn service_interrupt(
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
            // Registers were already pushed by CWAI; only mask + vector fetch remain (9 cycles).
            bus.idle(7);
            9
        } else if entire {
            // 19 cycles total: 12 stack writes + 2 vector reads + 5 internal cycles.
            bus.idle(5);
            self.push_entire(bus);
            19
        } else {
            // FIRQ: 10 cycles total: 3 stack writes + 2 vector reads + 5 internal cycles.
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

    // ---- Addressing mode decoders ----

    #[inline]
    fn ea_direct(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch8(bus);
        u16::from_be_bytes([self.dp, lo])
    }

    #[inline]
    fn ea_extended(&mut self, bus: &mut impl Bus) -> u16 {
        self.fetch16(bus)
    }

    fn get_idx_reg(&self, rr: u8) -> u16 {
        match rr & 3 {
            0 => self.x,
            1 => self.y,
            2 => self.u,
            _ => self.s,
        }
    }

    fn set_idx_reg(&mut self, rr: u8, val: u16) {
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

    /// Decode an MC6809 indexed postbyte, returning `(effective_address, extra_cycles)`.
    /// Bus reads for postbyte/offset/indirect pointer are performed here; internal extra cycles
    /// are passed to `bus.idle(...)` so total cycles match M6809PM Table 4.
    fn ea_indexed(&mut self, bus: &mut impl Bus) -> Ea {
        let post = self.fetch8(bus);
        let rr = (post >> 5) & 3;
        if (post & 0x80) == 0 {
            // 5-bit signed offset (-16..=+15): 1 extra cycle beyond postbyte fetch.
            let off = ((post as i8) << 3) >> 3;
            let addr = self.get_idx_reg(rr).wrapping_add_signed(i16::from(off));
            bus.idle(1);
            return Ea { addr, cycles: 1 };
        }

        let indirect = (post & 0x10) != 0;
        let mode = post & 0x0F;
        let (mut addr, mut extra) = match mode {
            0x00 => {
                // ,R+ (+2)
                let base = self.get_idx_reg(rr);
                self.set_idx_reg(rr, base.wrapping_add(1));
                bus.idle(2);
                (base, 2)
            }
            0x01 => {
                // ,R++ (+3)
                let base = self.get_idx_reg(rr);
                self.set_idx_reg(rr, base.wrapping_add(2));
                bus.idle(3);
                (base, 3)
            }
            0x02 => {
                // ,-R (+2)
                let base = self.get_idx_reg(rr).wrapping_sub(1);
                self.set_idx_reg(rr, base);
                bus.idle(2);
                (base, 2)
            }
            0x03 => {
                // ,--R (+3)
                let base = self.get_idx_reg(rr).wrapping_sub(2);
                self.set_idx_reg(rr, base);
                bus.idle(3);
                (base, 3)
            }
            0x04 => {
                // ,R (+0)
                (self.get_idx_reg(rr), 0)
            }
            0x05 => {
                // B,R (+1)
                let base = self.get_idx_reg(rr).wrapping_add_signed(i16::from(self.b as i8));
                bus.idle(1);
                (base, 1)
            }
            0x06 => {
                // A,R (+1)
                let base = self.get_idx_reg(rr).wrapping_add_signed(i16::from(self.a as i8));
                bus.idle(1);
                (base, 1)
            }
            0x08 => {
                // n8,R (+1: 1 byte fetch)
                let off = self.fetch8(bus) as i8;
                let base = self.get_idx_reg(rr).wrapping_add_signed(i16::from(off));
                (base, 1)
            }
            0x09 => {
                // n16,R (+4: 2 byte fetches + 2 internal)
                let off = self.fetch16(bus);
                let base = self.get_idx_reg(rr).wrapping_add(off);
                bus.idle(2);
                (base, 4)
            }
            0x0B => {
                // D,R (+4)
                let base = self.get_idx_reg(rr).wrapping_add(self.d());
                bus.idle(4);
                (base, 4)
            }
            0x0C => {
                // n8,PCR (+1: 1 byte fetch)
                let off = self.fetch8(bus) as i8;
                let base = self.pc.wrapping_add_signed(i16::from(off));
                (base, 1)
            }
            0x0D => {
                // n16,PCR (+5: 2 byte fetches + 3 internal)
                let off = self.fetch16(bus);
                let base = self.pc.wrapping_add(off);
                bus.idle(3);
                (base, 5)
            }
            0x0F if indirect => {
                // [n16] extended indirect: 2 fetch + 2 ptr read + 1 internal = +5 total
                let ptr = self.fetch16(bus);
                let target = Self::read16(bus, ptr);
                bus.idle(1);
                return Ea { addr: target, cycles: 5 };
            }
            _ => {
                // Undefined postbyte: treat as ,R
                (self.get_idx_reg(rr), 0)
            }
        };

        if indirect {
            // Indirect pointer fetch adds 3 cycles (2 reads + 1 internal).
            addr = Self::read16(bus, addr);
            bus.idle(1);
            extra += 3;
        }

        Ea { addr, cycles: extra }
    }

    // ---- Flag helpers ----

    #[inline]
    fn set_nz8(&mut self, val: u8) {
        self.cc &= !(cc::N | cc::Z);
        if (val & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if val == 0 {
            self.cc |= cc::Z;
        }
    }

    #[inline]
    fn set_nz16(&mut self, val: u16) {
        self.cc &= !(cc::N | cc::Z);
        if (val & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if val == 0 {
            self.cc |= cc::Z;
        }
    }

    #[inline]
    fn set_nzv0_8(&mut self, val: u8) {
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (val & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if val == 0 {
            self.cc |= cc::Z;
        }
    }

    #[inline]
    fn set_nzv0_16(&mut self, val: u16) {
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (val & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if val == 0 {
            self.cc |= cc::Z;
        }
    }

    // ---- 8-bit & 16-bit ALU primitives ----

    fn alu_add8(&mut self, a: u8, b: u8, carry_in: u8) -> u8 {
        let sum = u16::from(a) + u16::from(b) + u16::from(carry_in);
        let res = sum as u8;
        self.cc &= !(cc::H | cc::N | cc::Z | cc::V | cc::C);
        if ((a ^ b ^ res) & 0x10) != 0 {
            self.cc |= cc::H;
        }
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (!(a ^ b) & (a ^ res) & 0x80) != 0 {
            self.cc |= cc::V;
        }
        if sum > 0xFF {
            self.cc |= cc::C;
        }
        res
    }

    fn alu_sub8(&mut self, a: u8, b: u8, borrow_in: u8) -> u8 {
        let diff = u16::from(a).wrapping_sub(u16::from(b)).wrapping_sub(u16::from(borrow_in));
        let res = diff as u8;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((a ^ b) & (a ^ res) & 0x80) != 0 {
            self.cc |= cc::V;
        }
        if (diff & 0x100) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    fn alu_add16(&mut self, a: u16, b: u16) -> u16 {
        let sum = u32::from(a) + u32::from(b);
        let res = sum as u16;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (!(a ^ b) & (a ^ res) & 0x8000) != 0 {
            self.cc |= cc::V;
        }
        if sum > 0xFFFF {
            self.cc |= cc::C;
        }
        res
    }

    fn alu_sub16(&mut self, a: u16, b: u16) -> u16 {
        let diff = u32::from(a).wrapping_sub(u32::from(b));
        let res = diff as u16;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((a ^ b) & (a ^ res) & 0x8000) != 0 {
            self.cc |= cc::V;
        }
        if (diff & 0x1_0000) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    fn alu_neg(&mut self, val: u8) -> u8 {
        let res = 0u8.wrapping_sub(val);
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if val == 0x80 {
            self.cc |= cc::V;
        }
        if val != 0 {
            self.cc |= cc::C;
        }
        res
    }

    fn alu_com(&mut self, val: u8) -> u8 {
        let res = !val;
        self.cc &= !(cc::N | cc::Z | cc::V);
        self.cc |= cc::C;
        self.set_nz8(res);
        res
    }

    fn alu_lsr(&mut self, val: u8) -> u8 {
        let res = val >> 1;
        self.cc &= !(cc::N | cc::Z | cc::C);
        if (val & 1) != 0 {
            self.cc |= cc::C;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        res
    }

    fn alu_ror(&mut self, val: u8) -> u8 {
        let old_c = (self.cc & cc::C) << 7;
        let res = (val >> 1) | old_c;
        self.cc &= !(cc::N | cc::Z | cc::C);
        if (val & 1) != 0 {
            self.cc |= cc::C;
        }
        self.set_nz8(res);
        res
    }

    fn alu_asr(&mut self, val: u8) -> u8 {
        let res = (val >> 1) | (val & 0x80);
        self.cc &= !(cc::N | cc::Z | cc::C);
        if (val & 1) != 0 {
            self.cc |= cc::C;
        }
        self.set_nz8(res);
        res
    }

    fn alu_asl(&mut self, val: u8) -> u8 {
        let res = val << 1;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (val & 0x80) != 0 {
            self.cc |= cc::C;
        }
        if ((val ^ res) & 0x80) != 0 {
            self.cc |= cc::V;
        }
        self.set_nz8(res);
        res
    }

    fn alu_rol(&mut self, val: u8) -> u8 {
        let old_c = self.cc & cc::C;
        let res = (val << 1) | old_c;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (val & 0x80) != 0 {
            self.cc |= cc::C;
        }
        if ((val ^ res) & 0x80) != 0 {
            self.cc |= cc::V;
        }
        self.set_nz8(res);
        res
    }

    fn alu_dec(&mut self, val: u8) -> u8 {
        let res = val.wrapping_sub(1);
        self.cc &= !(cc::N | cc::Z | cc::V);
        if val == 0x80 {
            self.cc |= cc::V;
        }
        self.set_nz8(res);
        res
    }

    fn alu_inc(&mut self, val: u8) -> u8 {
        let res = val.wrapping_add(1);
        self.cc &= !(cc::N | cc::Z | cc::V);
        if val == 0x7F {
            self.cc |= cc::V;
        }
        self.set_nz8(res);
        res
    }

    fn alu_tst(&mut self, val: u8) {
        self.set_nzv0_8(val);
    }

    fn alu_clr(&mut self) -> u8 {
        self.cc &= !(cc::N | cc::V | cc::C);
        self.cc |= cc::Z;
        0
    }

    fn alu_daa(&mut self) {
        let lo = self.a & 0x0F;
        let hi = self.a >> 4;
        let mut adj = 0u8;
        if (self.cc & cc::H) != 0 || lo > 9 {
            adj |= 0x06;
        }
        if (self.cc & cc::C) != 0 || hi > 9 || (hi > 8 && lo > 9) {
            adj |= 0x60;
        }
        let sum = u16::from(self.a) + u16::from(adj);
        self.a = sum as u8;
        self.set_nz8(self.a);
        // C is set if carry out occurred, never cleared by DAA (M6809PM).
        if sum > 0xFF {
            self.cc |= cc::C;
        }
    }

    // ---- Branch condition evaluation (low nibble 0..=F) ----

    fn branch_cond(&self, cond: u8) -> bool {
        let c = (self.cc & cc::C) != 0;
        let v = (self.cc & cc::V) != 0;
        let z = (self.cc & cc::Z) != 0;
        let n = (self.cc & cc::N) != 0;
        match cond & 0x0F {
            0x0 => true,           // BRA
            0x1 => false,          // BRN
            0x2 => !(c || z),      // BHI
            0x3 => c || z,         // BLS
            0x4 => !c,             // BHS / BCC
            0x5 => c,              // BLO / BCS
            0x6 => !z,             // BNE
            0x7 => z,              // BEQ
            0x8 => !v,             // BVC
            0x9 => v,              // BVS
            0xA => !n,             // BPL
            0xB => n,              // BMI
            0xC => n == v,         // BGE
            0xD => n != v,         // BLT
            0xE => !z && (n == v), // BGT
            _ => z || (n != v),    // BLE
        }
    }

    // ---- EXG / TFR register access ----

    fn read_tfr_reg(&self, code: u8) -> (u16, bool) {
        match code & 0x0F {
            0x0 => (self.d(), true),
            0x1 => (self.x, true),
            0x2 => (self.y, true),
            0x3 => (self.u, true),
            0x4 => (self.s, true),
            0x5 => (self.pc, true),
            0x8 => (u16::from(self.a) | 0xFF00, false),
            0x9 => (u16::from(self.b) | 0xFF00, false),
            0xA => (u16::from(self.cc) | 0xFF00, false),
            0xB => (u16::from(self.dp) | 0xFF00, false),
            _ => (0xFFFF, true),
        }
    }

    fn write_tfr_reg(&mut self, code: u8, val: u16) {
        match code & 0x0F {
            0x0 => self.set_d(val),
            0x1 => self.x = val,
            0x2 => self.y = val,
            0x3 => self.u = val,
            0x4 => {
                self.s = val;
                self.nmi_armed = true;
            }
            0x5 => self.pc = val,
            0x8 => self.a = val as u8,
            0x9 => self.b = val as u8,
            0xA => self.cc = val as u8,
            0xB => self.dp = val as u8,
            _ => {}
        }
    }

    // ---- Push / Pull helpers ----

    fn exec_pshs(&mut self, bus: &mut impl Bus, mask: u8) -> u32 {
        let mut bytes = 0u32;
        bus.idle(3);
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
        5 + bytes
    }

    fn exec_puls(&mut self, bus: &mut impl Bus, mask: u8) -> u32 {
        let mut bytes = 0u32;
        bus.idle(3);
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
        5 + bytes
    }

    fn exec_pshu(&mut self, bus: &mut impl Bus, mask: u8) -> u32 {
        let mut bytes = 0u32;
        bus.idle(3);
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
        5 + bytes
    }

    fn exec_pulu(&mut self, bus: &mut impl Bus, mask: u8) -> u32 {
        let mut bytes = 0u32;
        bus.idle(3);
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
        5 + bytes
    }

    // ---- Shared memory unary RMW dispatcher (direct / indexed / extended) ----

    fn exec_mem_unary(&mut self, bus: &mut impl Bus, lo: u8, addr: u16, base_cycles: u32) -> u32 {
        // Every RMW instruction has 1 read + 1 write + 1 internal cycle (except TST/JMP/CLR).
        // `base_cycles` is the M6809PM total cycle count for RMW (Direct=6, Indexed=6+ea, Extended=7).
        match lo {
            0x0 => {
                // NEG
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_neg(v);
                bus.write(addr, r);
                base_cycles
            }
            0x3 => {
                // COM
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_com(v);
                bus.write(addr, r);
                base_cycles
            }
            0x4 => {
                // LSR
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_lsr(v);
                bus.write(addr, r);
                base_cycles
            }
            0x6 => {
                // ROR
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_ror(v);
                bus.write(addr, r);
                base_cycles
            }
            0x7 => {
                // ASR
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_asr(v);
                bus.write(addr, r);
                base_cycles
            }
            0x8 => {
                // ASL / LSL
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_asl(v);
                bus.write(addr, r);
                base_cycles
            }
            0x9 => {
                // ROL
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_rol(v);
                bus.write(addr, r);
                base_cycles
            }
            0xA => {
                // DEC
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_dec(v);
                bus.write(addr, r);
                base_cycles
            }
            0xC => {
                // INC
                let v = bus.read(addr);
                bus.idle(1);
                let r = self.alu_inc(v);
                bus.write(addr, r);
                base_cycles
            }
            0xD => {
                // TST (no write, same cycle count: 6 direct / 6+ea indexed / 7 extended)
                let v = bus.read(addr);
                bus.idle(2);
                self.alu_tst(v);
                base_cycles
            }
            0xE => {
                // JMP (Direct=3, Indexed=3+ea, Extended=4)
                self.pc = addr;
                base_cycles - 3
            }
            0xF => {
                // CLR (performs a dummy read before writing 0 on real 6809)
                let _ = bus.read(addr);
                bus.idle(1);
                let r = self.alu_clr();
                bus.write(addr, r);
                base_cycles
            }
            _ => {
                // Unassigned opcode in this block: treat as 2-cycle NOP
                bus.idle(1);
                2
            }
        }
    }

    // ---- Shared register unary dispatcher (A: 0x40..=0x4F, B: 0x50..=0x5F) ----

    fn exec_reg_unary(&mut self, bus: &mut impl Bus, lo: u8, is_b: bool) -> u32 {
        let v = if is_b { self.b } else { self.a };
        let res = match lo {
            0x0 => Some(self.alu_neg(v)),
            0x3 => Some(self.alu_com(v)),
            0x4 => Some(self.alu_lsr(v)),
            0x6 => Some(self.alu_ror(v)),
            0x7 => Some(self.alu_asr(v)),
            0x8 => Some(self.alu_asl(v)),
            0x9 => Some(self.alu_rol(v)),
            0xA => Some(self.alu_dec(v)),
            0xC => Some(self.alu_inc(v)),
            0xD => {
                self.alu_tst(v);
                None
            }
            0xF => Some(self.alu_clr()),
            _ => None,
        };
        if let Some(r) = res {
            if is_b {
                self.b = r;
            } else {
                self.a = r;
            }
        }
        bus.idle(1);
        2
    }

    // ---- Shared ALU group for A/X/D (0x80..=0xBF) ----

    fn exec_alu_a_block(
        &mut self,
        bus: &mut impl Bus,
        lo: u8,
        addr_mode: u8, // 0=imm, 1=dir, 2=idx, 3=ext
    ) -> u32 {
        // Resolve effective address (if not immediate) and base addressing overhead.
        // For 8-bit ops: Imm=2, Dir=4, Idx=4+ea, Ext=5.
        // For 16-bit ops (SUBD/CMPX/LDX/STX): Imm=4(LDX=3), Dir=6(LDX/STX=5), Idx=6+ea(LDX/STX=5+ea), Ext=7(LDX/STX=6).
        let (addr, ea_extra) = match addr_mode {
            0 => (0, 0),
            1 => {
                let a = self.ea_direct(bus);
                bus.idle(1);
                (a, 0)
            }
            2 => {
                let ea = self.ea_indexed(bus);
                bus.idle(1);
                (ea.addr, ea.cycles)
            }
            _ => {
                let a = self.ea_extended(bus);
                bus.idle(1);
                (a, 0)
            }
        };

        let read_op8 = |cpu: &mut Self, bus: &mut dyn FnMut(&mut Self) -> u8| bus(cpu);
        let _ = read_op8;

        match lo {
            0x0..=0x2 | 0x4..=0x6 | 0x8..=0xB => {
                let val = if addr_mode == 0 { self.fetch8(bus) } else { bus.read(addr) };
                match lo {
                    0x0 => self.a = self.alu_sub8(self.a, val, 0),
                    0x1 => {
                        let _ = self.alu_sub8(self.a, val, 0);
                    }
                    0x2 => self.a = self.alu_sub8(self.a, val, self.cc & cc::C),
                    0x4 => {
                        self.a &= val;
                        self.set_nzv0_8(self.a);
                    }
                    0x5 => {
                        let r = self.a & val;
                        self.set_nzv0_8(r);
                    }
                    0x6 => {
                        self.a = val;
                        self.set_nzv0_8(self.a);
                    }
                    0x8 => {
                        self.a ^= val;
                        self.set_nzv0_8(self.a);
                    }
                    0x9 => self.a = self.alu_add8(self.a, val, self.cc & cc::C),
                    0xA => {
                        self.a |= val;
                        self.set_nzv0_8(self.a);
                    }
                    0xB => self.a = self.alu_add8(self.a, val, 0),
                    _ => unreachable!(),
                }
                match addr_mode {
                    0 => 2,
                    1 => 4,
                    2 => 4 + ea_extra,
                    _ => 5,
                }
            }
            0x7 => {
                // STA (not valid in immediate mode)
                if addr_mode != 0 {
                    bus.write(addr, self.a);
                    self.set_nzv0_8(self.a);
                }
                match addr_mode {
                    0 => 2,
                    1 => 4,
                    2 => 4 + ea_extra,
                    _ => 5,
                }
            }
            0x3 => {
                // SUBD (Imm=4, Dir=6, Idx=6+ea, Ext=7)
                let val = if addr_mode == 0 { self.fetch16(bus) } else { Self::read16(bus, addr) };
                bus.idle(1);
                let res = self.alu_sub16(self.d(), val);
                self.set_d(res);
                match addr_mode {
                    0 => 4,
                    1 => 6,
                    2 => 6 + ea_extra,
                    _ => 7,
                }
            }
            0xC => {
                // CMPX (Imm=4, Dir=6, Idx=6+ea, Ext=7)
                let val = if addr_mode == 0 { self.fetch16(bus) } else { Self::read16(bus, addr) };
                bus.idle(1);
                let _ = self.alu_sub16(self.x, val);
                match addr_mode {
                    0 => 4,
                    1 => 6,
                    2 => 6 + ea_extra,
                    _ => 7,
                }
            }
            0xD => {
                // BSR (imm slot 0x8D) / JSR (Dir=7, Idx=7+ea, Ext=8)
                if addr_mode == 0 {
                    let off = self.fetch8(bus) as i8;
                    bus.idle(3);
                    self.push_s16(bus, self.pc);
                    self.pc = self.pc.wrapping_add_signed(i16::from(off));
                    7
                } else {
                    bus.idle(2);
                    self.push_s16(bus, self.pc);
                    self.pc = addr;
                    match addr_mode {
                        1 => 7,
                        2 => 7 + ea_extra,
                        _ => 8,
                    }
                }
            }
            0xE => {
                // LDX (Imm=3, Dir=5, Idx=5+ea, Ext=6)
                let val = if addr_mode == 0 { self.fetch16(bus) } else { Self::read16(bus, addr) };
                self.x = val;
                self.set_nzv0_16(val);
                match addr_mode {
                    0 => 3,
                    1 => 5,
                    2 => 5 + ea_extra,
                    _ => 6,
                }
            }
            0xF => {
                // STX (Dir=5, Idx=5+ea, Ext=6)
                if addr_mode != 0 {
                    Self::write16(bus, addr, self.x);
                    self.set_nzv0_16(self.x);
                }
                match addr_mode {
                    0 => 2,
                    1 => 5,
                    2 => 5 + ea_extra,
                    _ => 6,
                }
            }
            _ => unreachable!(),
        }
    }

    // ---- Shared ALU group for B/D/U (0xC0..=0xFF) ----

    fn exec_alu_b_block(&mut self, bus: &mut impl Bus, lo: u8, addr_mode: u8) -> u32 {
        let (addr, ea_extra) = match addr_mode {
            0 => (0, 0),
            1 => {
                let a = self.ea_direct(bus);
                bus.idle(1);
                (a, 0)
            }
            2 => {
                let ea = self.ea_indexed(bus);
                bus.idle(1);
                (ea.addr, ea.cycles)
            }
            _ => {
                let a = self.ea_extended(bus);
                bus.idle(1);
                (a, 0)
            }
        };

        match lo {
            0x0..=0x2 | 0x4..=0x6 | 0x8..=0xB => {
                let val = if addr_mode == 0 { self.fetch8(bus) } else { bus.read(addr) };
                match lo {
                    0x0 => self.b = self.alu_sub8(self.b, val, 0),
                    0x1 => {
                        let _ = self.alu_sub8(self.b, val, 0);
                    }
                    0x2 => self.b = self.alu_sub8(self.b, val, self.cc & cc::C),
                    0x4 => {
                        self.b &= val;
                        self.set_nzv0_8(self.b);
                    }
                    0x5 => {
                        let r = self.b & val;
                        self.set_nzv0_8(r);
                    }
                    0x6 => {
                        self.b = val;
                        self.set_nzv0_8(self.b);
                    }
                    0x8 => {
                        self.b ^= val;
                        self.set_nzv0_8(self.b);
                    }
                    0x9 => self.b = self.alu_add8(self.b, val, self.cc & cc::C),
                    0xA => {
                        self.b |= val;
                        self.set_nzv0_8(self.b);
                    }
                    0xB => self.b = self.alu_add8(self.b, val, 0),
                    _ => unreachable!(),
                }
                match addr_mode {
                    0 => 2,
                    1 => 4,
                    2 => 4 + ea_extra,
                    _ => 5,
                }
            }
            0x7 => {
                // STB
                if addr_mode != 0 {
                    bus.write(addr, self.b);
                    self.set_nzv0_8(self.b);
                }
                match addr_mode {
                    0 => 2,
                    1 => 4,
                    2 => 4 + ea_extra,
                    _ => 5,
                }
            }
            0x3 => {
                // ADDD (Imm=4, Dir=6, Idx=6+ea, Ext=7)
                let val = if addr_mode == 0 { self.fetch16(bus) } else { Self::read16(bus, addr) };
                bus.idle(1);
                let res = self.alu_add16(self.d(), val);
                self.set_d(res);
                match addr_mode {
                    0 => 4,
                    1 => 6,
                    2 => 6 + ea_extra,
                    _ => 7,
                }
            }
            0xC => {
                // LDD (Imm=3, Dir=5, Idx=5+ea, Ext=6)
                let val = if addr_mode == 0 { self.fetch16(bus) } else { Self::read16(bus, addr) };
                self.set_d(val);
                self.set_nzv0_16(val);
                match addr_mode {
                    0 => 3,
                    1 => 5,
                    2 => 5 + ea_extra,
                    _ => 6,
                }
            }
            0xD => {
                // STD (Dir=5, Idx=5+ea, Ext=6)
                if addr_mode != 0 {
                    let d = self.d();
                    Self::write16(bus, addr, d);
                    self.set_nzv0_16(d);
                }
                match addr_mode {
                    0 => 2,
                    1 => 5,
                    2 => 5 + ea_extra,
                    _ => 6,
                }
            }
            0xE => {
                // LDU (Imm=3, Dir=5, Idx=5+ea, Ext=6)
                let val = if addr_mode == 0 { self.fetch16(bus) } else { Self::read16(bus, addr) };
                self.u = val;
                self.set_nzv0_16(val);
                match addr_mode {
                    0 => 3,
                    1 => 5,
                    2 => 5 + ea_extra,
                    _ => 6,
                }
            }
            0xF => {
                // STU (Dir=5, Idx=5+ea, Ext=6)
                if addr_mode != 0 {
                    Self::write16(bus, addr, self.u);
                    self.set_nzv0_16(self.u);
                }
                match addr_mode {
                    0 => 2,
                    1 => 5,
                    2 => 5 + ea_extra,
                    _ => 6,
                }
            }
            _ => unreachable!(),
        }
    }

    // ---- Page 1 opcodes ----

    fn exec_page1(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        match op {
            0x00..=0x0F => {
                let addr = self.ea_direct(bus);
                bus.idle(1);
                self.exec_mem_unary(bus, op & 0x0F, addr, 6)
            }
            0x12 => {
                // NOP
                bus.idle(1);
                2
            }
            0x13 => {
                // SYNC
                self.sync = true;
                bus.idle(1);
                2
            }
            0x16 => {
                // LBRA (5 cycles)
                let off = self.fetch16(bus);
                self.pc = self.pc.wrapping_add(off);
                bus.idle(2);
                5
            }
            0x17 => {
                // LBSR (9 cycles)
                let off = self.fetch16(bus);
                bus.idle(4);
                self.push_s16(bus, self.pc);
                self.pc = self.pc.wrapping_add(off);
                9
            }
            0x19 => {
                // DAA (2 cycles)
                self.alu_daa();
                bus.idle(1);
                2
            }
            0x1A => {
                // ORCC #imm (3 cycles)
                let imm = self.fetch8(bus);
                self.cc |= imm;
                bus.idle(1);
                3
            }
            0x1C => {
                // ANDCC #imm (3 cycles)
                let imm = self.fetch8(bus);
                self.cc &= imm;
                bus.idle(1);
                3
            }
            0x1D => {
                // SEX (2 cycles)
                self.a = if (self.b & 0x80) != 0 { 0xFF } else { 0x00 };
                self.set_nz16(self.d());
                bus.idle(1);
                2
            }
            0x1E => {
                // EXG r1, r2 (8 cycles)
                let post = self.fetch8(bus);
                let r1 = post >> 4;
                let r2 = post & 0x0F;
                let (v1, _) = self.read_tfr_reg(r1);
                let (v2, _) = self.read_tfr_reg(r2);
                self.write_tfr_reg(r1, v2);
                self.write_tfr_reg(r2, v1);
                bus.idle(6);
                8
            }
            0x1F => {
                // TFR r1, r2 (6 cycles)
                let post = self.fetch8(bus);
                let r1 = post >> 4;
                let r2 = post & 0x0F;
                let (v1, _) = self.read_tfr_reg(r1);
                self.write_tfr_reg(r2, v1);
                bus.idle(4);
                6
            }
            0x20..=0x2F => {
                // Short branches (3 cycles)
                let off = self.fetch8(bus) as i8;
                if self.branch_cond(op & 0x0F) {
                    self.pc = self.pc.wrapping_add_signed(i16::from(off));
                }
                bus.idle(1);
                3
            }
            0x30 => {
                // LEAX (4 + ea)
                let ea = self.ea_indexed(bus);
                self.x = ea.addr;
                self.cc = (self.cc & !cc::Z) | if self.x == 0 { cc::Z } else { 0 };
                bus.idle(2);
                4 + ea.cycles
            }
            0x31 => {
                // LEAY (4 + ea)
                let ea = self.ea_indexed(bus);
                self.y = ea.addr;
                self.cc = (self.cc & !cc::Z) | if self.y == 0 { cc::Z } else { 0 };
                bus.idle(2);
                4 + ea.cycles
            }
            0x32 => {
                // LEAS (4 + ea; no flags; arms NMI)
                let ea = self.ea_indexed(bus);
                self.s = ea.addr;
                self.nmi_armed = true;
                bus.idle(2);
                4 + ea.cycles
            }
            0x33 => {
                // LEAU (4 + ea; no flags)
                let ea = self.ea_indexed(bus);
                self.u = ea.addr;
                bus.idle(2);
                4 + ea.cycles
            }
            0x34 => {
                let mask = self.fetch8(bus);
                self.exec_pshs(bus, mask)
            }
            0x35 => {
                let mask = self.fetch8(bus);
                self.exec_puls(bus, mask)
            }
            0x36 => {
                let mask = self.fetch8(bus);
                self.exec_pshu(bus, mask)
            }
            0x37 => {
                let mask = self.fetch8(bus);
                self.exec_pulu(bus, mask)
            }
            0x39 => {
                // RTS (5 cycles)
                bus.idle(2);
                self.pc = self.pull_s16(bus);
                5
            }
            0x3A => {
                // ABX (3 cycles)
                self.x = self.x.wrapping_add(u16::from(self.b));
                bus.idle(2);
                3
            }
            0x3B => {
                // RTI (6 cycles if E=0, 15 cycles if E=1)
                self.cc = self.pull_s8(bus);
                if (self.cc & cc::E) != 0 {
                    self.a = self.pull_s8(bus);
                    self.b = self.pull_s8(bus);
                    self.dp = self.pull_s8(bus);
                    self.x = self.pull_s16(bus);
                    self.y = self.pull_s16(bus);
                    self.u = self.pull_s16(bus);
                    self.pc = self.pull_s16(bus);
                    bus.idle(2);
                    15
                } else {
                    self.pc = self.pull_s16(bus);
                    bus.idle(2);
                    6
                }
            }
            0x3C => {
                // CWAI #imm (20 cycles to enter wait)
                let imm = self.fetch8(bus);
                self.cc &= imm;
                bus.idle(6);
                self.push_entire(bus);
                self.cwai = true;
                20
            }
            0x3D => {
                // MUL (11 cycles)
                let prod = u16::from(self.a) * u16::from(self.b);
                self.set_d(prod);
                self.cc &= !(cc::Z | cc::C);
                if prod == 0 {
                    self.cc |= cc::Z;
                }
                if (self.b & 0x80) != 0 {
                    self.cc |= cc::C;
                }
                bus.idle(10);
                11
            }
            0x3F => {
                // SWI (19 cycles: sets E, pushes all, sets I & F, vectors to $FFFA)
                bus.idle(4);
                self.push_entire(bus);
                self.cc |= cc::I | cc::F;
                self.pc = Self::read16(bus, vector::SWI);
                19
            }
            0x40..=0x4F => self.exec_reg_unary(bus, op & 0x0F, false),
            0x50..=0x5F => self.exec_reg_unary(bus, op & 0x0F, true),
            0x60..=0x6F => {
                let ea = self.ea_indexed(bus);
                bus.idle(1);
                self.exec_mem_unary(bus, op & 0x0F, ea.addr, 6 + ea.cycles)
            }
            0x70..=0x7F => {
                let addr = self.ea_extended(bus);
                bus.idle(1);
                self.exec_mem_unary(bus, op & 0x0F, addr, 7)
            }
            0x80..=0x8F => self.exec_alu_a_block(bus, op & 0x0F, 0),
            0x90..=0x9F => self.exec_alu_a_block(bus, op & 0x0F, 1),
            0xA0..=0xAF => self.exec_alu_a_block(bus, op & 0x0F, 2),
            0xB0..=0xBF => self.exec_alu_a_block(bus, op & 0x0F, 3),
            0xC0..=0xCF => self.exec_alu_b_block(bus, op & 0x0F, 0),
            0xD0..=0xDF => self.exec_alu_b_block(bus, op & 0x0F, 1),
            0xE0..=0xEF => self.exec_alu_b_block(bus, op & 0x0F, 2),
            0xF0..=0xFF => self.exec_alu_b_block(bus, op & 0x0F, 3),
            _ => {
                bus.idle(1);
                2
            }
        }
    }

    // ---- Page 2 opcodes ($10 prefix) ----

    fn exec_page2(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        match op {
            0x21..=0x2F => {
                // Long conditional branches (5 cycles not taken, 6 cycles taken)
                let off = self.fetch16(bus);
                if self.branch_cond(op & 0x0F) {
                    self.pc = self.pc.wrapping_add(off);
                    bus.idle(2);
                    6
                } else {
                    bus.idle(1);
                    5
                }
            }
            0x3F => {
                // SWI2 (20 cycles; does NOT mask I or F)
                bus.idle(4);
                self.push_entire(bus);
                self.pc = Self::read16(bus, vector::SWI2);
                20
            }
            // CMPD (0x83/0x93/0xA3/0xB3), CMPY (0x8C/0x9C/0xAC/0xBC),
            // LDY (0x8E/0x9E/0xAE/0xBE), STY (0x9F/0xAF/0xBF),
            // LDS (0xCE/0xDE/0xEE/0xFE), STS (0xDF/0xEF/0xFF)
            0x83 | 0x93 | 0xA3 | 0xB3 => {
                let (val, cyc) = self.fetch_page23_op16(bus, (op >> 4) - 8, 5, 7, 7, 8);
                let _ = self.alu_sub16(self.d(), val);
                cyc
            }
            0x8C | 0x9C | 0xAC | 0xBC => {
                let (val, cyc) = self.fetch_page23_op16(bus, (op >> 4) - 8, 5, 7, 7, 8);
                let _ = self.alu_sub16(self.y, val);
                cyc
            }
            0x8E | 0x9E | 0xAE | 0xBE => {
                let (val, cyc) = self.fetch_page23_op16(bus, (op >> 4) - 8, 4, 6, 6, 7);
                self.y = val;
                self.set_nzv0_16(val);
                cyc
            }
            0x9F | 0xAF | 0xBF => {
                let (addr, cyc) = self.ea_page23_store16(bus, (op >> 4) - 8);
                Self::write16(bus, addr, self.y);
                self.set_nzv0_16(self.y);
                cyc
            }
            0xCE | 0xDE | 0xEE | 0xFE => {
                let (val, cyc) = self.fetch_page23_op16(bus, (op >> 4) - 0xC, 4, 6, 6, 7);
                self.s = val;
                self.nmi_armed = true;
                self.set_nzv0_16(val);
                cyc
            }
            0xDF | 0xEF | 0xFF => {
                let (addr, cyc) = self.ea_page23_store16(bus, (op >> 4) - 0xC);
                Self::write16(bus, addr, self.s);
                self.set_nzv0_16(self.s);
                cyc
            }
            _ => {
                bus.idle(1);
                3
            }
        }
    }

    // ---- Page 3 opcodes ($11 prefix) ----

    fn exec_page3(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        match op {
            0x3F => {
                // SWI3 (20 cycles; does NOT mask I or F)
                bus.idle(4);
                self.push_entire(bus);
                self.pc = Self::read16(bus, vector::SWI3);
                20
            }
            // CMPU (0x83/0x93/0xA3/0xB3)
            0x83 | 0x93 | 0xA3 | 0xB3 => {
                let (val, cyc) = self.fetch_page23_op16(bus, (op >> 4) - 8, 5, 7, 7, 8);
                let _ = self.alu_sub16(self.u, val);
                cyc
            }
            // CMPS (0x8C/0x9C/0xAC/0xBC)
            0x8C | 0x9C | 0xAC | 0xBC => {
                let (val, cyc) = self.fetch_page23_op16(bus, (op >> 4) - 8, 5, 7, 7, 8);
                let _ = self.alu_sub16(self.s, val);
                cyc
            }
            _ => {
                bus.idle(1);
                3
            }
        }
    }

    fn fetch_page23_op16(
        &mut self,
        bus: &mut impl Bus,
        mode: u8,
        c_imm: u32,
        c_dir: u32,
        c_idx: u32,
        c_ext: u32,
    ) -> (u16, u32) {
        match mode {
            0 => {
                let v = self.fetch16(bus);
                if c_imm > 4 {
                    bus.idle(c_imm - 4);
                }
                (v, c_imm)
            }
            1 => {
                let addr = self.ea_direct(bus);
                bus.idle(c_dir - 5);
                let v = Self::read16(bus, addr);
                (v, c_dir)
            }
            2 => {
                let ea = self.ea_indexed(bus);
                bus.idle(c_idx - 5);
                let v = Self::read16(bus, ea.addr);
                (v, c_idx + ea.cycles)
            }
            _ => {
                let addr = self.ea_extended(bus);
                bus.idle(c_ext - 6);
                let v = Self::read16(bus, addr);
                (v, c_ext)
            }
        }
    }

    fn ea_page23_store16(&mut self, bus: &mut impl Bus, mode: u8) -> (u16, u32) {
        match mode {
            1 => {
                let addr = self.ea_direct(bus);
                bus.idle(1);
                (addr, 6)
            }
            2 => {
                let ea = self.ea_indexed(bus);
                bus.idle(1);
                (ea.addr, 6 + ea.cycles)
            }
            _ => {
                let addr = self.ea_extended(bus);
                bus.idle(1);
                (addr, 7)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FlatBus {
        mem: [u8; 65536],
        cycles: u64,
    }

    impl FlatBus {
        fn new() -> Self {
            Self { mem: [0; 65536], cycles: 0 }
        }

        fn load(&mut self, addr: u16, bytes: &[u8]) {
            for (i, &b) in bytes.iter().enumerate() {
                self.mem[addr.wrapping_add(i as u16) as usize] = b;
            }
        }

        fn set_vec(&mut self, vec: u16, target: u16) {
            let [hi, lo] = target.to_be_bytes();
            self.mem[vec as usize] = hi;
            self.mem[vec.wrapping_add(1) as usize] = lo;
        }
    }

    impl Bus for FlatBus {
        fn read(&mut self, addr: u16) -> u8 {
            self.cycles += 1;
            self.mem[addr as usize]
        }

        fn write(&mut self, addr: u16, val: u8) {
            self.cycles += 1;
            self.mem[addr as usize] = val;
        }

        fn idle(&mut self, cycles: u32) {
            self.cycles += u64::from(cycles);
        }
    }

    fn start(code: &[u8]) -> (Cpu, FlatBus) {
        let mut bus = FlatBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.load(0x1000, code);
        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        bus.cycles = 0;
        (cpu, bus)
    }

    #[test]
    fn reset_loads_pc_clears_dp_and_masks_interrupts() {
        let (cpu, _) = start(&[0x12]);
        assert_eq!(cpu.pc, 0x1000);
        assert_eq!(cpu.dp, 0x00);
        assert_eq!(cpu.cc & (cc::I | cc::F), cc::I | cc::F);
    }

    #[test]
    fn eight_bit_add_sub_flags_and_daa_match_m6809_spec() {
        // LDA #$7F; ADDA #$01 (V=1, H=1, N=1, C=0); LDA #$15; ADDA #$27; DAA (=$42)
        let (mut cpu, mut bus) = start(&[
            0x86, 0x7F, // LDA #$7F
            0x8B, 0x01, // ADDA #$01
            0x86, 0x15, // LDA #$15
            0x8B, 0x27, // ADDA #$27
            0x19, // DAA
            0x86, 0x99, // LDA #$99
            0x8B, 0x01, // ADDA #$01 -> $9A (H=0)
            0x19, // DAA -> $00, C=1, Z=1
        ]);
        assert_eq!(cpu.step(&mut bus), 2);
        assert_eq!(cpu.step(&mut bus), 2);
        assert_eq!(cpu.a, 0x80);
        assert_eq!(cpu.cc & (cc::H | cc::N | cc::Z | cc::V | cc::C), cc::H | cc::N | cc::V);

        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.step(&mut bus), 2);
        assert_eq!(cpu.a, 0x42);
        assert_eq!(cpu.cc & cc::C, 0);

        cpu.step(&mut bus);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0x00);
        assert_eq!(cpu.cc & (cc::Z | cc::C), cc::Z | cc::C);
    }

    #[test]
    fn mul_sex_abx_and_sixteen_bit_arithmetic_match_spec() {
        // LDD #$0A14; MUL -> 10*20 = 200 ($00C8, Z=0, C=1 because bit 7 of $C8 is 1)
        // LDB #$80; SEX -> D=$FF80 (N=1, Z=0); LDX #$1000; ABX -> X=$1080
        // ADDD #$0100 -> D=$0080 (C=1, V=0)
        let (mut cpu, mut bus) = start(&[
            0xCC, 0x0A, 0x14, // LDD #$0A14
            0x3D, // MUL
            0xC6, 0x80, // LDB #$80
            0x1D, // SEX
            0x8E, 0x10, 0x00, // LDX #$1000
            0x3A, // ABX
            0xC3, 0x01, 0x00, // ADDD #$0100
        ]);
        assert_eq!(cpu.step(&mut bus), 3);
        assert_eq!(cpu.step(&mut bus), 11);
        assert_eq!(cpu.d(), 200);
        assert_eq!(cpu.cc & (cc::Z | cc::C), cc::C);

        cpu.step(&mut bus);
        assert_eq!(cpu.step(&mut bus), 2);
        assert_eq!(cpu.d(), 0xFF80);
        assert_eq!(cpu.cc & (cc::N | cc::Z), cc::N);

        cpu.step(&mut bus);
        assert_eq!(cpu.step(&mut bus), 3);
        assert_eq!(cpu.x, 0x1080);

        assert_eq!(cpu.step(&mut bus), 4);
        assert_eq!(cpu.d(), 0x0080);
        assert_eq!(cpu.cc & (cc::N | cc::Z | cc::V | cc::C), cc::C);
    }

    #[test]
    fn all_indexed_addressing_modes_compute_exact_addresses_and_cycles() {
        let (mut cpu, mut bus) = start(&[
            0x8E, 0x20, 0x00, // LDX #$2000
            0xC6, 0xFE, // LDB #-2
            0xA6, 0x05, // LDA 5,X (5-bit +5) -> $2005 (5 cycles)
            0xA6, 0x1F, // LDA -1,X (5-bit -1) -> $1FFF (5 cycles)
            0xA6, 0x80, // LDA ,X+ -> $2000, X=$2001 (6 cycles)
            0xA6, 0x83, // LDA ,--X -> X=$1FFF, reads $1FFF (7 cycles)
            0xA6, 0x85, // LDA B,X -> $1FFD (5 cycles)
            0xA6, 0x9F, 0x30,
            0x00, // LDA [$3000] -> reads ptr at $3000 ($4000) -> reads $4000 (9 cycles)
            0x30, 0x8C, 0x10, // LEAX $10,PCR (5 cycles)
        ]);
        bus.mem[0x2005] = 0x11;
        bus.mem[0x1FFF] = 0x22;
        bus.mem[0x2000] = 0x33;
        bus.mem[0x1FFD] = 0x44;
        bus.load(0x3000, &[0x40, 0x00]);
        bus.mem[0x4000] = 0x55;

        cpu.step(&mut bus);
        cpu.step(&mut bus);

        assert_eq!(cpu.step(&mut bus), 5);
        assert_eq!(cpu.a, 0x11);
        assert_eq!(cpu.step(&mut bus), 5);
        assert_eq!(cpu.a, 0x22);
        assert_eq!(cpu.step(&mut bus), 6);
        assert_eq!(cpu.a, 0x33);
        assert_eq!(cpu.x, 0x2001);
        assert_eq!(cpu.step(&mut bus), 7);
        assert_eq!(cpu.a, 0x22);
        assert_eq!(cpu.x, 0x1FFF);
        assert_eq!(cpu.step(&mut bus), 5);
        assert_eq!(cpu.a, 0x44);
        assert_eq!(cpu.step(&mut bus), 9);
        assert_eq!(cpu.a, 0x55);
        let pc_after_lea = cpu.pc + 3;
        assert_eq!(cpu.step(&mut bus), 5);
        assert_eq!(cpu.x, pc_after_lea.wrapping_add(0x10));
    }

    #[test]
    fn pshs_puls_exg_tfr_and_branches_preserve_registers_and_stack_order() {
        let (mut cpu, mut bus) = start(&[
            0x10, 0xCE, 0x08, 0x00, // LDS #$0800
            0xCC, 0x12, 0x34, // LDD #$1234
            0x8E, 0xAB, 0xCD, // LDX #$ABCD
            0x34, 0x16, // PSHS X,B,A (bits 4,2,1 = 4 bytes -> 9 cycles)
            0x1E, 0x01, // EXG D,X
            0x35, 0x16, // PULS A,B,X (restores original A,B,X)
            0x10, 0x27, 0x00, 0x04, // LBEQ +4 (not taken since Z=0 -> 5 cycles)
            0x4F, // CLRA (sets Z=1)
            0x10, 0x27, 0x00, 0x02, // LBEQ +2 (taken -> 6 cycles)
        ]);
        assert_eq!(cpu.step(&mut bus), 4);
        assert_eq!(cpu.step(&mut bus), 3);
        assert_eq!(cpu.step(&mut bus), 3);
        assert_eq!(cpu.step(&mut bus), 9);
        assert_eq!(cpu.s, 0x07FC);
        assert_eq!(&bus.mem[0x07FC..0x0800], &[0x12, 0x34, 0xAB, 0xCD]);

        assert_eq!(cpu.step(&mut bus), 8);
        assert_eq!(cpu.d(), 0xABCD);
        assert_eq!(cpu.x, 0x1234);

        assert_eq!(cpu.step(&mut bus), 9);
        assert_eq!(cpu.d(), 0x1234);
        assert_eq!(cpu.x, 0xABCD);

        let before_lbeq = cpu.pc;
        assert_eq!(cpu.step(&mut bus), 5);
        assert_eq!(cpu.pc, before_lbeq + 4);

        cpu.step(&mut bus);
        let before_taken = cpu.pc;
        assert_eq!(cpu.step(&mut bus), 6);
        assert_eq!(cpu.pc, before_taken + 4 + 2);
    }

    #[test]
    fn irq_firq_nmi_and_swi_vector_and_return_via_rti() {
        let (mut cpu, mut bus) = start(&[
            0x10, 0xCE, 0x08, 0x00, // LDS #$0800 (arms NMI)
            0x1C, 0xAF, // ANDCC #$AF (unmask IRQ and FIRQ)
            0x12, // NOP
            0x3F, // SWI
        ]);
        bus.set_vec(vector::IRQ, 0x2000);
        bus.set_vec(vector::FIRQ, 0x2100);
        bus.set_vec(vector::NMI, 0x2200);
        bus.set_vec(vector::SWI, 0x2300);
        bus.load(0x2000, &[0x3B]); // RTI
        bus.load(0x2100, &[0x3B]); // RTI
        bus.load(0x2200, &[0x3B]); // RTI
        bus.load(0x2300, &[0x3B]); // RTI

        cpu.step(&mut bus); // LDS
        cpu.step(&mut bus); // ANDCC

        // FIRQ pushes only CC + PC (3 bytes) and sets E=0
        cpu.set_firq(true);
        assert_eq!(cpu.step(&mut bus), 10);
        assert_eq!(cpu.pc, 0x2100);
        assert_eq!(cpu.s, 0x07FD);
        assert_eq!(cpu.cc & cc::E, 0);
        cpu.set_firq(false);
        assert_eq!(cpu.step(&mut bus), 6); // RTI (fast)
        assert_eq!(cpu.s, 0x0800);

        // IRQ pushes entire state (12 bytes) and sets E=1
        cpu.set_irq(true);
        assert_eq!(cpu.step(&mut bus), 19);
        assert_eq!(cpu.pc, 0x2000);
        assert_eq!(cpu.s, 0x07F4);
        assert_ne!(cpu.cc & cc::E, 0);
        cpu.set_irq(false);
        assert_eq!(cpu.step(&mut bus), 15); // RTI (entire)
        assert_eq!(cpu.s, 0x0800);

        // NMI edge triggers even if I & F masked
        cpu.set_nmi(true);
        assert_eq!(cpu.step(&mut bus), 19);
        assert_eq!(cpu.pc, 0x2200);
        assert_eq!(cpu.step(&mut bus), 15);
        assert_eq!(cpu.s, 0x0800);

        // NOP then SWI
        cpu.step(&mut bus);
        assert_eq!(cpu.step(&mut bus), 19);
        assert_eq!(cpu.pc, 0x2300);
        assert_eq!(cpu.step(&mut bus), 15);
    }

    #[test]
    fn bus_cycle_accounting_matches_returned_instruction_cycles() {
        let (mut cpu, mut bus) = start(&[
            0x10, 0xCE, 0x08, 0x00, // LDS #$0800 (4)
            0x86, 0x10, // LDA #$10 (2)
            0x97, 0x40, // STA $40 (4)
            0x0C, 0x40, // INC $40 (6)
            0x34, 0xFF, // PSHS all (5 + 12 = 17)
            0x35, 0xFF, // PULS all (5 + 12 = 17)
        ]);
        // Avoid overwriting PC during PULS all: use mask 0x7F instead
        bus.mem[0x100B] = 0x7F;
        bus.mem[0x100D] = 0x7F;
        for _ in 0..6 {
            let before = bus.cycles;
            let ret = cpu.step(&mut bus);
            assert_eq!(bus.cycles - before, u64::from(ret));
        }
    }

    #[test]
    fn savestate_roundtrips_all_cpu_state() {
        let (mut cpu, mut bus) =
            start(&[0x10, 0xCE, 0x07, 0xFF, 0xCC, 0x55, 0xAA, 0x8E, 0x12, 0x34]);
        for _ in 0..3 {
            cpu.step(&mut bus);
        }
        let mut save = StateIo::save();
        cpu.state(&mut save);
        let bytes = save.into_bytes();

        let mut restored = Cpu::new();
        let mut load = StateIo::load(bytes);
        restored.state(&mut load);
        assert!(load.failed().is_none());
        assert_eq!(restored, cpu);
    }

    #[test]
    fn shifts_rotates_and_signed_branches_match_m6809_flags() {
        let (mut cpu, mut bus) = start(&[
            0x86, 0x81, // LDA #$81
            0x47, // ASRA -> $C0, C=1, N=1
            0x44, // LSRA -> $60, C=0, N=0
            0x48, // ASLA -> $C0, C=0, N=1, V=1 ($60 -> $C0 flips sign)
            0x49, // ROLA -> $80, C=1, N=1, V=0 ($C0 -> $80 keeps sign)
            0x46, // RORA -> $C0, C=0, N=1 (old C=1 shifts into bit 7)
            0x86, 0x80, // LDA #$80 (-128)
            0x81, 0x01, // CMPA #$01 (-128 - 1 = +127, N=0, V=1 -> BLT taken!)
            0x2D, 0x02, // BLT +2 (skips next 2 bytes)
            0x86, 0xFF, // skipped
            0x86, 0x42, // landed here
        ]);
        cpu.step(&mut bus); // LDA #$81
        cpu.step(&mut bus); // ASRA
        assert_eq!(cpu.a, 0xC0);
        assert_eq!(cpu.cc & (cc::N | cc::C), cc::N | cc::C);
        cpu.step(&mut bus); // LSRA
        assert_eq!(cpu.a, 0x60);
        assert_eq!(cpu.cc & (cc::N | cc::C), 0);
        cpu.step(&mut bus); // ASLA
        assert_eq!(cpu.a, 0xC0);
        assert_eq!(cpu.cc & (cc::N | cc::V | cc::C), cc::N | cc::V);
        cpu.step(&mut bus); // ROLA
        assert_eq!(cpu.a, 0x80);
        assert_eq!(cpu.cc & (cc::N | cc::V | cc::C), cc::N | cc::C);
        cpu.step(&mut bus); // RORA
        assert_eq!(cpu.a, 0xC0);
        assert_eq!(cpu.cc & (cc::N | cc::C), cc::N);

        cpu.step(&mut bus); // LDA #$80
        cpu.step(&mut bus); // CMPA #$01
        cpu.step(&mut bus); // BLT +2
        cpu.step(&mut bus); // LDA #$42
        assert_eq!(cpu.a, 0x42);
    }

    #[test]
    fn page2_page3_cwai_and_sync_behave_per_spec() {
        let (mut cpu, mut bus) = start(&[
            0x10, 0xCE, 0x09, 0x00, // LDS #$0900
            0xCE, 0x08, 0x00, // LDU #$0800
            0x10, 0x8E, 0x12, 0x34, // LDY #$1234
            0x10, 0x8C, 0x12, 0x34, // CMPY #$1234 -> Z=1
            0x11, 0x83, 0x08, 0x00, // CMPU #$0800 -> Z=1
            0x11, 0x8C, 0x09, 0x00, // CMPS #$0900 -> Z=1
            0x3C, 0xEF, // CWAI #$EF (unmasks IRQ, pushes all, waits)
            0x13, // SYNC (with IRQ masked after RTI if we set I, or resumes)
            0x86, 0x77, // LDA #$77
        ]);
        bus.set_vec(vector::IRQ, 0x3000);
        bus.load(0x3000, &[0x1A, 0x10, 0x3B]); // ORCC #$10; RTI (note: RTI restores CC from stack!)
        // Actually make IRQ handler return cleanly with IRQ masked after CWAI by just returning
        bus.load(0x3000, &[0x3B]); // RTI

        for _ in 0..6 {
            let before = bus.cycles;
            let c = cpu.step(&mut bus);
            assert_eq!(bus.cycles - before, u64::from(c));
        }
        assert_ne!(cpu.cc & cc::Z, 0);

        // CWAI pushes entire state (12 bytes) and enters wait
        assert_eq!(cpu.step(&mut bus), 20);
        assert!(cpu.is_waiting());
        assert_eq!(cpu.s, 0x0900 - 12);
        // Idle while no IRQ
        assert_eq!(cpu.step(&mut bus), 1);
        assert!(cpu.is_waiting());

        // Assert IRQ: vectors without pushing again (9 cycles)
        cpu.set_irq(true);
        assert_eq!(cpu.step(&mut bus), 9);
        assert_eq!(cpu.pc, 0x3000);
        assert_eq!(cpu.s, 0x0900 - 12);
        cpu.set_irq(false);
        assert_eq!(cpu.step(&mut bus), 15); // RTI back to SYNC

        // Mask IRQ, enter SYNC, pulse IRQ -> releases SYNC without vectoring!
        cpu.cc |= cc::I;
        assert_eq!(cpu.step(&mut bus), 2); // SYNC
        assert!(cpu.is_waiting());
        cpu.set_irq(true);
        assert_eq!(cpu.step(&mut bus), 1); // releases SYNC
        assert!(!cpu.is_waiting());
        cpu.set_irq(false);
        cpu.step(&mut bus); // LDA #$77
        assert_eq!(cpu.a, 0x77);
    }
}
