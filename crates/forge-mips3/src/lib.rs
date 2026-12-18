//! The MIPS III 64-bit processor as the IDT R4600 and R4700 (Orion) implement it: the integer
//! unit, the COP0 system control coprocessor with its 48-pair TLB, Count/Compare timer and
//! exceptions, and the COP1 floating-point unit.
//!
//! Written from the public *IDT79R4600 and IDT79R4700 RISC Processor Hardware User's Manual*
//! (revision 2.0, April 1995): the instruction descriptions of its appendices A and B, the CP0
//! register chapters 4 and 5, the FPU chapter 6 and the timing tables 1.19, 2.2 and 6.14.
//!
//! What the board gives the CPU is a [`Bus`] of physical addresses, already in the CPU's byte
//! order: a little-endian board composes words from bytes little-endian, a big-endian board
//! big-endian. Virtual addresses are translated here (kseg0/kseg1, the TLB, xkphys).
//!
//! Timing: one pipeline cycle (PCycle) per instruction, the multiply and divide interlock of
//! table 2.2 on `MFHI`/`MFLO`, the FPU latencies of table 6.14 charged on issue, and whatever
//! wait cycles the bus reports ([`Bus::take_wait_cycles`]). The Count register ticks once every
//! two PCycles. Caches are not modelled: `CACHE` is a no-op.
#![forbid(unsafe_code)]

mod cop0;
mod exec;
mod fpu;
mod spin;
mod state;

pub use cop0::TlbEntry;

/// Exception codes (`Cause.ExcCode`, table 5.5).
pub mod exc {
    /// Interrupt.
    pub const INT: u32 = 0;
    /// TLB modification.
    pub const MOD: u32 = 1;
    /// TLB miss or invalid on a load or fetch.
    pub const TLBL: u32 = 2;
    /// TLB miss or invalid on a store.
    pub const TLBS: u32 = 3;
    /// Address error on a load or fetch.
    pub const ADEL: u32 = 4;
    /// Address error on a store.
    pub const ADES: u32 = 5;
    /// Bus error on a fetch.
    pub const IBE: u32 = 6;
    /// Bus error on data.
    pub const DBE: u32 = 7;
    /// `SYSCALL`.
    pub const SYS: u32 = 8;
    /// `BREAK`.
    pub const BP: u32 = 9;
    /// Reserved instruction.
    pub const RI: u32 = 10;
    /// Coprocessor unusable.
    pub const CPU: u32 = 11;
    /// Integer overflow.
    pub const OV: u32 = 12;
    /// Trap.
    pub const TR: u32 = 13;
    /// Floating-point exception.
    pub const FPE: u32 = 15;
}

/// Status register bits (table 5.3).
pub mod status {
    /// Interrupt enable.
    pub const IE: u32 = 1 << 0;
    /// Exception level.
    pub const EXL: u32 = 1 << 1;
    /// Error level.
    pub const ERL: u32 = 1 << 2;
    /// Mode field (`KSU`): 0 kernel, 1 supervisor, 2 user.
    pub const KSU: u32 = 3 << 3;
    /// 64-bit user addressing.
    pub const UX: u32 = 1 << 5;
    /// 64-bit supervisor addressing.
    pub const SX: u32 = 1 << 6;
    /// 64-bit kernel addressing.
    pub const KX: u32 = 1 << 7;
    /// Interrupt mask field.
    pub const IM: u32 = 0xFF << 8;
    /// Soft reset or NMI happened.
    pub const SR: u32 = 1 << 20;
    /// Bootstrap exception vectors.
    pub const BEV: u32 = 1 << 22;
    /// Reverse endian in user mode.
    pub const RE: u32 = 1 << 25;
    /// 32 FPU registers instead of 16 pairs.
    pub const FR: u32 = 1 << 26;
    /// Coprocessor 0 usable in user mode.
    pub const CU0: u32 = 1 << 28;
    /// Coprocessor 1 (FPU) usable.
    pub const CU1: u32 = 1 << 29;
    /// Bits a write can change: no `TS` (21) or `RP` (27) on the R4600/R4700 (table 1.24).
    pub const WRITABLE: u32 = 0xF657_FFFF;
}

/// Which processor of the family (table 1.19, 2.2, 6.14 differ).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Model {
    /// IDT R4600 (PRId implementation `0x20`).
    #[default]
    R4600,
    /// IDT R4700 (PRId implementation `0x21`).
    R4700,
}

impl Model {
    /// `PRId` (and `FCR0`): implementation number in bits 15:8, revision 2.0 in bits 7:0.
    #[must_use]
    pub const fn prid(self) -> u32 {
        match self {
            Self::R4600 => 0x2020,
            Self::R4700 => 0x2120,
        }
    }

    /// Cycles until `HI`/`LO` hold a result, by instruction (table 2.2): `MULT`, `DIV`, `DMULT`,
    /// `DDIV` (the unsigned forms take the same).
    const fn muldiv_cycles(self) -> [u8; 4] {
        match self {
            Self::R4600 => [10, 42, 12, 74],
            Self::R4700 => [8, 42, 10, 74],
        }
    }

    /// `MUL.fmt` latency, single and double (table 6.14).
    const fn fmul_cycles(self) -> [u8; 2] {
        match self {
            Self::R4600 => [8, 8],
            Self::R4700 => [4, 5],
        }
    }
}

/// What the board wires on the processor's pins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Which processor.
    pub model: Model,
    /// `BigEndian` pin at reset (Config `BE`).
    pub big_endian: bool,
    /// System clock ratio (Config `EC`): 0 for the pipeline clock divided by 2, and so on.
    pub ec: u8,
}

impl Default for Config {
    fn default() -> Self {
        Self { model: Model::R4600, big_endian: false, ec: 0 }
    }
}

/// The physical bus the processor reads and writes.
///
/// Addresses are physical, already translated. Values are in the processor's byte order, so a
/// halfword, word or doubleword read is aligned and holds the bytes as the CPU sees them.
pub trait Bus {
    /// Reads a byte.
    fn read_u8(&mut self, addr: u32) -> u8;
    /// Reads an aligned halfword.
    fn read_u16(&mut self, addr: u32) -> u16;
    /// Reads an aligned word.
    fn read_u32(&mut self, addr: u32) -> u32;
    /// Reads an aligned doubleword. Defaults to two words, the lower address the low word (a
    /// little-endian bus); a big-endian bus overrides it.
    #[inline]
    fn read_u64(&mut self, addr: u32) -> u64 {
        let lo = self.read_u32(addr);
        let hi = self.read_u32(addr.wrapping_add(4));
        (u64::from(hi) << 32) | u64::from(lo)
    }
    /// Writes a byte.
    fn write_u8(&mut self, addr: u32, val: u8);
    /// Writes an aligned halfword.
    fn write_u16(&mut self, addr: u32, val: u16);
    /// Writes an aligned word.
    fn write_u32(&mut self, addr: u32, val: u32);
    /// Writes an aligned doubleword. Defaults to two words, low word first (little-endian).
    #[inline]
    fn write_u64(&mut self, addr: u32, val: u64) {
        self.write_u32(addr, val as u32);
        self.write_u32(addr.wrapping_add(4), (val >> 32) as u32);
    }
    /// Fetches an instruction word. Defaults to [`Bus::read_u32`].
    #[inline]
    fn fetch_u32(&mut self, addr: u32) -> u32 {
        self.read_u32(addr)
    }
    /// Pipeline cycles the accesses since the last call stalled for (slow memory, `RdRdy`).
    /// Asked once per instruction; the default is none.
    #[inline(always)]
    fn take_wait_cycles(&mut self) -> u64 {
        0
    }
}

/// Forwarding for mutable references, so `&mut dyn Bus` works under `dyn-bus`.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read_u8(&mut self, addr: u32) -> u8 {
        (**self).read_u8(addr)
    }
    #[inline(always)]
    fn read_u16(&mut self, addr: u32) -> u16 {
        (**self).read_u16(addr)
    }
    #[inline(always)]
    fn read_u32(&mut self, addr: u32) -> u32 {
        (**self).read_u32(addr)
    }
    #[inline(always)]
    fn read_u64(&mut self, addr: u32) -> u64 {
        (**self).read_u64(addr)
    }
    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        (**self).write_u8(addr, val);
    }
    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16) {
        (**self).write_u16(addr, val);
    }
    #[inline(always)]
    fn write_u32(&mut self, addr: u32, val: u32) {
        (**self).write_u32(addr, val);
    }
    #[inline(always)]
    fn write_u64(&mut self, addr: u32, val: u64) {
        (**self).write_u64(addr, val);
    }
    #[inline(always)]
    fn fetch_u32(&mut self, addr: u32) -> u32 {
        (**self).fetch_u32(addr)
    }
    #[inline(always)]
    fn take_wait_cycles(&mut self) -> u64 {
        (**self).take_wait_cycles()
    }
}

/// Start of kseg0.
const KSEG_BASE: u64 = 0xFFFF_FFFF_8000_0000;

/// Reset vector (`0xBFC0_0000`, sign-extended).
pub const RESET_VECTOR: u64 = 0xFFFF_FFFF_BFC0_0000;

/// A MIPS III processor.
#[derive(Clone, Debug)]
pub struct Mips3 {
    /// General registers; `r[0]` reads zero.
    pub(crate) r: [u64; 32],
    pub(crate) hi: u64,
    pub(crate) lo: u64,
    /// Address of the next instruction to run.
    pub(crate) pc: u64,
    /// Address of the one after it (the branch target once a branch ran).
    pub(crate) npc: u64,
    /// Address of the instruction running now, for exceptions.
    pub(crate) cur_pc: u64,
    /// Whether the instruction running now sits in a delay slot.
    pub(crate) cur_delay: bool,
    /// Whether the next instruction sits in a delay slot.
    pub(crate) next_delay: bool,
    pub(crate) cycles: u64,
    /// Cycle at which `HI`/`LO` hold the last multiply or divide.
    pub(crate) hilo_ready: u64,
    pub(crate) ll_bit: bool,
    /// Stopped by `WAIT` until an interrupt pin is asserted.
    pub(crate) waiting: bool,
    pub(crate) cp0: cop0::Cop0,
    pub(crate) tlb: [TlbEntry; 48],
    /// `Int[5:0]` pin levels, bit n for `Int[n]` (Cause `IP[n+2]`).
    pub(crate) pins: u8,
    /// Whether Count reached Compare since Compare was written (Cause `IP7`).
    pub(crate) timer_irq: bool,
    pub(crate) fpr: [u64; 32],
    pub(crate) fcr31: u32,
    pub(crate) config: Config,
    // Derived from the state above, recomputed on change and on load; never saved.
    /// An enabled interrupt is pending.
    pub(crate) int_pending: bool,
    /// The processor is in kernel mode (kseg0/kseg1 usable).
    pub(crate) kernel: bool,
    /// Cycle at which Count reaches Compare.
    pub(crate) timer_cycle: u64,
    /// The end of the current run.
    pub(crate) until: u64,
    /// Where the hot loop stops ([`Self::refresh_stop`]).
    pub(crate) stop: u64,
    /// The last taken backward branch, whether it was taken last time, whether its loop is to
    /// be looked at, and what it is.
    pub(crate) spin_pc: u64,
    pub(crate) spin_taken: bool,
    pub(crate) spin_pending: bool,
    pub(crate) spin_verdict: spin::Verdict,
}

impl Mips3 {
    /// A processor with `config` wired, held at its reset vector.
    #[must_use]
    pub fn new(config: Config) -> Self {
        let mut cpu = Self {
            r: [0; 32],
            hi: 0,
            lo: 0,
            pc: RESET_VECTOR,
            npc: RESET_VECTOR + 4,
            cur_pc: RESET_VECTOR,
            cur_delay: false,
            next_delay: false,
            cycles: 0,
            hilo_ready: 0,
            ll_bit: false,
            waiting: false,
            cp0: cop0::Cop0::default(),
            tlb: [TlbEntry::default(); 48],
            pins: 0,
            timer_irq: false,
            fpr: [0; 32],
            fcr31: 0,
            config,
            int_pending: false,
            kernel: true,
            timer_cycle: u64::MAX,
            until: 0,
            stop: 0,
            spin_pc: u64::MAX,
            spin_taken: false,
            spin_pending: false,
            spin_verdict: spin::Verdict::Unknown,
        };
        cpu.reset();
        cpu
    }

    /// Cold reset: `ERL` and `BEV` set, execution from [`RESET_VECTOR`]. The cycle count is kept.
    pub fn reset(&mut self) {
        self.r = [0; 32];
        self.hi = 0;
        self.lo = 0;
        self.pc = RESET_VECTOR;
        self.npc = RESET_VECTOR + 4;
        self.cur_pc = RESET_VECTOR;
        self.cur_delay = false;
        self.next_delay = false;
        self.hilo_ready = self.cycles;
        self.ll_bit = false;
        self.waiting = false;
        self.cp0 = cop0::Cop0::default();
        self.cp0.status = status::ERL | status::BEV;
        self.cp0.prid = self.config.model.prid();
        self.cp0.config = cop0::config_value(&self.config, 0);
        self.cp0.wired = 0;
        self.cp0.random_base = self.cycles;
        self.cp0.count_base = 0;
        self.cp0.count_half = self.cycles >> 1;
        self.cp0.compare = 0;
        self.tlb = [TlbEntry::default(); 48];
        self.timer_irq = false;
        self.fpr = [0; 32];
        self.fcr31 = 0;
        self.refresh_derived();
    }

    /// The configuration the processor was built with.
    #[must_use]
    pub const fn config(&self) -> Config {
        self.config
    }

    /// Pipeline cycles run since power-on.
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Address of the next instruction.
    #[inline]
    #[must_use]
    pub const fn pc(&self) -> u64 {
        self.pc
    }

    /// General register `n` (`0..32`).
    #[inline]
    #[must_use]
    pub const fn reg(&self, n: usize) -> u64 {
        self.r[n & 31]
    }

    /// Sets general register `n` (`0` stays zero).
    pub fn set_reg(&mut self, n: usize, val: u64) {
        self.forget_spin();
        if n & 31 != 0 {
            self.r[n & 31] = val;
        }
    }

    /// `HI` and `LO`.
    #[must_use]
    pub const fn hilo(&self) -> (u64, u64) {
        (self.hi, self.lo)
    }

    /// Moves execution to `pc` (sign-extended 32-bit or 64-bit virtual address).
    pub fn set_pc(&mut self, pc: u64) {
        self.forget_spin();
        self.pc = pc;
        self.npc = pc.wrapping_add(4);
        self.next_delay = false;
    }

    /// COP0 register `n` as `DMFC0` would read it.
    #[must_use]
    pub fn cp0_reg(&self, n: usize) -> u64 {
        self.read_cp0(n & 31)
    }

    /// Writes COP0 register `n` as `DMTC0` would.
    pub fn set_cp0_reg(&mut self, n: usize, val: u64) {
        self.forget_spin();
        self.write_cp0(n & 31, val);
    }

    /// FPU register `n` as raw 64 bits (in `FR=0` mode the even register holds the pair).
    #[must_use]
    pub const fn fpr(&self, n: usize) -> u64 {
        self.fpr[n & 31]
    }

    /// FPU control and status register (`FCR31`).
    #[must_use]
    pub const fn fcr31(&self) -> u32 {
        self.fcr31
    }

    /// Whether `WAIT` stopped the pipeline.
    #[must_use]
    pub const fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// Drives interrupt pin `Int[n]` (`n` in `0..6`; Cause `IP[n+2]`). Level-sensitive.
    pub fn set_irq_line(&mut self, n: u8, asserted: bool) {
        let bit = 1u8 << (n.min(5));
        let pins = if asserted { self.pins | bit } else { self.pins & !bit };
        if pins != self.pins {
            self.pins = pins;
            // A pin is an input of a spin loop: what it computed before may change now.
            self.forget_spin();
            self.update_int();
        }
    }

    /// Adds `n` stall cycles to the running instruction (slow memory seen by the board).
    pub fn stall(&mut self, n: u64) {
        self.cycles += n;
    }

    /// Runs instructions until [`Self::cycles`] reaches `until`.
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, until);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until);
    }

    /// Runs one instruction (or takes one interrupt, or waits one cycle). Returns the cycles used.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u64 {
        let start = self.cycles;
        let until = start + 1;
        self.run(bus, until);
        self.cycles - start
    }

    #[inline(never)]
    fn run_body<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.until = until;
        self.refresh_stop();
        loop {
            // The hot loop: one compare an instruction. Every event (the timer, an interrupt,
            // `WAIT`, a spin loop to look at) lowers `stop` to leave it.
            while self.cycles < self.stop {
                self.exec_one(bus);
            }
            if self.cycles >= until {
                break;
            }
            self.event(bus, until);
        }
    }

    /// What made the hot loop stop short of `until`.
    #[cold]
    #[inline(never)]
    fn event<B: Bus>(&mut self, bus: &mut B, until: u64) {
        if self.spin_pending {
            self.spin_skip(bus, until);
        } else if self.cycles >= self.timer_cycle {
            self.timer_reached();
        } else if self.int_pending && !self.next_delay {
            self.take_interrupt();
        } else if self.waiting {
            self.wait_until(until);
        } else {
            // An interrupt waits for a delay slot to finish.
            self.exec_one(bus);
        }
        self.refresh_stop();
    }

    /// Where the hot loop must stop: the end of the run or the timer, or at once for an event.
    #[inline]
    pub(crate) fn refresh_stop(&mut self) {
        self.stop = if self.int_pending || self.waiting || self.spin_pending {
            0
        } else {
            self.until.min(self.timer_cycle)
        };
    }

    #[inline(always)]
    fn exec_one<B: Bus>(&mut self, bus: &mut B) {
        let pc = self.pc;
        self.cur_pc = pc;
        self.cur_delay = self.next_delay;
        self.next_delay = false;
        self.cycles += 1;
        let Some(op) = self.fetch(bus, pc) else {
            return;
        };
        self.pc = self.npc;
        self.npc = self.npc.wrapping_add(4);
        self.execute(bus, op);
        self.r[0] = 0;
        let wait = bus.take_wait_cycles();
        if wait != 0 {
            self.cycles += wait;
        }
    }

    #[inline(always)]
    fn fetch<B: Bus>(&mut self, bus: &mut B, pc: u64) -> Option<u32> {
        let off = pc.wrapping_sub(KSEG_BASE);
        if off & 0xFFFF_FFFF_C000_0003 == 0 && self.kernel {
            return Some(bus.fetch_u32(off as u32 & 0x1FFF_FFFF));
        }
        self.fetch_slow(bus, pc)
    }

    #[cold]
    #[inline(never)]
    fn fetch_slow<B: Bus>(&mut self, bus: &mut B, pc: u64) -> Option<u32> {
        if pc & 3 != 0 {
            self.address_error(pc, false);
            return None;
        }
        let phys = self.translate_slow(pc, cop0::Access::Fetch)?;
        Some(bus.fetch_u32(phys))
    }

    /// Count reached Compare: raise `IP7` and schedule the next match a full wrap later.
    #[cold]
    #[inline(never)]
    fn timer_reached(&mut self) {
        self.timer_irq = true;
        self.timer_cycle = self.timer_cycle.saturating_add(1 << 33);
        self.update_int();
    }

    #[cold]
    #[inline(never)]
    fn wait_until(&mut self, until: u64) {
        if self.pins != 0 || self.timer_irq || self.cp0.cause & 0x300 != 0 {
            self.waiting = false;
            return;
        }
        self.cycles = until.min(self.timer_cycle).max(self.cycles + 1);
    }

    /// Recomputes what is derived from Status, Cause, pins and the timer.
    pub(crate) fn update_int(&mut self) {
        let st = self.cp0.status;
        let enabled = st & (status::IE | status::EXL | status::ERL) == status::IE;
        let ip = self.ip_bits();
        self.int_pending = enabled && (ip & (st >> 8) & 0xFF) != 0;
        self.kernel = st & (status::EXL | status::ERL) != 0 || st & status::KSU == 0;
        self.refresh_stop();
    }

    /// Cause `IP[7:0]`: software bits, `Int[5:0]` pins, and the timer on `IP7`.
    #[inline]
    pub(crate) fn ip_bits(&self) -> u32 {
        ((self.cp0.cause >> 8) & 3) | (u32::from(self.pins) << 2) | (u32::from(self.timer_irq) << 7)
    }

    pub(crate) fn refresh_derived(&mut self) {
        self.forget_spin();
        self.update_int();
        self.schedule_timer();
    }

    /// Cycle at which Count next equals Compare.
    pub(crate) fn schedule_timer(&mut self) {
        let now_half = self.cycles >> 1;
        let count = self.count_now();
        let mut delta = u64::from(self.cp0.compare.wrapping_sub(count));
        if delta == 0 {
            delta = 1 << 32;
        }
        self.timer_cycle = (now_half + delta) << 1;
        self.refresh_stop();
    }

    /// Count, ticking once every two pipeline cycles.
    #[inline]
    pub(crate) fn count_now(&self) -> u32 {
        self.cp0
            .count_base
            .wrapping_add(((self.cycles >> 1).wrapping_sub(self.cp0.count_half)) as u32)
    }

    #[cold]
    #[inline(never)]
    fn take_interrupt(&mut self) {
        self.waiting = false;
        // The interrupted instruction is flushed from the pipeline: one cycle.
        self.cycles += 1;
        self.cur_pc = self.pc;
        self.cur_delay = false;
        self.exception(exc::INT);
    }
}
