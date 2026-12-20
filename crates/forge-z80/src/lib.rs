//! The Zilog Z80, our own implementation from public documentation and tests, exact to each bus
//! cycle.
//!
//! **What it rests on** is listed in the crate's `README.md`; each rule's comment names its source.
//! Comments call Zilog's *Z80 CPU User Manual* (UM0080) "the manual", Sean Young's *The Undocumented
//! Z80 Documented* (v0.91, 2005) "Young", and the pages of David Banks's Z80Decoder wiki "Banks".
//!
//! # The contract with a machine
//!
//! - **Time** is counted in the CPU's own clock cycles (T-states) since power on: [`Cpu::cycles`].
//!   The machine converts it to its own clock. The CPU only ever moves it forward.
//! - **Every access names its cycle** (`at`): the T-state in which the Z80 samples `/WAIT` for that
//!   access (documented per kind in [`Bus`]). A machine catches its other chips up to that cycle
//!   before it answers, so lazy catch-up is exact. Within one instruction, `at` never goes back.
//! - **Waits:** a device that holds `/WAIT` low in an I/O write says for how many T-states with
//!   the value that [`Bus::output`] returns. They are added inside that cycle, after its automatic
//!   wait, so every later access and [`Cpu::cycles`] move with them.
//! - **Interrupts:** `/INT` is a level, asked of [`Bus::int`] at the cycle where the Z80 samples it,
//!   the last T-state of each instruction. `/NMI` is an edge: a machine whose chip drives the pin
//!   reports each fall through [`Bus::nmi`], asked at the same cycle; a button that makes one edge
//!   can call [`Cpu::nmi`] instead.
//! - **Doing nothing:** while halted, the CPU asks [`Bus::next_interrupt`] and [`Bus::next_nmi`]
//!   and passes the time up to the earlier (or to `until`) in one step, with the same cycles and R
//!   register as running NOPs.
//! - **Asking less:** while running, [`Cpu::run`] samples `/INT` only from the cycle that
//!   [`Bus::next_interrupt`] gave on, and `/NMI` from the one that [`Bus::next_nmi`] gave, or
//!   after a write, an I/O access or an acknowledge.
//! - It allocates nothing, has no threads and no `unsafe`, and its state is plain data
//!   ([`forge_state::Stateful`]).
//!
//! ```
//! use forge_z80::{Bus, Cpu};
//!
//! struct Machine {
//!     memory: Vec<u8>,
//! }
//!
//! impl Bus for Machine {
//!     fn read(&mut self, address: u16, _at: u64) -> u8 {
//!         self.memory[usize::from(address)]
//!     }
//!     fn write(&mut self, address: u16, value: u8, _at: u64) {
//!         self.memory[usize::from(address)] = value;
//!     }
//!     fn input(&mut self, _port: u16, _at: u64) -> u8 {
//!         0xFF
//!     }
//!     fn output(&mut self, _port: u16, _value: u8, _at: u64) -> u32 {
//!         0
//!     }
//!     fn int(&mut self, _at: u64) -> bool {
//!         false
//!     }
//! }
//!
//! let mut machine = Machine { memory: vec![0; 0x10000] };
//! machine.memory[..3].copy_from_slice(&[0x3E, 0x42, 0x76]); // LD A,$42 and HALT
//! let mut cpu = Cpu::new();
//! cpu.run(&mut machine, 1000);
//! assert_eq!((cpu.a, cpu.pc, cpu.halted), (0x42, 3, true));
//! assert_eq!(cpu.cycles(), 1003); // 7 + 4, then NOPs while halted.
//! ```
#![forbid(unsafe_code)]

mod alu;
mod execute;
mod state;

/// What the CPU is connected to. Every method gets the T-state of the access.
///
/// `at` is the T-state in which the Z80 samples `/WAIT` for the access: the second T-state (T2)
/// of an opcode fetch, a memory read and a memory write, the third (the automatic wait, TW) of an
/// I/O read or write, and the fourth (the second automatic wait) of an interrupt acknowledge. A
/// machine cycle that starts at T-state `t` thus names `t + 1`, `t + 2` or `t + 3`. The cycles
/// and their automatic waits are the manual's (chapter "Timing", figures "Instruction Op Code
/// Fetch", "Memory Read or Write Cycle", "Input or Output Cycles" and "Interrupt Request/Acknowledge
/// Cycle"); where in them each access falls agrees with every case of SingleStepTests' z80 set.
pub trait Bus {
    /// An opcode fetch (an M1 cycle). By default the same as [`Bus::read`].
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        self.read(address, at)
    }
    /// A memory read.
    fn read(&mut self, address: u16, at: u64) -> u8;
    /// A memory write.
    fn write(&mut self, address: u16, value: u8, at: u64);
    /// An I/O read (`IN`): all 16 address lines, as the Z80 drives them.
    fn input(&mut self, port: u16, at: u64) -> u8;
    /// An I/O write (`OUT`). Returns the number of further wait states for which the device holds
    /// `/WAIT` low (0 when it stays high). They are added after the cycle's automatic wait, so they
    /// lengthen this cycle and move every later access.
    fn output(&mut self, port: u16, value: u8, at: u64) -> u32;
    /// The `/INT` line at cycle `at`: true while it is held low.
    fn int(&mut self, at: u64) -> bool;
    /// The first cycle at or after `at` where `/INT` could go low, without any further write, I/O
    /// access or acknowledge (memory reads and fetches must not change it). `u64::MAX` for never.
    /// The time may be too early, which costs only another question, and never too late.
    ///
    /// [`Cpu::run`] asks it after a sample of `/INT` found it high, and does not sample `/INT`
    /// again before that cycle unless a write, an I/O access or an acknowledge came in between;
    /// a halted CPU skips to it. So a machine whose `/INT` needs work to find out (a video chip
    /// that has to catch up) does that work only near the interrupt. The default skips nothing.
    fn next_interrupt(&mut self, at: u64) -> u64 {
        at
    }
    /// What the bus holds in an interrupt acknowledge cycle (the IM 2 vector, or the IM 0 opcode).
    /// It is asked in IM 1 too, where the CPU ignores it.
    fn acknowledge(&mut self, _at: u64) -> u8 {
        0xFF
    }
    /// Whether `/NMI` fell at or before cycle `at`, since the last time this said so. Each fall is
    /// reported once. The Z80 latches the falling edge and takes it after the instruction in which
    /// it is sampled, at the same cycle as `/INT` (the manual, "Non-Maskable Interrupt Response";
    /// Young, 5), so a fall that the line undoes before then is still taken. The default has no
    /// `/NMI` pin.
    fn nmi(&mut self, _at: u64) -> bool {
        false
    }
    /// The first cycle at or after `at` at which [`Bus::nmi`] could say true, without any further
    /// write, I/O access or acknowledge (memory reads and fetches must not change it). `u64::MAX`
    /// for never, the default. As for [`Bus::next_interrupt`], too early costs only another
    /// question, and it must never be too late.
    fn next_nmi(&mut self, _at: u64) -> u64 {
        u64::MAX
    }
    /// `/BUSREQ`: for how many cycles from `at` a device holds the bus, asked at the end of
    /// each instruction. The Z80 finishes the machine cycle in which it samples the pin, floats
    /// its buses and does nothing until the pin goes high again (the manual, "Bus
    /// Request/Acknowledge Cycle"). Asking only between instructions is coarser than the
    /// machine cycle; a device that asks for the bus in the last cycle of an instruction, as a
    /// DMA that a write starts, gets it at the same point. The default never asks.
    fn bus_request(&mut self, _at: u64) -> u64 {
        0
    }
    /// The refresh that ends an M1 cycle (an opcode or prefix fetch, or a NOP while halted): the
    /// wait states the board adds to that cycle, as a clock that `/M1` slows does. Asked only
    /// when [`Bus::has_waits`] says so. The default adds none.
    fn refresh(&mut self, _at: u64) -> u32 {
        0
    }
    /// The wait states for the memory read or write just made, that the device holds `/WAIT`
    /// low for. Asked only when [`Bus::has_waits`] says so. The default adds none.
    fn memory_waits(&mut self) -> u32 {
        0
    }
    /// Whether [`Bus::refresh`] and [`Bus::memory_waits`] are asked; a halted CPU then passes
    /// its NOPs one at a time. Asked as each run or step starts. The default is false.
    fn has_waits(&self) -> bool {
        false
    }
}

/// The bus a reference points to: with `dyn-bus`, the CPU runs on `&mut dyn Bus`, so
/// its code is built once rather than once for each bus.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        (**self).fetch(address, at)
    }

    #[inline(always)]
    fn read(&mut self, address: u16, at: u64) -> u8 {
        (**self).read(address, at)
    }

    #[inline(always)]
    fn write(&mut self, address: u16, value: u8, at: u64) {
        (**self).write(address, value, at)
    }

    #[inline(always)]
    fn input(&mut self, port: u16, at: u64) -> u8 {
        (**self).input(port, at)
    }

    #[inline(always)]
    fn output(&mut self, port: u16, value: u8, at: u64) -> u32 {
        (**self).output(port, value, at)
    }

    #[inline(always)]
    fn int(&mut self, at: u64) -> bool {
        (**self).int(at)
    }

    #[inline(always)]
    fn next_interrupt(&mut self, at: u64) -> u64 {
        (**self).next_interrupt(at)
    }

    #[inline(always)]
    fn acknowledge(&mut self, at: u64) -> u8 {
        (**self).acknowledge(at)
    }

    #[inline(always)]
    fn nmi(&mut self, at: u64) -> bool {
        (**self).nmi(at)
    }

    #[inline(always)]
    fn next_nmi(&mut self, at: u64) -> u64 {
        (**self).next_nmi(at)
    }

    #[inline(always)]
    fn bus_request(&mut self, at: u64) -> u64 {
        (**self).bus_request(at)
    }

    #[inline(always)]
    fn refresh(&mut self, at: u64) -> u32 {
        (**self).refresh(at)
    }

    #[inline(always)]
    fn memory_waits(&mut self) -> u32 {
        (**self).memory_waits()
    }

    #[inline(always)]
    fn has_waits(&self) -> bool {
        (**self).has_waits()
    }
}

/// A bus that notes each access that can change when `/INT` goes low: a write, an I/O access or
/// an acknowledge.
struct Watched<'a, B: Bus> {
    bus: &'a mut B,
    touched: bool,
}

impl<B: Bus> Bus for Watched<'_, B> {
    #[inline(always)]
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        self.bus.fetch(address, at)
    }
    #[inline(always)]
    fn read(&mut self, address: u16, at: u64) -> u8 {
        self.bus.read(address, at)
    }
    #[inline(always)]
    fn write(&mut self, address: u16, value: u8, at: u64) {
        self.touched = true;
        self.bus.write(address, value, at);
    }
    #[inline(always)]
    fn input(&mut self, port: u16, at: u64) -> u8 {
        self.touched = true;
        self.bus.input(port, at)
    }
    #[inline(always)]
    fn output(&mut self, port: u16, value: u8, at: u64) -> u32 {
        self.touched = true;
        self.bus.output(port, value, at)
    }
    #[inline(always)]
    fn int(&mut self, at: u64) -> bool {
        self.bus.int(at)
    }
    #[inline(always)]
    fn next_interrupt(&mut self, at: u64) -> u64 {
        self.bus.next_interrupt(at)
    }
    #[inline(always)]
    fn acknowledge(&mut self, at: u64) -> u8 {
        self.touched = true;
        self.bus.acknowledge(at)
    }
    #[inline(always)]
    fn nmi(&mut self, at: u64) -> bool {
        self.bus.nmi(at)
    }
    #[inline(always)]
    fn next_nmi(&mut self, at: u64) -> u64 {
        self.bus.next_nmi(at)
    }
    #[inline(always)]
    fn bus_request(&mut self, at: u64) -> u64 {
        self.bus.bus_request(at)
    }
    #[inline(always)]
    fn refresh(&mut self, at: u64) -> u32 {
        self.bus.refresh(at)
    }
    #[inline(always)]
    fn memory_waits(&mut self) -> u32 {
        self.bus.memory_waits()
    }
    #[inline(always)]
    fn has_waits(&self) -> bool {
        self.bus.has_waits()
    }
}

/// The cycles before which [`Cpu::run`] knows the interrupt pins without asking: `/INT` stays
/// high before `int`, and `/NMI` cannot fall before `nmi`.
#[derive(Clone, Copy, Default)]
struct Quiet {
    int: u64,
    nmi: u64,
}

/// The bits of [`Cpu::f`], the flags (Young, 2.3).
pub mod flag {
    /// Carry.
    pub const C: u8 = 0x01;
    /// The last operation was a subtraction.
    pub const N: u8 = 0x02;
    /// Parity, or signed overflow.
    pub const PV: u8 = 0x04;
    /// Bit 3 of a result, undocumented (XF, or "flag 3").
    pub const X: u8 = 0x08;
    /// The carry out of bit 3, the half carry.
    pub const H: u8 = 0x10;
    /// Bit 5 of a result, undocumented (YF, or "flag 5").
    pub const Y: u8 = 0x20;
    /// The result is zero.
    pub const Z: u8 = 0x40;
    /// The sign, bit 7 of a result.
    pub const S: u8 = 0x80;
}

/// A Z80: all of its registers and inner state as plain data.
///
/// The registers are public for tests, debuggers and machines that start a program without a
/// boot ROM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// The accumulator.
    pub a: u8,
    /// The flags ([`flag`]).
    pub f: u8,
    /// BC.
    pub bc: u16,
    /// DE.
    pub de: u16,
    /// HL.
    pub hl: u16,
    /// IX. Its halves are the undocumented IXH and IXL (Young, 3.2).
    pub ix: u16,
    /// IY, with IYH and IYL.
    pub iy: u16,
    /// The stack pointer.
    pub sp: u16,
    /// The program counter. While halted, it is the address after the `HALT`.
    pub pc: u16,
    /// MEMPTR, the inner address register whose high byte `BIT n,(HL)` shows in flags 3 and 5
    /// (Young, 4.1).
    pub wz: u16,
    /// AF', the other AF, with A in the high byte.
    pub af_alt: u16,
    /// BC'.
    pub bc_alt: u16,
    /// DE'.
    pub de_alt: u16,
    /// HL'.
    pub hl_alt: u16,
    /// The interrupt vector register.
    pub i: u8,
    /// The refresh register. Its low 7 bits count M1 cycles, and bit 7 changes only with
    /// `LD R,A` (Young, 6.1).
    pub r: u8,
    /// Maskable interrupts are taken.
    pub iff1: bool,
    /// The copy of `iff1` that an NMI keeps, and `LD A,I` shows (Young, 5.3).
    pub iff2: bool,
    /// The interrupt mode: 0, 1 or 2.
    pub im: u8,
    /// Q: the flags that the last instruction wrote, or 0 if it wrote none. `SCF` and `CCF`
    /// read it (Banks, "SCF/CCF").
    pub q: u8,
    /// The last instruction was `LD A,I` or `LD A,R`: a maskable interrupt taken now clears
    /// the parity flag that it set (the manual, `LD A,I` and `LD A,R`).
    pub p: bool,
    /// The last instruction was `EI`, so no maskable interrupt is taken before the next one ends
    /// (Young, 5.5).
    pub ei: bool,
    /// The CPU executed `HALT`, and runs NOPs until an interrupt (the manual, "HALT Exit").
    pub halted: bool,
    /// An edge on `/NMI` that was not taken yet.
    pub nmi_pending: bool,
    /// A `DD` (1) or `FD` (2) prefix was fetched, and the opcode that it applies to was not. It is
    /// only set after a run of several prefixes, which Young (3.7) says act one after the other.
    pub(crate) prefix: u8,
    /// Enables Zilog Z180 / Hitachi HD64180 extended `ED` instructions (`IN0`, `OUT0`, `OTIM`,
    /// `OTDM`, `OTIMR`, `OTDMR`, `TST`, `TSTIO`, `MLT`, `SLP`). False by default (standard Z80).
    pub(crate) z180: bool,
    /// The bus adds wait states ([`Bus::has_waits`]), as the current run or step found.
    pub(crate) waits: bool,
    cycles: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// A CPU as at power on (reset held long enough). Young (2.4): AF and SP are $FFFF after
    /// power on, and the others undefined, which he advises to emulate as $FFFF; PC, IFF1, IFF2,
    /// IM, I and R are 0. MEMPTR is 0 (guess: no source says).
    #[must_use]
    pub fn new() -> Self {
        Self {
            a: 0xFF,
            f: 0xFF,
            bc: 0xFFFF,
            de: 0xFFFF,
            hl: 0xFFFF,
            ix: 0xFFFF,
            iy: 0xFFFF,
            sp: 0xFFFF,
            pc: 0,
            wz: 0,
            af_alt: 0xFFFF,
            bc_alt: 0xFFFF,
            de_alt: 0xFFFF,
            hl_alt: 0xFFFF,
            i: 0,
            r: 0,
            iff1: false,
            iff2: false,
            im: 0,
            q: 0,
            p: false,
            ei: false,
            halted: false,
            nmi_pending: false,
            prefix: 0,
            z180: false,
            waits: false,
            cycles: 0,
        }
    }

    /// Creates a CPU with Zilog Z180 / Hitachi HD64180 extended `ED` instructions enabled.
    #[must_use]
    pub fn new_z180() -> Self {
        let mut cpu = Self::new();
        cpu.z180 = true;
        cpu
    }

    /// Enables or disables Zilog Z180 / Hitachi HD64180 extended `ED` instructions.
    pub fn set_z180(&mut self, enabled: bool) {
        self.z180 = enabled;
    }

    /// Returns `true` when Zilog Z180 / Hitachi HD64180 extended `ED` instructions are enabled.
    #[must_use]
    pub const fn is_z180(&self) -> bool {
        self.z180
    }

    /// T-states since power on.
    #[must_use]
    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Moves the T-state count to `cycles`, for a board whose device holds the CPU off the bus
    /// (/BUSREQ, /WAIT, /RESET) for a stretch that it cannot give [`Bus::bus_request`] in advance:
    /// the CPU's clock runs on while it does nothing.
    pub fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// The `/RESET` input. Young (2.5, `RESET`): it clears PC, I and R and both interrupt
    /// flip-flops and sets IM 0, and AF and SP become $FFFF. The other registers keep their
    /// values (the manual lists only these). It ends a `HALT`, and a pending NMI edge and a pending
    /// prefix are dropped (guess). It takes no time here: the machine holds the pin.
    pub fn reset(&mut self) {
        self.pc = 0;
        self.i = 0;
        self.r = 0;
        self.iff1 = false;
        self.iff2 = false;
        self.im = 0;
        self.a = 0xFF;
        self.f = 0xFF;
        self.sp = 0xFFFF;
        self.q = 0;
        self.p = false;
        self.ei = false;
        self.halted = false;
        self.nmi_pending = false;
        self.prefix = 0;
    }

    /// An edge on `/NMI`: taken after the current instruction, even right after `EI` (EI only
    /// holds off maskable interrupts: Young, 5.5; Banks, "NMI during EI Anomaly"). For a button;
    /// a chip that drives the pin is [`Bus::nmi`].
    pub fn nmi(&mut self) {
        self.nmi_pending = true;
    }

    /// Runs whole instructions (and interrupts) until [`Cpu::cycles`] is at least `until`.
    ///
    /// It samples `/INT` only from the cycle that [`Bus::next_interrupt`] gave on, and `/NMI`
    /// from the one that [`Bus::next_nmi`] gave, or after a write, an I/O access or an
    /// acknowledge: before then the answers are known, so the result is the same as sampling at
    /// every instruction ([`Cpu::step`]). A test runs both ways and compares.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, until)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn run_body(&mut self, bus: &mut impl Bus, until: u64) {
        self.waits = bus.has_waits();
        let mut bus = Watched { bus, touched: false };
        let mut quiet = Quiet::default();
        while self.cycles < until {
            if self.halted {
                self.skip_halted(bus.bus, until);
                if self.cycles >= until {
                    break;
                }
            }
            if bus.touched {
                bus.touched = false;
                quiet = Quiet::default();
            }
            self.step_ahead(&mut bus, Some(&mut quiet));
        }
    }

    /// Runs one instruction, one interrupt's entry, or one NOP while halted. After a run of
    /// several `DD` and `FD` prefixes, it runs the opcode that the last one applies to.
    pub fn step(&mut self, bus: &mut impl Bus) {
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
    fn step_body(&mut self, bus: &mut impl Bus) {
        self.waits = bus.has_waits();
        self.step_ahead(bus, None);
    }

    /// [`Cpu::step`], which asks for the pins only where `quiet` does not know them, when it is
    /// given, and then moves it to what [`Bus::next_interrupt`] and [`Bus::next_nmi`] say.
    #[inline(always)]
    fn step_ahead(&mut self, bus: &mut impl Bus, mut quiet: Option<&mut Quiet>) {
        if self.prefix != 0 {
            // No interrupt is taken after a prefix (Young, 5.5). A fall of `/NMI` stays latched
            // in the bus until it is asked.
            let index = self.prefix;
            self.prefix = 0;
            self.start_instruction();
            self.index_prefixed(bus, index);
            return;
        }
        // A device that holds `/BUSREQ` has the bus first; the CPU waits.
        let held = bus.bus_request(self.cycles);
        if held > 0 {
            self.cycles += held;
        }
        // The inputs are sampled in the last T-state of the instruction before (the manual,
        // "Interrupt Request/Acknowledge Cycle"); NMI comes first (Young, 5).
        let at = self.cycles.saturating_sub(1);
        match quiet.as_deref_mut() {
            None => self.nmi_pending |= bus.nmi(at),
            Some(quiet) if at >= quiet.nmi => {
                self.nmi_pending |= bus.nmi(at);
                quiet.nmi = bus.next_nmi(at);
            }
            Some(_) => {}
        }
        if self.nmi_pending {
            self.take_nmi(bus);
            return;
        }
        if self.iff1 && !self.ei {
            let low = match quiet {
                None => bus.int(at),
                Some(quiet) if at >= quiet.int => {
                    let low = bus.int(at);
                    quiet.int = if low { 0 } else { bus.next_interrupt(at) };
                    low
                }
                Some(_) => false,
            };
            if low {
                self.take_int(bus);
                return;
            }
        }
        let q = self.start_instruction();
        if self.halted {
            // A NOP: an M1 cycle whose data is ignored (the manual, "HALT Exit"). The bus is told
            // only of its refresh, and only when it adds waits, so that skipping it gives the same
            // calls.
            if self.waits {
                self.cycles += u64::from(bus.refresh(self.cycles + 3));
            }
            self.cycles += 4;
            self.count_refresh(1);
            return;
        }
        let op = self.fetch_opcode(bus);
        match op {
            0xCB => self.cb_prefixed(bus),
            0xDD => self.index_prefixed(bus, 1),
            0xED => self.ed_prefixed(bus),
            0xFD => self.index_prefixed(bus, 2),
            _ => self.execute::<0>(bus, op, q),
        }
    }

    /// What every instruction does first: the flags written so far are the previous Q, which it
    /// returns, and `EI`'s and `LD A,I`'s marks end.
    #[inline(always)]
    fn start_instruction(&mut self) -> u8 {
        let q = self.q;
        self.q = 0;
        self.ei = false;
        self.p = false;
        q
    }

    /// Adds `count` M1 cycles to the 7 low bits of R (Young, 6.1).
    #[inline(always)]
    pub(crate) fn count_refresh(&mut self, count: u64) {
        let low = (u64::from(self.r) + count) & 0x7F;
        self.r = (self.r & 0x80) | low as u8;
    }

    /// Passes the NOPs of a halted CPU that cannot end in an interrupt in one step: those that
    /// start before `until`, sample `/INT` before [`Bus::next_interrupt`] and `/NMI` before
    /// [`Bus::next_nmi`].
    fn skip_halted(&mut self, bus: &mut impl Bus, until: u64) {
        if self.nmi_pending || self.prefix != 0 || self.waits {
            return;
        }
        let start = self.cycles;
        // The NOP that starts at `start + 4k` is preceded by a sample at `start + 4k - 1`.
        let first_sample = start.saturating_sub(1);
        // The pins first: what fell between two runs is no "next" one.
        self.nmi_pending |= bus.nmi(first_sample);
        let takes = self.iff1 && !self.ei;
        if self.nmi_pending || takes && bus.int(first_sample) {
            return;
        }
        let mut count = (until - start).div_ceil(4);
        if takes {
            let next = bus.next_interrupt(first_sample);
            count = count.min(next.saturating_sub(first_sample).div_ceil(4));
        }
        let next = bus.next_nmi(first_sample);
        count = count.min(next.saturating_sub(first_sample).div_ceil(4));
        self.cycles += count * 4;
        self.count_refresh(count);
        if count > 0 {
            self.q = 0;
            self.ei = false;
            self.p = false;
        }
    }

    /// An NMI (the manual, "Non-Maskable Interrupt Response"): an opcode fetch whose data is
    /// ignored and which takes 5 T-states, then PC is pushed and the CPU goes on at $0066, 11
    /// T-states in all (Young, 5.1). IFF1 is cleared and IFF2 kept (Young, 5.3).
    /// MEMPTR becomes $0066 (guess: as after a `CALL`; neither SingleStepTests nor z80test
    /// enter interrupts).
    fn take_nmi(&mut self, bus: &mut impl Bus) {
        self.nmi_pending = false;
        self.halted = false;
        self.q = 0;
        self.ei = false;
        self.p = false;
        let _ = bus.fetch(self.pc, self.cycles + 1);
        self.cycles += 5;
        self.count_refresh(1);
        self.iff1 = false;
        self.push(bus, self.pc);
        self.pc = 0x0066;
        self.wz = self.pc;
    }

    /// A maskable interrupt (the manual, "Interrupt Request/Acknowledge Cycle" and "Interrupt
    /// Response"): an M1 cycle with two automatic waits that reads the bus (6 T-states), and
    /// counts in R (Young, 6.1). Both flip-flops are cleared (Young, 5.3).
    ///
    /// - IM 0 runs the byte on the bus as an opcode, with its usual timing after that cycle: an
    ///   `RST` takes 13 T-states in all (Young, 5.2). Its further bytes, if it has any, are read
    ///   from memory at PC like those of any instruction (guess: a device would have to answer
    ///   them, and the sources used do not say how the Z80 reads them).
    /// - IM 1 is `RST $38`, 13 T-states (Young, 5.2).
    /// - IM 2 reads the handler's address at I × 256 + the byte on the bus, all 8 bits of it
    ///   (Young, 5.2 and 7.1), 19 T-states.
    ///
    /// MEMPTR becomes the handler's address in IM 1 and IM 2 (guess, as for an NMI).
    fn take_int(&mut self, bus: &mut impl Bus) {
        self.halted = false;
        if self.p {
            // The manual, LD A,I: "If an interrupt occurs during execution of this instruction,
            // the parity flag contains a 0".
            self.f &= !flag::PV;
        }
        self.q = 0;
        self.ei = false;
        self.p = false;
        self.iff1 = false;
        self.iff2 = false;
        let byte = bus.acknowledge(self.cycles + 3);
        self.cycles += 6;
        self.count_refresh(1);
        match self.im {
            0 => match byte {
                0xCB => self.cb_prefixed(bus),
                0xDD => self.index_prefixed(bus, 1),
                0xED => self.ed_prefixed(bus),
                0xFD => self.index_prefixed(bus, 2),
                _ => self.execute::<0>(bus, byte, 0),
            },
            1 => {
                self.cycles += 1;
                self.push(bus, self.pc);
                self.pc = 0x0038;
                self.wz = self.pc;
            }
            _ => {
                self.cycles += 1;
                self.push(bus, self.pc);
                let address = u16::from(self.i) << 8 | u16::from(byte);
                let low = self.read(bus, address);
                let high = self.read(bus, address.wrapping_add(1));
                self.pc = u16::from_le_bytes([low, high]);
                self.wz = self.pc;
            }
        }
    }
}
