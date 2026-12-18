//! The MOS 6502, exact to each bus cycle, for any machine that has one. It knows no console.
//!
//! **Every call to [`Bus::read`] or [`Bus::write`] is one cycle,** in the order in which the
//! processor puts them on the bus, dummy reads and writes included. The machine does in that call
//! whatever else happens in the cycle: its other chips run, and DMA that holds the processor up
//! (the 6502's RDY) is done inside a read, which is the only kind of cycle that RDY stops.
//!
//! After each cycle the processor looks at [`Bus::nmi`] and [`Bus::irq`], the levels of its two
//! interrupt lines in that cycle, as the hardware samples them.
//!
//! [`Variant::Ricoh2A03`] is the NES's: no decimal mode. The `nes6502` set of SingleStepTests checks
//! it, from the folder that `CHIP_TESTS` names (`tests/single_step.rs`).
//!
//! # What it rests on
//!
//! It is written from public documents and tests, and from no emulator's code. Each rule's comment
//! names its source:
//!
//! - pages of the NESdev Wiki, by their names: "CPU interrupts", "CPU power up state", "Status
//!   flags", "CPU unofficial opcodes" and "Programming with unofficial opcodes";
//! - "64doc": John West and Marko Mäkelä, *Documentation for the NMOS 65xx/85xx Instruction Set*
//!   (`6502_cpu.txt` on nesdev.org, revision 1.8 of 1994), for the bus cycles of every addressing
//!   mode, the unofficial instructions and decimal mode;
//! - "Clark": Bruce Clark, *Decimal Mode* (6502.org tutorials), appendix A, for the result and the
//!   flags of `ADC` and `SBC` in decimal mode on the NMOS 6502;
//! - SingleStepTests' `nes6502` set (MIT, Thomas Harte and others), test data that shows every bus
//!   cycle of every opcode, for what the documents leave open: the constant of `ANE`, and the
//!   bus while the processor is jammed;
//! - blargg's `instr_test-v5`, whose checksums come from an NES, for the constant of `LXA` on the
//!   2A03.
//!
//! A rule that none of them settles says that it is a guess.
//!
//! # Limits
//!
//! - `SHA`, `SHX`, `SHY` and `TAS` store a value that does not depend on RDY here: the wiki
//!   ("Programming with unofficial opcodes") says that DMA in their fourth cycle changes it, but
//!   DMA is done inside a read, where the processor does not see it.
//! - `ANE` uses the constant $EE on both variants, and `LXA` $FF on the 2A03 and $EE on the NMOS
//!   6502 ("CPU unofficial opcodes" calls them unstable; the reasons are at each).
//!
//! ```
//! use forge_6502::{Bus, Cpu, Variant};
//!
//! struct Machine {
//!     memory: Vec<u8>,
//! }
//!
//! impl Bus for Machine {
//!     fn read(&mut self, address: u16) -> u8 {
//!         self.memory[usize::from(address)]
//!     }
//!     fn write(&mut self, address: u16, value: u8) {
//!         self.memory[usize::from(address)] = value;
//!     }
//! }
//!
//! let mut machine = Machine { memory: vec![0; 0x10000] };
//! machine.memory[0xFFFC..0xFFFE].copy_from_slice(&[0x00, 0x80]); // The reset vector: $8000.
//! machine.memory[0x8000..0x8002].copy_from_slice(&[0xA9, 0x42]); // LDA #$42
//! let mut cpu = Cpu::new(Variant::Ricoh2A03);
//! cpu.step(&mut machine); // The reset sequence.
//! cpu.step(&mut machine); // LDA #$42.
//! assert_eq!((cpu.a, cpu.pc, cpu.s, cpu.cycles()), (0x42, 0x8002, 0xFD, 9));
//! ```
#![forbid(unsafe_code)]

mod alu;
mod cmos;
mod execute;
mod state;
mod wait;

pub use wait::Wait;

/// What the processor is connected to.
pub trait Bus {
    /// One read cycle.
    fn read(&mut self, address: u16) -> u8;
    /// One write cycle.
    fn write(&mut self, address: u16, value: u8);
    /// Whether `/NMI` is held low (active) in the cycle that just ended. The processor finds the
    /// edge itself.
    fn nmi(&mut self) -> bool {
        false
    }
    /// Whether `/IRQ` is held low (active) in the cycle that just ended.
    fn irq(&mut self) -> bool {
        false
    }
    /// The bytes at `address` and the two after it, when every read of them until the next write
    /// to $4020 or above gives them and changes nothing: the processor then reads them with
    /// [`Bus::read_known`] in the instruction that starts at `address`. `None`, the default: they
    /// are read as any other.
    fn program(&mut self, _address: u16) -> Option<[u8; 3]> {
        None
    }
    /// A read cycle of `address`, whose value [`Bus::program`] gave: the same as [`Bus::read`],
    /// which the default does.
    fn read_known(&mut self, address: u16, _value: u8) -> u8 {
        self.read(address)
    }
}

/// The bus a reference points to: with `dyn-bus`, the CPU runs on `&mut dyn Bus`, so
/// its code is built once rather than once for each bus.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read(&mut self, address: u16) -> u8 {
        (**self).read(address)
    }

    #[inline(always)]
    fn write(&mut self, address: u16, value: u8) {
        (**self).write(address, value)
    }

    #[inline(always)]
    fn nmi(&mut self) -> bool {
        (**self).nmi()
    }

    #[inline(always)]
    fn irq(&mut self) -> bool {
        (**self).irq()
    }

    #[inline(always)]
    fn program(&mut self, address: u16) -> Option<[u8; 3]> {
        (**self).program(address)
    }

    #[inline(always)]
    fn read_known(&mut self, address: u16, value: u8) -> u8 {
        (**self).read_known(address, value)
    }
}

/// The bus for one instruction, with the bytes that [`Bus::program`] gave at its start: reads of
/// them in the instruction are [`Bus::read_known`]. Only writes below $4020 can come before such a
/// read in an instruction (the pushes of `JSR` and `BRK`); the operands are fetched before any
/// write.
struct Known<'a, B: Bus> {
    bus: &'a mut B,
    start: u16,
    bytes: Option<[u8; 3]>,
}

impl<B: Bus> Bus for Known<'_, B> {
    #[inline(always)]
    fn read(&mut self, address: u16) -> u8 {
        let at = address.wrapping_sub(self.start);
        match self.bytes {
            Some(bytes) if at < 3 => self.bus.read_known(address, bytes[usize::from(at)]),
            _ => self.bus.read(address),
        }
    }
    #[inline(always)]
    fn write(&mut self, address: u16, value: u8) {
        self.bus.write(address, value);
    }
    #[inline(always)]
    fn nmi(&mut self) -> bool {
        self.bus.nmi()
    }
    #[inline(always)]
    fn irq(&mut self) -> bool {
        self.bus.irq()
    }
}

/// Which 6502 it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variant {
    /// The NMOS 6502 with its decimal mode.
    Nmos,
    /// Ricoh's 2A03 and 2A07: the NMOS 6502 without decimal mode.
    #[default]
    Ricoh2A03,
    /// The CMOS 65SC02 (GTE/WDC G65SC02, as in Atari Lynx's Mikey): adds CMOS instructions
    /// (`BRA`, `PHX`/`PLX`, `PHY`/`PLY`, `STZ`, `TRB`/`TSB`, `INC A`/`DEC A`, `(zp)` indirect,
    /// `JMP (abs,X)`, `BIT #imm`/`zp,X`/`abs,X`), fixes `JMP (abs)` page-crossing and CMOS
    /// decimal mode flags, clears `D` on reset/interrupt/BRK, and treats undefined opcodes as
    /// NOPs without Rockwell bit operations or WDC `WAI`/`STP`.
    Cmos65sc02,
}

/// The bits of [`Cpu::p`], the flags (wiki, "Status flags").
pub mod flag {
    /// Carry.
    pub const C: u8 = 0x01;
    /// Zero.
    pub const Z: u8 = 0x02;
    /// Interrupt disable: `/IRQ` is not taken while it is set.
    pub const I: u8 = 0x04;
    /// Decimal mode. The 2A03 keeps it, but its `ADC` and `SBC` ignore it.
    pub const D: u8 = 0x08;
    /// The B flag: not a register, only bit 4 of what `PHP` and `BRK` push. It is 0 in
    /// [`Cpu::p`](crate::Cpu::p).
    pub const B: u8 = 0x10;
    /// Bit 5: no register either; it is pushed as 1, and is 1 in [`Cpu::p`](crate::Cpu::p).
    pub const U: u8 = 0x20;
    /// Signed overflow.
    pub const V: u8 = 0x40;
    /// Negative: bit 7 of a result.
    pub const N: u8 = 0x80;
}

/// The address of the stack's page (64doc, "6502 Registers": S is an offset in $0100 to $01FF).
const STACK: u16 = 0x0100;
/// The vectors (wiki, "CPU interrupts", "Interrupt hijacking").
const NMI_VECTOR: u16 = 0xFFFA;
const RESET_VECTOR: u16 = 0xFFFC;
const IRQ_VECTOR: u16 = 0xFFFE;

/// A 6502: its registers and all of its inner state, as plain data.
///
/// The registers are public for tests, debuggers and machines that start a program without its
/// reset vector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// The accumulator.
    pub a: u8,
    /// Index register X.
    pub x: u8,
    /// Index register Y.
    pub y: u8,
    /// The stack pointer, an offset in page 1.
    pub s: u8,
    /// The flags ([`flag`]). Bit 5 ([`flag::U`]) is kept at 1 and bit 4 ([`flag::B`]) at 0, as
    /// neither is a register (wiki, "Status flags").
    pub p: u8,
    /// The program counter.
    pub pc: u16,
    /// Which 6502 this is.
    pub(crate) variant: Variant,
    /// Bus cycles since power on.
    pub(crate) cycles: u64,
    /// The level of `/NMI` in the last cycle (true: low), which the edge detector compares with.
    pub(crate) nmi_line: bool,
    /// The edge detector's output: an edge on `/NMI` was seen and is not handled yet.
    pub(crate) nmi_edge: bool,
    /// The level detector's output: `/IRQ` was low in the last cycle.
    pub(crate) irq_line: bool,
    /// [`Cpu::nmi_edge`] as it was before the last cycle: what a poll in that cycle sees.
    pub(crate) poll_nmi: bool,
    /// [`Cpu::irq_line`] as it was before the last cycle.
    pub(crate) poll_irq: bool,
    /// The last poll found an interrupt: the next step runs the interrupt sequence.
    pub(crate) interrupt: bool,
    /// The next step runs the reset sequence.
    pub(crate) resetting: bool,
    /// A JAM opcode stopped the processor.
    pub(crate) jammed: bool,
    /// Loops [`Cpu::pass_wait`] found not to wait.
    pub(crate) not_waits: wait::NotWaits,
}

impl Cpu {
    /// A processor at power on (wiki, "CPU power up state"): A, X and Y are 0, S is $00, and of
    /// the flags only I is set. The first [`Cpu::step`] runs the reset sequence, which leaves S
    /// at $FD and PC at the reset vector. PC before it is $0000 (guess: the page says only that
    /// it is then loaded from $FFFC).
    #[must_use]
    pub fn new(variant: Variant) -> Self {
        Self {
            a: 0,
            x: 0,
            y: 0,
            s: 0,
            p: flag::U | flag::I,
            pc: 0,
            variant,
            cycles: 0,
            nmi_line: false,
            nmi_edge: false,
            irq_line: false,
            poll_nmi: false,
            poll_irq: false,
            interrupt: false,
            resetting: true,
            jammed: false,
            not_waits: wait::NotWaits::NONE,
        }
    }

    /// Which 6502 this is.
    #[must_use]
    pub fn variant(&self) -> Variant {
        self.variant
    }

    /// Whether this variant is a CMOS 65SC02.
    #[inline(always)]
    pub(crate) fn is_cmos(&self) -> bool {
        self.variant == Variant::Cmos65sc02
    }

    /// The reset button: the next [`Cpu::step`] runs the reset sequence, which also ends a jam.
    /// A, X, Y and the flags other than I are kept (wiki, "CPU power up state").
    pub fn reset(&mut self) {
        self.resetting = true;
    }

    /// Bus cycles since power on.
    #[must_use]
    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Whether a JAM opcode stopped the processor. Only a reset starts it again (wiki, "CPU
    /// unofficial opcodes": they "halt the CPU until reset"). While it is jammed, each
    /// [`Cpu::step`] is one read of $FFFF, which is what the bus shows in every cycle after the
    /// first five of a JAM in SingleStepTests' `nes6502` set (guess: the set shows 11 cycles,
    /// and the documents say nothing of the bus).
    #[must_use]
    pub fn halted(&self) -> bool {
        self.jammed
    }

    /// Runs one instruction, or one interrupt or reset sequence, cycle by cycle. While the
    /// processor is jammed, it runs one cycle ([`Cpu::halted`]).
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
        if self.resetting {
            self.run_reset(bus);
        } else if self.jammed {
            let _ = self.read(bus, 0xFFFF);
        } else if self.interrupt {
            // Cycles 1 and 2 of an interrupt read the opcode at PC twice and drop it; PC does not
            // move (wiki, "CPU interrupts", "IRQ and NMI tick-by-tick execution").
            let _ = self.read(bus, self.pc);
            let _ = self.read(bus, self.pc);
            self.run_interrupt(bus, false);
        } else {
            let start = self.pc;
            let bytes = bus.program(start);
            self.execute(&mut Known { bus, start, bytes });
        }
    }

    /// One read cycle, with the interrupt inputs sampled after it.
    #[inline(always)]
    pub(crate) fn read(&mut self, bus: &mut impl Bus, address: u16) -> u8 {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        let value = bus.read(address);
        self.sample(bus);
        value
    }

    /// One write cycle, with the interrupt inputs sampled after it.
    #[inline(always)]
    pub(crate) fn write(&mut self, bus: &mut impl Bus, address: u16, value: u8) {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        bus.write(address, value);
        self.sample(bus);
    }

    /// The end of a cycle (wiki, "CPU interrupts", "Detailed interrupt behavior"): the edge
    /// detector sees `/NMI` go from high in one cycle to low in the next, and keeps its output
    /// until the NMI is handled. The level detector's output is `/IRQ`'s level, for the next
    /// cycle only.
    #[inline(always)]
    fn sample(&mut self, bus: &mut impl Bus) {
        self.cycles = self.cycles.wrapping_add(1);
        let nmi = bus.nmi();
        if nmi && !self.nmi_line {
            self.nmi_edge = true;
        }
        self.nmi_line = nmi;
        self.irq_line = bus.irq();
    }

    /// The poll in an instruction's last cycle (wiki, "CPU interrupts"): it sees the detectors'
    /// outputs, which hold the lines as they were at the end of the cycle before. `p` holds the
    /// I flag that it uses: the one before the instruction for `CLI`, `SEI` and `PLP`, which
    /// change it after the poll, and the new one for `RTI` and all others.
    #[inline(always)]
    pub(crate) fn poll(&mut self, p: u8) {
        self.interrupt = self.poll_nmi || (self.poll_irq && p & flag::I == 0);
    }

    /// Cycles 3 to 7 of `BRK`, an IRQ and an NMI (wiki, "CPU interrupts", "Interrupt
    /// hijacking"): PC and P are pushed, P with B set only for `BRK`. After the push of PCL, the
    /// NMI vector is taken if the edge detector has an NMI, whatever started the sequence, and
    /// that NMI is then handled; otherwise the IRQ vector. I is set with the read of the vector's
    /// first byte. The sequence does not poll, so one instruction of the handler runs before
    /// another interrupt. `BRK` is the same sequence, so it does not poll either (guess: the page
    /// says it of the interrupt sequences).
    pub(crate) fn run_interrupt(&mut self, bus: &mut impl Bus, brk: bool) {
        let [low, high] = self.pc.to_le_bytes();
        self.push(bus, high);
        self.push(bus, low);
        let vector = if self.nmi_edge {
            self.nmi_edge = false;
            NMI_VECTOR
        } else {
            IRQ_VECTOR
        };
        let pushed = self.p | flag::U | if brk { flag::B } else { 0 };
        self.push(bus, pushed);
        let low = self.read(bus, vector);
        self.p |= flag::I;
        if self.is_cmos() {
            // WDC/GTE 65SC02 datasheet: interrupts and BRK clear the D flag after pushing P.
            self.p &= !flag::D;
        }
        let high = self.read(bus, vector + 1);
        self.pc = u16::from_le_bytes([low, high]);
        self.interrupt = false;
    }

    /// The reset sequence, 7 cycles (wiki, "CPU interrupts" and "CPU power up state"): the
    /// interrupt sequence with its three writes turned into reads of the stack, so that S goes
    /// down by 3 and memory is kept. I is set and PC is loaded from $FFFC. It ends a jam, and an
    /// interrupt that was found or an NMI edge that was not handled is dropped (guess: the pages
    /// do not say).
    fn run_reset(&mut self, bus: &mut impl Bus) {
        let _ = self.read(bus, self.pc);
        let _ = self.read(bus, self.pc);
        for _ in 0..3 {
            let _ = self.read(bus, STACK | u16::from(self.s));
            self.s = self.s.wrapping_sub(1);
        }
        let low = self.read(bus, RESET_VECTOR);
        self.p |= flag::I;
        if self.is_cmos() {
            // WDC/GTE 65SC02 datasheet: reset clears the D flag.
            self.p &= !flag::D;
        }
        let high = self.read(bus, RESET_VECTOR + 1);
        self.pc = u16::from_le_bytes([low, high]);
        self.resetting = false;
        self.jammed = false;
        self.interrupt = false;
        self.nmi_edge = false;
    }

    /// One push: a write to $0100 + S, then S goes down.
    #[inline(always)]
    pub(crate) fn push(&mut self, bus: &mut impl Bus, value: u8) {
        self.write(bus, STACK | u16::from(self.s), value);
        self.s = self.s.wrapping_sub(1);
    }

    /// One pull: a read of $0100 + S. S must have been moved up before.
    #[inline(always)]
    pub(crate) fn stack_read(&mut self, bus: &mut impl Bus) -> u8 {
        self.read(bus, STACK | u16::from(self.s))
    }
}

#[cfg(test)]
mod known_tests {
    use super::*;

    /// RAM below $8000, and two banks of 32 KiB of ROM above, which a write to $8000 or above
    /// switches. Every access is logged; `/NMI` and `/IRQ` follow a pattern of the count of
    /// accesses, the same for both runs.
    struct Banked {
        ram: Vec<u8>,
        rom: Vec<u8>,
        bank: usize,
        log: Vec<(bool, u16, u8)>,
        /// It gives instructions' bytes ([`Bus::program`]).
        known: bool,
        known_reads: u32,
    }

    impl Banked {
        fn byte(&self, address: u16) -> u8 {
            if address < 0x8000 {
                self.ram[usize::from(address)]
            } else {
                self.rom[self.bank * 0x8000 + usize::from(address - 0x8000)]
            }
        }
    }

    impl Bus for Banked {
        fn read(&mut self, address: u16) -> u8 {
            let value = self.byte(address);
            self.log.push((false, address, value));
            value
        }
        fn write(&mut self, address: u16, value: u8) {
            self.log.push((true, address, value));
            if address < 0x8000 {
                self.ram[usize::from(address)] = value;
            } else {
                self.bank = usize::from(value & 1);
            }
        }
        fn nmi(&mut self) -> bool {
            self.log.len() % 9000 < 40
        }
        fn irq(&mut self) -> bool {
            self.log.len() % 5000 < 700
        }
        fn program(&mut self, address: u16) -> Option<[u8; 3]> {
            (self.known && (0x8000..=0xFFFD).contains(&address))
                .then(|| [0, 1, 2].map(|at| self.byte(address + at)))
        }
        fn read_known(&mut self, address: u16, value: u8) -> u8 {
            assert_eq!(value, self.byte(address), "a known byte at {address:04X} is not there");
            self.known_reads += 1;
            self.read(address)
        }
    }

    #[test]
    fn reading_an_instructions_known_bytes_does_what_reading_them_does() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        };
        let mut known_reads = 0;
        for run in 0..21 {
            let mut rom: Vec<u8> = (0..0x10000).map(|_| random()).collect();
            if run == 0 {
                // LDA $8003 and LDA $8002 at $8000, which read the byte after the instruction and
                // one of its own, NOP, and JMP $8000; the reset vector points there.
                rom[..10]
                    .copy_from_slice(&[0xAD, 0x03, 0x80, 0xEA, 0xAD, 0x06, 0x80, 0x4C, 0, 0x80]);
                rom[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
            }
            let ram: Vec<u8> = (0..0x8000).map(|_| random()).collect();
            let bus = |known| Banked {
                ram: ram.clone(),
                rom: rom.clone(),
                bank: 0,
                log: Vec::new(),
                known,
                known_reads: 0,
            };
            let (mut a, mut b) = (bus(true), bus(false));
            let (mut cpu_a, mut cpu_b) = (Cpu::new(Variant::Nmos), Cpu::new(Variant::Nmos));
            for step in 0..20_000 {
                cpu_a.step(&mut a);
                cpu_b.step(&mut b);
                assert_eq!(cpu_a, cpu_b, "step {step}");
                if cpu_a.halted() {
                    cpu_a.reset();
                    cpu_b.reset();
                }
            }
            assert!(a.log == b.log, "the accesses differ");
            known_reads += a.known_reads;
        }
        assert!(known_reads > 200_000, "{known_reads}");
    }
}
