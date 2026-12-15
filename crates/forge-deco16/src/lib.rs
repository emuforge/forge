//! Data East DECO16 encrypted 6502 CPU core.
//!
//! Clean-room MPL-2.0 implementation derived from public MOS Technology 6502 / Rockwell
//! 65C02 datasheets, Bruce Clark's public *Decimal Mode* specification, and public Data East
//! DECO16 / DECO 222 / DECO C10707 / DECO Cassette hardware documentation.
//!
//! # Architecture highlights
//!
//! - **Full NMOS 6502 instruction set**: all 151 official instructions across all 13
//!   addressing modes, cycle-accurate bus timing (including page-crossing penalties, NMOS
//!   `JMP (abs)` page-wrap behavior, and RMW dummy write-backs), full NMOS BCD decimal mode
//!   for `ADC` and `SBC`, hardware stack at `$0100..=$01FF`, falling-edge `/NMI`,
//!   level-sensitive `/IRQ`, `RESET`, and `BRK` (including NMI hijacking and `CLI`/`SEI`/`PLP`
//!   one-instruction IRQ delay).
//! - **Opcode vs. operand vs. data bus separation**: [`Bus::fetch_opcode`] models the 6502
//!   `SYNC` opcode fetch cycle separately from [`Bus::fetch_operand`] (code-stream immediate
//!   and address bytes) and [`Bus::read`] / [`Bus::write`] (data, stack, and vectors).
//! - **Configurable opcode decryption**: built-in [`DecryptorConfig`] schemes (identity, XOR,
//!   bit permutation + XOR, address-conditioned bit permutation, and presets for DECO 222 /
//!   BurgerTime, DECO C10707 / Liberate / DEC8, and Pocket Gal) plus the extensible
//!   [`OpcodeDecryptor`] trait ([`TableDecryptor`], [`BankedTableDecryptor`],
//!   [`BitPermutationDecryptor`], [`XorDecryptor`], [`FnDecryptor`]) for DECO Cassette and
//!   custom board tables.
//! - **DECO16 and Rockwell extensions**:
//!   - `VBL` (`$8F lo hi`) vertical-blank wait / special I/O transfer via [`Bus::vbl`] and
//!     [`Bus::vbl_ready`].
//!   - Auxiliary DECO16 I/O space via [`Bus::read_io`] and [`Bus::write_io`] (`$67` I/O write,
//!     `$87` I/O read) and extensible custom/trap hooks for `$0B`, `$2B`, `$3F`, `$4B`, `$67`,
//!     `$87`, `$BB`, and general illegal opcodes, including `$FFF0` / `$FFFA` trap vectoring.
//!   - All 32 Rockwell bit-manipulation instructions (`RMB0`..`RMB7`, `SMB0`..`SMB7`,
//!     `BBR0`..`BBR7`, `BBS0`..`BBS7`).
//! - **Savestates**: full [`forge_state::Stateful`] serialization for [`Cpu`] and [`Config`].
//!
//! # Example
//!
//! ```
//! use forge_deco16::{Bus, Config, Cpu, DecryptorConfig};
//!
//! struct SimpleBus {
//!     mem: [u8; 0x10000],
//! }
//!
//! impl Bus for SimpleBus {
//!     fn read(&mut self, addr: u16) -> u8 {
//!         self.mem[usize::from(addr)]
//!     }
//!     fn write(&mut self, addr: u16, value: u8) {
//!         self.mem[usize::from(addr)] = value;
//!     }
//! }
//!
//! let mut bus = SimpleBus { mem: [0; 0x10000] };
//! // Reset vector -> $8000
//! bus.mem[0xFFFC] = 0x00;
//! bus.mem[0xFFFD] = 0x80;
//! // Encrypt LDA #$42 opcode ($A9) with DECO 222 bit-5/bit-6 swap ($A9 -> $C9); operand stays $42.
//! bus.mem[0x8000] = 0xC9;
//! bus.mem[0x8001] = 0x42;
//!
//! let mut cpu = Cpu::with_config(Config::encrypted_6502(DecryptorConfig::deco222()));
//! assert_eq!(cpu.step(&mut bus), 7); // RESET sequence
//! assert_eq!(cpu.step(&mut bus), 2); // LDA #$42
//! assert_eq!(cpu.a, 0x42);
//! assert_eq!(cpu.pc, 0x8002);
//! ```
#![forbid(unsafe_code)]

mod alu;
pub mod decrypt;
mod execute;
mod state;
#[cfg(test)]
mod tests;

pub use decrypt::{
    BankedTableDecryptor, BitPermutationDecryptor, DecryptorConfig, FnDecryptor, IdentityDecryptor,
    OpcodeDecryptor, TableDecryptor, XorDecryptor, apply_bit_permutation, invert_bit_map,
    swap_pair_map,
};

/// Processor status register (`P`) flag bit masks.
pub mod flag {
    /// Carry (`0x01`).
    pub const C: u8 = 0x01;
    /// Zero (`0x02`).
    pub const Z: u8 = 0x02;
    /// Interrupt disable (`0x04`): masks `/IRQ` while set.
    pub const I: u8 = 0x04;
    /// Decimal mode (`0x08`): selects BCD arithmetic for `ADC` and `SBC`.
    pub const D: u8 = 0x08;
    /// Break flag (`0x10`): pushed as 1 by `PHP` and `BRK`, always 0 inside [`Cpu::p`](crate::Cpu::p).
    pub const B: u8 = 0x10;
    /// Unused bit 5 (`0x20`): always 1 in [`Cpu::p`](crate::Cpu::p) and when pushed.
    pub const U: u8 = 0x20;
    /// Signed overflow (`0x40`).
    pub const V: u8 = 0x40;
    /// Negative (`0x80`): copy of result bit 7.
    pub const N: u8 = 0x80;
}

/// Hardware and DECO16 trap vector addresses at the top of the 64 KiB address space.
pub mod vector {
    /// DECO16 custom/illegal-opcode trap vector (`$FFF0`).
    pub const TRAP: u16 = 0xFFF0;
    /// Non-Maskable Interrupt vector (`$FFFA`).
    pub const NMI: u16 = 0xFFFA;
    /// Hardware Reset vector (`$FFFC`).
    pub const RESET: u16 = 0xFFFC;
    /// Maskable Interrupt / `BRK` vector (`$FFFE`).
    pub const IRQ: u16 = 0xFFFE;
}

/// Hardware stack page base (`$0100..=$01FF`).
const STACK: u16 = 0x0100;

/// Preset CPU family variant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variant {
    /// Data East DECO16 custom 6502: full NMOS 6502 ISA, `VBL` (`$8F`), DECO16 custom I/O
    /// and trap opcodes (`$0B`, `$2B`, `$3F`, `$4B`, `$67`, `$87`, `$BB`), and `$FFF0` trap
    /// vector support.
    #[default]
    Deco16,
    /// Rockwell-extended 6502 / DECO16: full NMOS 6502 ISA plus all 32 Rockwell bit
    /// manipulation instructions (`RMB0`..`RMB7`, `SMB0`..`SMB7`, `BBR0`..`BBR7`,
    /// `BBS0`..`BBS7`).
    Deco16Rockwell,
    /// Encrypted NMOS 6502 (DECO 222, DECO C10707, DECO Cassette, BurgerTime, Liberate,
    /// DEC8, Pocket Gal) without DECO16 custom or Rockwell opcode extensions.
    Encrypted6502,
}

/// Default policy when an unimplemented or illegal opcode is executed and
/// [`Bus::illegal_opcode`] returns [`TrapAction::Default`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IllegalPolicy {
    /// Treat as a 1-byte, 2-cycle NOP (consumes 1 dummy cycle after opcode fetch).
    #[default]
    Nop,
    /// Push `PC` and `P` (with `B` clear), set `I`, and jump through [`Config::trap_vector`]
    /// (default [`vector::TRAP`] at `$FFF0`).
    TrapVector,
    /// Halt the CPU until [`Cpu::reset`] is called.
    Halt,
}

/// Complete configuration for a [`Cpu`] instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Base CPU variant.
    pub variant: Variant,
    /// Enables Rockwell `RMB0`..`RMB7`, `SMB0`..`SMB7`, `BBR0`..`BBR7`, and `BBS0`..`BBS7`.
    pub rockwell_bit_ops: bool,
    /// Enables the DECO16 `VBL` instruction at opcode `$8F` (takes precedence over `BBS0`
    /// when both are enabled).
    pub vbl_opcode: bool,
    /// Enables DECO16 custom I/O and trap opcodes (`$0B`, `$2B`, `$3F`, `$4B`, `$67`, `$87`,
    /// `$BB`), taking precedence over overlapping Rockwell slots when enabled.
    pub deco16_custom_ops: bool,
    /// Vector address used by [`IllegalPolicy::TrapVector`] (defaults to [`vector::TRAP`]).
    pub trap_vector: u16,
    /// Default action for unimplemented/illegal opcodes when [`Bus::illegal_opcode`] returns
    /// [`TrapAction::Default`].
    pub illegal_policy: IllegalPolicy,
    /// Opcode decryptor applied automatically on every [`Cpu::step`] opcode fetch.
    pub decryptor: DecryptorConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self::deco16()
    }
}

impl Config {
    /// Standard Data East DECO16 configuration (`VBL` at `$8F`, DECO16 custom ops enabled,
    /// identity decryptor).
    #[must_use]
    pub const fn deco16() -> Self {
        Self {
            variant: Variant::Deco16,
            rockwell_bit_ops: false,
            vbl_opcode: true,
            deco16_custom_ops: true,
            trap_vector: vector::TRAP,
            illegal_policy: IllegalPolicy::Nop,
            decryptor: DecryptorConfig::Identity,
        }
    }

    /// DECO16 configuration with all 32 Rockwell bit-manipulation instructions (`RMB0..7`,
    /// `SMB0..7`, `BBR0..7`, `BBS0..7`) active and no conflicting custom overrides.
    #[must_use]
    pub const fn deco16_rockwell() -> Self {
        Self {
            variant: Variant::Deco16Rockwell,
            rockwell_bit_ops: true,
            vbl_opcode: false,
            deco16_custom_ops: false,
            trap_vector: vector::TRAP,
            illegal_policy: IllegalPolicy::Nop,
            decryptor: DecryptorConfig::Identity,
        }
    }

    /// Encrypted NMOS 6502 configuration (DECO 222, DECO C10707, DECO Cassette, BurgerTime,
    /// Liberate, DEC8, Pocket Gal) using the supplied `decryptor`.
    #[must_use]
    pub const fn encrypted_6502(decryptor: DecryptorConfig) -> Self {
        Self {
            variant: Variant::Encrypted6502,
            rockwell_bit_ops: false,
            vbl_opcode: false,
            deco16_custom_ops: false,
            trap_vector: vector::TRAP,
            illegal_policy: IllegalPolicy::Nop,
            decryptor,
        }
    }

    /// Returns a copy of this configuration with `decryptor` set.
    #[must_use]
    pub const fn with_decryptor(mut self, decryptor: DecryptorConfig) -> Self {
        self.decryptor = decryptor;
        self
    }

    /// Returns a copy of this configuration with `illegal_policy` set.
    #[must_use]
    pub const fn with_illegal_policy(mut self, illegal_policy: IllegalPolicy) -> Self {
        self.illegal_policy = illegal_policy;
        self
    }

    /// Returns a copy of this configuration with `trap_vector` set.
    #[must_use]
    pub const fn with_trap_vector(mut self, trap_vector: u16) -> Self {
        self.trap_vector = trap_vector;
        self
    }

    /// Returns a copy of this configuration with Rockwell bit ops enabled or disabled.
    #[must_use]
    pub const fn with_rockwell_bit_ops(mut self, enabled: bool) -> Self {
        self.rockwell_bit_ops = enabled;
        self
    }

    /// Returns a copy of this configuration with `VBL` at `$8F` enabled or disabled.
    #[must_use]
    pub const fn with_vbl_opcode(mut self, enabled: bool) -> Self {
        self.vbl_opcode = enabled;
        self
    }

    /// Returns a copy of this configuration with DECO16 custom opcodes enabled or disabled.
    #[must_use]
    pub const fn with_deco16_custom_ops(mut self, enabled: bool) -> Self {
        self.deco16_custom_ops = enabled;
        self
    }
}

/// Architectural register snapshot passed to [`Bus::deco_custom_op`] and
/// [`Bus::illegal_opcode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrapInfo {
    /// Decrypted opcode byte that triggered the hook.
    pub opcode: u8,
    /// Address from which `opcode` was fetched.
    pub pc: u16,
    /// Accumulator `A`.
    pub a: u8,
    /// Index register `X`.
    pub x: u8,
    /// Index register `Y`.
    pub y: u8,
    /// Stack pointer `S`.
    pub s: u8,
    /// Processor status register `P`.
    pub p: u8,
}

/// Action returned by [`Bus::deco_custom_op`] for DECO16 custom opcodes (`$0B`, `$2B`, `$3F`,
/// `$4B`, `$67`, `$87`, `$BB`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CustomOpAction {
    /// Run the built-in default behavior (`$67` writes `A` to I/O port `imm8`, `$87` reads
    /// I/O port `imm8` into `A`, others delegate to [`Bus::illegal_opcode`]).
    #[default]
    Default,
    /// Mark the custom opcode as handled.
    Complete {
        /// Optional value to load into `A` (updates `N` and `Z` flags when `Some`).
        set_a: Option<u8>,
        /// Number of operand bytes after the opcode to fetch via [`Bus::fetch_operand`].
        extra_bytes: u8,
        /// Number of additional internal cycles to execute via [`Bus::idle`].
        extra_cycles: u8,
    },
    /// Trap through the specified 16-bit vector address (for example [`vector::TRAP`] at
    /// `$FFF0` or [`vector::NMI`] at `$FFFA`).
    Vector(u16),
    /// Delegate directly to [`Bus::illegal_opcode`].
    Illegal,
}

/// Action returned by [`Bus::illegal_opcode`] when an unimplemented opcode is encountered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrapAction {
    /// Fall back to [`Config::illegal_policy`].
    #[default]
    Default,
    /// Treat as a 1-byte NOP lasting `cycles` total cycles (clamped to at least 2).
    Nop {
        /// Total instruction cycles including the opcode fetch cycle.
        cycles: u8,
    },
    /// Treat as a handled custom instruction consuming `extra_bytes` operand fetches and
    /// `extra_cycles` internal cycles.
    Handled {
        /// Number of operand bytes after the opcode to fetch via [`Bus::fetch_operand`].
        extra_bytes: u8,
        /// Number of additional internal cycles after operand fetches.
        extra_cycles: u8,
    },
    /// Push `PC` and `P` (with `B` clear), set `I`, and vector to the given 16-bit address
    /// (for example [`vector::TRAP`] at `$FFF0` or [`vector::NMI`] at `$FFFA`).
    Vector(u16),
    /// Halt the CPU until [`Cpu::reset`] is called.
    Halt,
}

/// Memory, I/O, interrupt, and trap interface between the DECO16 CPU and a host arcade board.
pub trait Bus {
    /// Reads one byte from data, stack, or vector address `addr` (1 bus cycle, `SYNC = 0`).
    fn read(&mut self, addr: u16) -> u8;

    /// Writes `value` to data or stack address `addr` (1 bus cycle, `SYNC = 0`).
    fn write(&mut self, addr: u16, value: u8);

    /// Fetches an instruction opcode byte at `addr` (1 bus cycle, `SYNC = 1`).
    ///
    /// Defaults to [`Bus::read`]. Boards with stateful or ROM-banked opcode scramblers
    /// (such as DECO Cassette) can decrypt here, or supply an [`OpcodeDecryptor`] /
    /// [`DecryptorConfig`].
    #[inline]
    fn fetch_opcode(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }

    /// Fetches an instruction operand or immediate byte at `addr` (1 bus cycle, `SYNC = 0`).
    ///
    /// Defaults to [`Bus::read`]. Separating operand fetches from opcode fetches preserves
    /// the real 6502 `SYNC` boundary so only M1 opcode cycles are decrypted.
    #[inline]
    fn fetch_operand(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }

    /// Reads one byte from the DECO16 auxiliary I/O space at `addr` (1 cycle).
    ///
    /// Used by DECO16 I/O instructions (such as `$87`). Defaults to `0xFF`.
    #[inline]
    fn read_io(&mut self, _addr: u16) -> u8 {
        0xFF
    }

    /// Writes `value` to the DECO16 auxiliary I/O space at `addr` (1 cycle).
    ///
    /// Used by DECO16 I/O instructions (such as `$67` and the default `VBL` `$8F` handler).
    /// Defaults to a no-op.
    #[inline]
    fn write_io(&mut self, _addr: u16, _value: u8) {}

    /// Executes the DECO16 `VBL` instruction (`$8F lo hi`) with 16-bit operand `addr` and
    /// current accumulator `a`.
    ///
    /// Return `true` to put the CPU into the VBL-wait state until [`Bus::vbl_ready`] returns
    /// `true` (or an interrupt/reset occurs), or `false` if the special I/O transfer finished
    /// immediately.
    ///
    /// Defaults to calling `self.write_io(addr, 0)` and returning `false`.
    #[inline]
    fn vbl(&mut self, addr: u16, _a: u8) -> bool {
        self.write_io(addr, 0);
        false
    }

    /// Polled while the CPU is waiting after a blocking `VBL` instruction. Returning `true`
    /// releases the CPU to resume normal execution. Defaults to `true`.
    #[inline]
    fn vbl_ready(&mut self) -> bool {
        true
    }

    /// Hook for DECO16 custom opcodes (`$0B`, `$2B`, `$3F`, `$4B`, `$67`, `$87`, `$BB`) when
    /// [`Config::deco16_custom_ops`] is enabled.
    ///
    /// Defaults to [`CustomOpAction::Default`].
    #[inline]
    fn deco_custom_op(&mut self, _info: TrapInfo) -> CustomOpAction {
        CustomOpAction::Default
    }

    /// Hook for unimplemented or illegal opcodes.
    ///
    /// Defaults to [`TrapAction::Default`].
    #[inline]
    fn illegal_opcode(&mut self, _info: TrapInfo) -> TrapAction {
        TrapAction::Default
    }

    /// Returns `true` while `/NMI` is asserted (active low on hardware).
    ///
    /// The CPU detects the falling (`false -> true`) edge internally on each cycle.
    #[inline]
    fn nmi(&mut self) -> bool {
        false
    }

    /// Returns `true` while `/IRQ` is asserted (active low on hardware).
    ///
    /// Level-triggered and masked when [`flag::I`] is set.
    #[inline]
    fn irq(&mut self) -> bool {
        false
    }

    /// Notification of an internal CPU cycle without a memory read or write (such as while
    /// waiting in `VBL`, halted, or during custom-opcode extra cycles). Defaults to a no-op.
    #[inline]
    fn idle(&mut self) {}
}

/// Data East DECO16 / encrypted NMOS 6502 CPU state.
///
/// Architectural registers are public for debuggers, test harnesses, and board setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// Accumulator `A`.
    pub a: u8,
    /// Index register `X`.
    pub x: u8,
    /// Index register `Y`.
    pub y: u8,
    /// Hardware stack pointer `S` (offset in `$0100..=$01FF`).
    pub s: u8,
    /// Processor status register `P` ([`flag`]). Bit 5 (`U`) is always 1 and bit 4 (`B`) is 0.
    pub p: u8,
    /// 16-bit program counter `PC`.
    pub pc: u16,
    /// CPU variant, extension switches, trap policy, and built-in decryptor configuration.
    pub(crate) config: Config,
    /// Total bus cycles executed since power-on.
    pub(crate) cycles: u64,
    /// Sampled `/NMI` line state from the previous cycle.
    pub(crate) nmi_line: bool,
    /// Latched `/NMI` falling edge awaiting service.
    pub(crate) nmi_edge: bool,
    /// Sampled `/IRQ` line state from the previous cycle.
    pub(crate) irq_line: bool,
    /// `nmi_edge` latched before the current cycle for penultimate-cycle polling.
    pub(crate) poll_nmi: bool,
    /// `irq_line` latched before the current cycle for penultimate-cycle polling.
    pub(crate) poll_irq: bool,
    /// Next step will execute the 7-cycle hardware interrupt sequence.
    pub(crate) interrupt: bool,
    /// Next step will execute the 7-cycle hardware reset sequence.
    pub(crate) resetting: bool,
    /// CPU is halted until [`Cpu::reset`] is called.
    pub(crate) halted: bool,
    /// CPU is stalled in a blocking DECO16 `VBL` wait until [`Bus::vbl_ready`] or an interrupt.
    pub(crate) waiting_vbl: bool,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// Creates a DECO16 CPU in its power-on state with [`Config::deco16`].
    ///
    /// The first call to [`Cpu::step`] executes the 7-cycle hardware reset sequence, loading
    /// `PC` from [`vector::RESET`] (`$FFFC..=$FFFD`) and decrementing `S` from `$00` to `$FD`.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_config(Config::deco16())
    }

    /// Creates a DECO16 CPU in its power-on state with a custom [`Config`].
    #[must_use]
    pub const fn with_config(config: Config) -> Self {
        Self {
            a: 0,
            x: 0,
            y: 0,
            s: 0,
            p: flag::U | flag::I,
            pc: 0,
            config,
            cycles: 0,
            nmi_line: false,
            nmi_edge: false,
            irq_line: false,
            poll_nmi: false,
            poll_irq: false,
            interrupt: false,
            resetting: true,
            halted: false,
            waiting_vbl: false,
        }
    }

    /// Returns the active [`Config`].
    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.config
    }

    /// Returns a mutable reference to the active [`Config`].
    pub const fn config_mut(&mut self) -> &mut Config {
        &mut self.config
    }

    /// Updates the built-in opcode decryptor configuration used by [`Cpu::step`].
    pub const fn set_decryptor(&mut self, decryptor: DecryptorConfig) {
        self.config.decryptor = decryptor;
    }

    /// Queues the 7-cycle hardware reset sequence for the next [`Cpu::step`], clearing any
    /// halt or VBL-wait state while preserving `A`, `X`, `Y`, and flags other than `I`.
    pub const fn reset(&mut self) {
        self.resetting = true;
    }

    /// Returns `true` if a hardware reset sequence is pending for the next step.
    #[must_use]
    pub const fn is_resetting(&self) -> bool {
        self.resetting
    }

    /// Returns `true` if the CPU is halted (for example after [`TrapAction::Halt`]).
    #[must_use]
    pub const fn halted(&self) -> bool {
        self.halted
    }

    /// Returns `true` if the CPU is currently waiting for VBlank after a blocking `VBL`
    /// instruction.
    #[must_use]
    pub const fn waiting_vbl(&self) -> bool {
        self.waiting_vbl
    }

    /// Latches a one-shot NMI request so the next [`Cpu::step`] services [`vector::NMI`]
    /// without requiring the board to hold [`Bus::nmi`] asserted across cycles.
    pub const fn trigger_nmi(&mut self) {
        self.nmi_edge = true;
        self.poll_nmi = true;
        self.interrupt = true;
    }

    /// Total bus cycles executed since power-on.
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Executes one instruction, interrupt sequence, reset sequence, or single wait/halt
    /// cycle using the CPU's configured [`Config::decryptor`], returning the exact number of
    /// bus cycles consumed.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        let decryptor = self.config.decryptor;
        self.step_with_decryptor(bus, &decryptor)
    }

    /// Executes one instruction (or interrupt, reset, or wait/halt cycle) using an explicit
    /// [`OpcodeDecryptor`] implementation instead of [`Config::decryptor`], returning the
    /// exact number of bus cycles consumed.
    pub fn step_with_decryptor(
        &mut self,
        bus: &mut impl Bus,
        decryptor: &impl OpcodeDecryptor,
    ) -> u32 {
        let start = self.cycles;
        if self.resetting {
            self.run_reset(bus);
        } else if self.halted {
            let _ = self.read(bus, 0xFFFF);
        } else if self.interrupt {
            self.waiting_vbl = false;
            // Cycles 1 and 2 of an interrupt perform two dummy reads at PC without advancing PC.
            let _ = self.read(bus, self.pc);
            let _ = self.read(bus, self.pc);
            self.run_interrupt(bus, false);
        } else if self.waiting_vbl {
            if bus.vbl_ready() {
                self.waiting_vbl = false;
                self.execute(bus, decryptor);
            } else {
                self.idle_cycle(bus);
                self.poll(self.p);
            }
        } else {
            self.execute(bus, decryptor);
        }
        (self.cycles - start) as u32
    }

    /// Fetches an opcode at `self.pc` via [`Bus::fetch_opcode`], applies `decryptor`, and
    /// increments `self.pc` (1 cycle).
    #[inline(always)]
    pub(crate) fn fetch_opcode(
        &mut self,
        bus: &mut impl Bus,
        decryptor: &impl OpcodeDecryptor,
    ) -> u8 {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        let addr = self.pc;
        let raw = bus.fetch_opcode(addr);
        self.pc = self.pc.wrapping_add(1);
        self.sample(bus);
        decryptor.decrypt(addr, raw)
    }

    /// Fetches an operand byte at `self.pc` via [`Bus::fetch_operand`] and increments
    /// `self.pc` (1 cycle).
    #[inline(always)]
    pub(crate) fn fetch_operand(&mut self, bus: &mut impl Bus) -> u8 {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        let value = bus.fetch_operand(self.pc);
        self.pc = self.pc.wrapping_add(1);
        self.sample(bus);
        value
    }

    /// Dummy operand read at `self.pc` without advancing `self.pc` (1 cycle).
    #[inline(always)]
    pub(crate) fn dummy_operand(&mut self, bus: &mut impl Bus) -> u8 {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        let value = bus.fetch_operand(self.pc);
        self.sample(bus);
        value
    }

    /// One data/stack/vector read cycle via [`Bus::read`].
    #[inline(always)]
    pub(crate) fn read(&mut self, bus: &mut impl Bus, addr: u16) -> u8 {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        let value = bus.read(addr);
        self.sample(bus);
        value
    }

    /// One data/stack write cycle via [`Bus::write`].
    #[inline(always)]
    pub(crate) fn write(&mut self, bus: &mut impl Bus, addr: u16, value: u8) {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        bus.write(addr, value);
        self.sample(bus);
    }

    /// One DECO16 auxiliary I/O read cycle via [`Bus::read_io`].
    #[inline(always)]
    pub(crate) fn read_io(&mut self, bus: &mut impl Bus, addr: u16) -> u8 {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        let value = bus.read_io(addr);
        self.sample(bus);
        value
    }

    /// One DECO16 auxiliary I/O write cycle via [`Bus::write_io`].
    #[inline(always)]
    pub(crate) fn write_io(&mut self, bus: &mut impl Bus, addr: u16, value: u8) {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        bus.write_io(addr, value);
        self.sample(bus);
    }

    /// Executes the I/O cycle of DECO16 `VBL` via [`Bus::vbl`].
    #[inline(always)]
    pub(crate) fn run_vbl_cycle(&mut self, bus: &mut impl Bus, addr: u16) -> bool {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        let wait = bus.vbl(addr, self.a);
        self.sample(bus);
        wait
    }

    /// One internal CPU idle cycle via [`Bus::idle`].
    #[inline(always)]
    pub(crate) fn idle_cycle(&mut self, bus: &mut impl Bus) {
        self.poll_nmi = self.nmi_edge;
        self.poll_irq = self.irq_line;
        bus.idle();
        self.sample(bus);
    }

    /// Advances the cycle counter and samples `/NMI` and `/IRQ`.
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

    /// Polls latched interrupt detectors at the end of an instruction using `p` for the `I` flag.
    #[inline(always)]
    pub(crate) fn poll(&mut self, p: u8) {
        self.interrupt = self.poll_nmi || (self.poll_irq && (p & flag::I == 0));
    }

    /// Executes cycles 3..=7 of `BRK`, `/IRQ`, or `/NMI`, including NMI hijacking.
    pub(crate) fn run_interrupt(&mut self, bus: &mut impl Bus, brk: bool) {
        let [lo, hi] = self.pc.to_le_bytes();
        self.push(bus, hi);
        self.push(bus, lo);
        let vec = if self.nmi_edge {
            self.nmi_edge = false;
            vector::NMI
        } else {
            vector::IRQ
        };
        let pushed = self.p | flag::U | if brk { flag::B } else { 0 };
        self.push(bus, pushed);
        let vec_lo = self.read(bus, vec);
        self.p |= flag::I;
        let vec_hi = self.read(bus, vec.wrapping_add(1));
        self.pc = u16::from_le_bytes([vec_lo, vec_hi]);
        self.interrupt = false;
    }

    /// Executes a custom/illegal-opcode trap vector sequence (6 cycles after opcode fetch,
    /// 7 cycles total), pushing `PC` and `P` (with `B` clear) and jumping through `vec`.
    pub(crate) fn run_trap_vector(&mut self, bus: &mut impl Bus, vec: u16) {
        let _ = self.dummy_operand(bus);
        let [lo, hi] = self.pc.to_le_bytes();
        self.push(bus, hi);
        self.push(bus, lo);
        self.push(bus, (self.p & !flag::B) | flag::U);
        let vec_lo = self.read(bus, vec);
        self.p |= flag::I;
        let vec_hi = self.read(bus, vec.wrapping_add(1));
        self.pc = u16::from_le_bytes([vec_lo, vec_hi]);
        self.interrupt = false;
    }

    /// Executes the 7-cycle hardware reset sequence.
    fn run_reset(&mut self, bus: &mut impl Bus) {
        let _ = self.read(bus, self.pc);
        let _ = self.read(bus, self.pc);
        for _ in 0..3 {
            let _ = self.read(bus, STACK | u16::from(self.s));
            self.s = self.s.wrapping_sub(1);
        }
        let lo = self.read(bus, vector::RESET);
        self.p |= flag::I;
        let hi = self.read(bus, vector::RESET.wrapping_add(1));
        self.pc = u16::from_le_bytes([lo, hi]);
        self.resetting = false;
        self.halted = false;
        self.waiting_vbl = false;
        self.interrupt = false;
        self.nmi_edge = false;
    }

    /// Pushes `value` onto `$0100 | S` and decrements `S`.
    #[inline(always)]
    pub(crate) fn push(&mut self, bus: &mut impl Bus, value: u8) {
        self.write(bus, STACK | u16::from(self.s), value);
        self.s = self.s.wrapping_sub(1);
    }

    /// Reads the byte currently addressed by `$0100 | S`.
    #[inline(always)]
    pub(crate) fn stack_read(&mut self, bus: &mut impl Bus) -> u8 {
        self.read(bus, STACK | u16::from(self.s))
    }
}
