//! Motorola HMOS M6805 / MC68705P3 / MC68705R3 / MC68705U3 8-bit single-chip microcontroller
//! family, written from scratch from public Motorola technical manuals under MPL-2.0.
//!
//! **What it rests on** is listed in the crate's `README.md`. Comments cite the *Motorola M6805
//! HMOS / M146805 CMOS Family Microcomputer / Microprocessor User's Manual* (M6805UM) and the
//! MC6805P2 / MC68705P3 / MC68705R3 / MC68705U3 datasheets.
//!
//! # The contract with a machine
//!
//! - **Time** is counted in internal machine cycles (E-clock / `f_op` cycles) since power on:
//!   [`Cpu::cycles`]. The CPU only ever moves time forward.
//! - **Every bus access names its cycle** (`at`). Within a single instruction, `at` never goes
//!   backward, so a machine can catch its other chips up lazily.
//! - **Internal I/O and RAM** (`$0000..=$007F`) live inside [`Cpu`]: Ports A-C (and input-only
//!   Port D on R3/U3), Data Direction Registers (`DDRA`-`DDRC`), Timer Data & Control Registers
//!   (`TDR`/`TCR` with 7-bit prescaler), `MISC` (`INT2` on R3/U3), `PCR` (EPROM control on
//!   68705), `ACR`/`ARR` (A/D converter on R3), and 64 or 112 bytes of internal RAM.
//! - **External memory / EPROM** (`$0080..=addr_mask`) is provided by [`Bus::read`] /
//!   [`Bus::fetch`] / [`Bus::write`].
//! - **I/O pins and interrupts:** the host provides pin inputs via [`Bus::read_port`], observes
//!   output transitions via [`Bus::write_port`], drives `/INT` via [`Bus::irq`] (or
//!   [`Cpu::set_irq`]), and drives external `TIMER` pin levels/edges via [`Bus::timer_pin`] /
//!   [`Bus::timer_edges`] (or [`Cpu::pulse_timer`]).
//! - It allocates nothing, has no threads and no `unsafe`, and its state is plain data
//!   ([`forge_state::Stateful`]).
//!
//! ```
//! use forge_m6805::{Bus, Cpu, Model};
//!
//! struct Machine {
//!     rom: [u8; 0x0800],
//! }
//!
//! impl Bus for Machine {
//!     fn read(&mut self, address: u16, _at: u64) -> u8 {
//!         self.rom[usize::from(address)]
//!     }
//! }
//!
//! let mut machine = Machine { rom: [0x9D; 0x0800] }; // NOP fill
//! // Reset vector -> $0100
//! machine.rom[0x07FE] = 0x01;
//! machine.rom[0x07FF] = 0x00;
//! // $0100: LDA #$42 ; STA $40 ; BRA -2
//! machine.rom[0x0100..0x0106].copy_from_slice(&[0xA6, 0x42, 0xB7, 0x40, 0x20, 0xFE]);
//!
//! let mut cpu = Cpu::new(Model::Mc68705P3);
//! cpu.reset(&mut machine);
//! cpu.run(&mut machine, 11);
//! assert_eq!(cpu.a, 0x42);
//! assert_eq!(cpu.read_ram(0x40), 0x42);
//! ```
#![forbid(unsafe_code)]

mod alu;
mod execute;
mod state;

/// Condition code register (`CC`) bit masks (`111H_INZC`).
///
/// Bits 7..5 are permanently `1` (`0xE0`) on HMOS M6805 devices.
pub mod cc {
    /// Carry / borrow (bit 0).
    pub const C: u8 = 0x01;
    /// Zero (bit 1).
    pub const Z: u8 = 0x02;
    /// Negative (bit 2).
    pub const N: u8 = 0x04;
    /// Interrupt mask (bit 3): `1` masks external `INT` and `TIMER` interrupts.
    pub const I: u8 = 0x08;
    /// Half-carry from bit 3 to bit 4 (bit 4), affected only by `ADD`, `ADC`, and `RTI`.
    pub const H: u8 = 0x10;
    /// Permanently set upper bits (bits 7..5 = `111`).
    pub const FIXED: u8 = 0xE0;
}

/// Timer Control Register (`TCR`, `$0009`) bit masks.
pub mod tcr {
    /// Prescaler divide ratio mask (bits 2..0: divide by `2^0`..=`2^7`).
    pub const PS_MASK: u8 = 0x07;
    /// Prescaler clear (bit 3, write-only): writing `1` clears the 7-bit prescaler; always reads `0`.
    pub const PSC: u8 = 0x08;
    /// Timer External Enable (bit 4).
    pub const TIE: u8 = 0x10;
    /// External or Internal clock select (bit 5: `0` = internal, `1` = external `TIMER` pin).
    pub const TIN: u8 = 0x20;
    /// Timer Interrupt Mask (bit 6: `1` = masked, `0` = enabled).
    pub const TIM: u8 = 0x40;
    /// Timer Interrupt Request (bit 7: set on `TDR` `0x01 -> 0x00`; write `0` to clear).
    pub const TIR: u8 = 0x80;
}

/// Miscellaneous Register (`MISC`, `$000A` on MC68705R3 / MC68705U3) bit masks.
pub mod misc {
    /// External `INT2` interrupt mask (bit 6: `1` = masked, `0` = enabled).
    pub const INT2_MASK: u8 = 0x40;
    /// External `INT2` interrupt request flag (bit 7: write `0` to clear).
    pub const INT2_REQ: u8 = 0x80;
}

/// I/O port identifiers passed to [`Bus::read_port`] and [`Bus::write_port`].
pub mod port {
    /// Port A (`$0000`, 8-bit bidirectional).
    pub const A: u8 = 0;
    /// Port B (`$0001`, 8-bit bidirectional).
    pub const B: u8 = 1;
    /// Port C (`$0002`, 4-bit on P2/P3, 8-bit on R3/U3, bidirectional).
    pub const C: u8 = 2;
    /// Port D (`$0003`, 8-bit input-only on R3/U3).
    pub const D: u8 = 3;
}

/// What the MCU is connected to. Every method receives the machine cycle `at` of the access.
pub trait Bus {
    /// Fetches an instruction opcode or operand byte from external memory (`address >= 0x0080`).
    /// By default the same as [`Bus::read`].
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        self.read(address, at)
    }

    /// Reads a byte from external memory (`address >= 0x0080`, typically user ROM/EPROM and
    /// interrupt vectors).
    fn read(&mut self, address: u16, at: u64) -> u8;

    /// Writes a byte to external memory (`address >= 0x0080`). Defaults to a no-op.
    fn write(&mut self, address: u16, value: u8, at: u64) {
        let _ = (address, value, at);
    }

    /// Reads the external pin levels on an I/O port (`port::A`..=`port::D`).
    ///
    /// For bidirectional ports (A, B, C), pins configured as inputs (`ddr == 0`) read the bits
    /// returned here, while pins configured as outputs (`ddr == 1`) read back the internal output
    /// latch. Defaults to `0xFF` (pulled high).
    fn read_port(&mut self, port: u8, at: u64) -> u8 {
        let _ = (port, at);
        0xFF
    }

    /// Observes a write to a bidirectional port latch (`PORTA`-`PORTC`) or its Data Direction
    /// Register (`DDRA`-`DDRC`).
    ///
    /// `value` is the effective pin state driven by the MCU: `(latch & ddr) | !ddr`, where output
    /// pins drive the latch value and input pins float high via internal pull-ups. `ddr` is the
    /// current Data Direction Register (`1` = output, `0` = input).
    fn write_port(&mut self, port: u8, value: u8, ddr: u8, at: u64) {
        let _ = (port, value, ddr, at);
    }

    /// The external `/INT` pin at cycle `at`: `true` while asserted (low), `false` while high.
    ///
    /// Sampled both for external interrupt requests (when `CC.I == 0`) and by `BIL` / `BIH`.
    fn irq(&mut self, at: u64) -> bool {
        let _ = at;
        false
    }

    /// The external `TIMER` pin level at cycle `at`: `true` when high.
    ///
    /// Used in gated internal clock mode (`TIN = 0, TIE = 1`). Defaults to `true`.
    fn timer_pin(&mut self, at: u64) -> bool {
        let _ = at;
        true
    }

    /// Number of active falling edges on the external `TIMER` pin in `(from, to]`.
    ///
    /// Used in external event clock mode (`TIN = 1, TIE = 1`). Defaults to `0`.
    fn timer_edges(&mut self, from: u64, to: u64) -> u32 {
        let _ = (from, to);
        0
    }

    /// Analog-to-digital conversion result for `channel` (`0..=7`) on [`Model::Mc68705R3`] when
    /// reading `ARR` (`$000F`). Defaults to `0x00`.
    fn read_adc(&mut self, channel: u8, at: u64) -> u8 {
        let _ = (channel, at);
        0x00
    }
}

/// Which HMOS M6805 / MC68705 chip variant is emulated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Model {
    /// MC6805P2: 11-bit address bus (`$0000..=$07FF`), 64 bytes RAM (`$0040..=$007F`),
    /// 32-byte stack (`$0060..=$007F`), 4-bit Port C, no Port D.
    Mc6805P2 = 0,
    /// MC68705P3: 11-bit address bus (`$0000..=$07FF`), 112 bytes RAM (`$0010..=$007F`),
    /// 64-byte stack (`$0040..=$007F`), 4-bit Port C, no Port D, EPROM `PCR` (`$000B`).
    #[default]
    Mc68705P3 = 1,
    /// MC68705R3: 12-bit address bus (`$0000..=$0FFF`), 112 bytes RAM (`$0010..=$007F`),
    /// 64-byte stack (`$0040..=$007F`), 8-bit Port C, input-only Port D, `MISC` (`$000A`),
    /// EPROM `PCR` (`$000B`), and 8-bit A/D converter (`ACR`/`ARR` at `$000E..=$000F`).
    Mc68705R3 = 2,
    /// MC68705U3: 12-bit address bus (`$0000..=$0FFF`), 112 bytes RAM (`$0010..=$007F`),
    /// 64-byte stack (`$0040..=$007F`), 8-bit Port C, input-only Port D, `MISC` (`$000A`),
    /// and EPROM `PCR` (`$000B`).
    Mc68705U3 = 3,
}

impl Model {
    /// Converts a raw serialized discriminant back to a [`Model`].
    #[must_use]
    pub(crate) const fn from_u8(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Mc6805P2),
            1 => Some(Self::Mc68705P3),
            2 => Some(Self::Mc68705R3),
            3 => Some(Self::Mc68705U3),
            _ => None,
        }
    }

    /// Address bus mask: `0x07FF` (11-bit) for P2/P3, `0x0FFF` (12-bit) for R3/U3.
    #[inline(always)]
    #[must_use]
    pub const fn addr_mask(self) -> u16 {
        match self {
            Self::Mc6805P2 | Self::Mc68705P3 => 0x07FF,
            Self::Mc68705R3 | Self::Mc68705U3 => 0x0FFF,
        }
    }

    /// First internal RAM address (`$0040` on P2, `$0010` on P3/R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn ram_start(self) -> u16 {
        match self {
            Self::Mc6805P2 => 0x0040,
            Self::Mc68705P3 | Self::Mc68705R3 | Self::Mc68705U3 => 0x0010,
        }
    }

    /// Internal RAM size in bytes (`64` on P2, `112` on P3/R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn ram_size(self) -> usize {
        match self {
            Self::Mc6805P2 => 64,
            Self::Mc68705P3 | Self::Mc68705R3 | Self::Mc68705U3 => 112,
        }
    }

    /// Mask of the variable low bits of `SP` (`0x1F` on P2, `0x3F` on P3/R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn sp_mask(self) -> u8 {
        match self {
            Self::Mc6805P2 => 0x1F,
            Self::Mc68705P3 | Self::Mc68705R3 | Self::Mc68705U3 => 0x3F,
        }
    }

    /// Fixed upper bits of `SP` (`0x60` on P2, `0x40` on P3/R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn sp_base(self) -> u8 {
        match self {
            Self::Mc6805P2 => 0x60,
            Self::Mc68705P3 | Self::Mc68705R3 | Self::Mc68705U3 => 0x40,
        }
    }

    /// Masks `sp` into this model's hardware stack range (`$60..=$7F` or `$40..=$7F`).
    #[inline(always)]
    #[must_use]
    pub const fn normalize_sp(self, sp: u8) -> u8 {
        self.sp_base() | (sp & self.sp_mask())
    }

    /// Implemented bit mask for Port C (`0x0F` on 28-pin P2/P3, `0xFF` on 40-pin R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn port_c_mask(self) -> u8 {
        match self {
            Self::Mc6805P2 | Self::Mc68705P3 => 0x0F,
            Self::Mc68705R3 | Self::Mc68705U3 => 0xFF,
        }
    }

    /// Whether input-only Port D (`$0003`) exists on this model (R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn has_port_d(self) -> bool {
        matches!(self, Self::Mc68705R3 | Self::Mc68705U3)
    }

    /// Whether the `MISC` register (`$000A`, `INT2`) exists on this model (R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn has_misc(self) -> bool {
        matches!(self, Self::Mc68705R3 | Self::Mc68705U3)
    }

    /// Whether the EPROM Programming Control Register (`PCR`, `$000B`) exists (P3/R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn has_pcr(self) -> bool {
        !matches!(self, Self::Mc6805P2)
    }

    /// Whether the 8-bit A/D converter (`ACR`/`ARR`, `$000E..=$000F`) exists (R3).
    #[inline(always)]
    #[must_use]
    pub const fn has_adc(self) -> bool {
        matches!(self, Self::Mc68705R3)
    }

    /// Timer interrupt vector address (`$07F8` on P2/P3, `$0FF8` on R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn vec_timer(self) -> u16 {
        self.addr_mask() - 7
    }

    /// External `/INT` vector address (`$07FA` on P2/P3, `$0FFA` on R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn vec_int(self) -> u16 {
        self.addr_mask() - 5
    }

    /// Software interrupt (`SWI`) vector address (`$07FC` on P2/P3, `$0FFC` on R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn vec_swi(self) -> u16 {
        self.addr_mask() - 3
    }

    /// Reset vector address (`$07FE` on P2/P3, `$0FFE` on R3/U3).
    #[inline(always)]
    #[must_use]
    pub const fn vec_reset(self) -> u16 {
        self.addr_mask() - 1
    }
}

/// Motorola HMOS M6805 / MC68705 MCU state: CPU registers, I/O ports, timer, and internal RAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    model: Model,
    /// 8-bit accumulator (`A`).
    pub a: u8,
    /// 8-bit index register (`X`).
    pub x: u8,
    /// Program counter (`PC`), masked to the model's 11-bit or 12-bit address bus.
    pub pc: u16,
    /// Stack pointer (`SP`), masked to `$60..=$7F` (P2) or `$40..=$7F` (P3/R3/U3).
    pub sp: u8,
    /// Condition code register (`CC`, bits 7..5 fixed `111`: `111H_INZC`).
    pub cc: u8,
    /// Output data latches for Ports A, B, and C (`[PORTA, PORTB, PORTC]`).
    pub port_latch: [u8; 3],
    /// Data Direction Registers for Ports A, B, and C (`[DDRA, DDRB, DDRC]`: `1` = output).
    pub ddr: [u8; 3],
    /// Timer Data Register (`TDR`, `$0008`), 8-bit decrementing counter.
    pub tdr: u8,
    /// Timer Control Register (`TCR`, `$0009`).
    pub tcr: u8,
    /// 7-bit timer prescaler counter (`0..=127`).
    pub prescaler: u8,
    /// Miscellaneous Register (`MISC`, `$000A` on R3/U3).
    pub misc: u8,
    /// EPROM Programming Control Register (`PCR`, `$000B` on 68705P3/R3/U3).
    pub pcr: u8,
    /// A/D Control Register (`ACR`, `$000E` on R3).
    pub acr: u8,
    /// A/D Result Register (`ARR`, `$000F` on R3).
    pub arr: u8,
    /// Push-style external `/INT` line level (`true` = asserted/low), OR'd with [`Bus::irq`].
    irq_line: bool,
    /// Latched external `/INT` request (set by [`Cpu::trigger_irq`], cleared when taken).
    irq_latched: bool,
    /// Internal RAM backing `$0010..=$007F` (indices `0..112`; P2 uses `$0040..=$007F`, `48..112`).
    pub ram: [u8; 112],
    cycles: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new(Model::default())
    }
}

impl Cpu {
    /// Constructs a freshly powered-on M6805 MCU for `model`.
    ///
    /// Call [`Cpu::reset`] to load the reset vector from external memory, or set [`Cpu::pc`]
    /// directly in tests.
    #[must_use]
    pub const fn new(model: Model) -> Self {
        Self {
            model,
            a: 0,
            x: 0,
            pc: 0,
            sp: 0x7F,
            cc: cc::FIXED | cc::I,
            port_latch: [0; 3],
            ddr: [0; 3],
            tdr: 0xFF,
            tcr: tcr::TIM,
            prescaler: 0,
            misc: misc::INT2_MASK | 0x3F,
            pcr: 0xFF,
            acr: 0x80,
            arr: 0x00,
            irq_line: false,
            irq_latched: false,
            ram: [0; 112],
            cycles: 0,
        }
    }

    /// Returns the chip variant configured for this MCU.
    #[inline(always)]
    #[must_use]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Total machine cycles (E-clock / `f_op` cycles) elapsed since power on.
    #[inline(always)]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Reads a byte directly from internal RAM at `address` (`$0010..=$007F`).
    ///
    /// Returns `$FF` if `address` is outside the model's implemented internal RAM window.
    #[inline(always)]
    #[must_use]
    pub const fn read_ram(&self, address: u16) -> u8 {
        if address >= self.model.ram_start() && address <= 0x007F {
            self.ram[(address - 0x0010) as usize]
        } else {
            0xFF
        }
    }

    /// Writes a byte directly to internal RAM at `address` (`$0010..=$007F`).
    ///
    /// Ignored if `address` is outside the model's implemented internal RAM window.
    #[inline(always)]
    pub fn write_ram(&mut self, address: u16, value: u8) {
        if address >= self.model.ram_start() && address <= 0x007F {
            self.ram[(address - 0x0010) as usize] = value;
        }
    }

    /// Sets or clears the push-style external `/INT` input line (`true` = asserted / active low).
    ///
    /// This is logically OR'd with [`Bus::irq`].
    #[inline(always)]
    pub fn set_irq(&mut self, asserted: bool) {
        self.irq_line = asserted;
    }

    /// Latches a one-shot external `/INT` request that remains pending until acknowledged by the
    /// external interrupt sequence or cleared by [`Cpu::reset`].
    #[inline(always)]
    pub fn trigger_irq(&mut self) {
        self.irq_latched = true;
    }

    /// Raises an external `INT2` request on [`Model::Mc68705R3`] or [`Model::Mc68705U3`],
    /// setting bit 7 (`INT2_REQ`) of `MISC` (`$000A`). Ignored on P2/P3.
    #[inline(always)]
    pub fn trigger_int2(&mut self) {
        if self.model.has_misc() {
            self.misc |= misc::INT2_REQ;
        }
    }

    /// Delivers `edges` falling edges to the external `TIMER` pin when the timer is configured
    /// for external event counting (`TIN = 1, TIE = 1`).
    #[inline(always)]
    pub fn pulse_timer(&mut self, edges: u32) {
        if (self.tcr & (tcr::TIN | tcr::TIE)) == (tcr::TIN | tcr::TIE) {
            self.clock_prescaler(edges);
        }
    }

    /// Asserts hardware `RESET`: resets `SP` to `$7F`, sets `CC.I = 1`, clears `DDRA`-`DDRC` to
    /// inputs (notifying the bus of released ports), resets the timer (`TDR = $FF`, `TCR = $40`,
    /// `prescaler = 0`), resets `MISC`/`PCR`/`ACR`, clears any latched IRQ, and loads `PC` from
    /// the model's reset vector (`$07FE..=$07FF` or `$0FFE..=$0FFF`).
    pub fn reset(&mut self, bus: &mut impl Bus) {
        self.sp = 0x7F;
        self.cc |= cc::FIXED | cc::I;
        self.ddr = [0; 3];
        self.tdr = 0xFF;
        self.tcr = tcr::TIM;
        self.prescaler = 0;
        self.misc = misc::INT2_MASK | 0x3F;
        self.pcr = 0xFF;
        self.acr = 0x80;
        self.irq_latched = false;

        let at = self.cycles;
        for port_id in 0..3u8 {
            bus.write_port(port_id, 0xFF, 0x00, at);
        }

        let vec = self.model.vec_reset();
        let mask = self.model.addr_mask();
        let hi = bus.read(vec, at);
        let lo = bus.read((vec + 1) & mask, at);
        self.pc = u16::from_be_bytes([hi, lo]) & mask;
    }

    /// Runs whole instructions (and interrupts) until [`Cpu::cycles`] is at least `until`.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        while self.cycles < until {
            self.step(bus);
        }
    }

    /// Executes one interrupt sequence (if unmasked and pending) or one instruction.
    ///
    /// Returns the number of machine cycles elapsed in this step.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        let start = self.cycles;

        // Check maskable interrupts in priority order: external INT > Timer / INT2.
        if (self.cc & cc::I) == 0 {
            if self.irq_latched || self.sample_irq(bus, start) {
                self.irq_latched = false;
                let vec = self.model.vec_int();
                self.enter_interrupt(bus, vec, start);
                return (self.cycles - start) as u32;
            }
            let timer_irq = (self.tcr & tcr::TIR) != 0 && (self.tcr & tcr::TIM) == 0;
            let int2_irq = self.model.has_misc()
                && (self.misc & misc::INT2_REQ) != 0
                && (self.misc & misc::INT2_MASK) == 0;
            if timer_irq || int2_irq {
                let vec = self.model.vec_timer();
                self.enter_interrupt(bus, vec, start);
                return (self.cycles - start) as u32;
            }
        }

        let op = self.fetch_opcode(bus);
        self.execute(bus, op, start);
        (self.cycles - start) as u32
    }

    /// Returns true if the external `/INT` pin is currently asserted (active low).
    #[inline(always)]
    pub(crate) fn sample_irq(&self, bus: &mut impl Bus, at: u64) -> bool {
        self.irq_line || bus.irq(at)
    }

    /// Advances the cycle counter and timer up to `target_cycle`.
    #[inline(always)]
    pub(crate) fn tick_to(&mut self, bus: &mut impl Bus, target_cycle: u64) {
        if target_cycle > self.cycles {
            let delta = target_cycle - self.cycles;
            self.tick(bus, delta);
        }
    }

    /// Advances the cycle counter by `delta` cycles and clocks the timer accordingly.
    #[inline(always)]
    pub(crate) fn tick(&mut self, bus: &mut impl Bus, delta: u64) {
        if delta == 0 {
            return;
        }
        let from = self.cycles;
        let to = from + delta;
        self.cycles = to;

        let tin = (self.tcr & tcr::TIN) != 0;
        let tie = (self.tcr & tcr::TIE) != 0;
        match (tin, tie) {
            // Internal clock (E-clock).
            (false, false) => self.clock_prescaler(delta as u32),
            // Gated internal clock: clocks while external TIMER pin is high.
            (false, true) => {
                if bus.timer_pin(from) {
                    self.clock_prescaler(delta as u32);
                }
            }
            // Timer input disabled.
            (true, false) => {}
            // External clock: counts active falling edges on TIMER pin.
            (true, true) => {
                let edges = bus.timer_edges(from, to);
                if edges > 0 {
                    self.clock_prescaler(edges);
                }
            }
        }
    }

    /// Clocks the 7-bit binary prescaler by `clocks` input pulses and decrements `TDR` on each
    /// selected prescaler tap falling edge. Sets `TIR` when `TDR` transitions from `0x01` to `0x00`.
    #[inline(always)]
    fn clock_prescaler(&mut self, clocks: u32) {
        if clocks == 0 {
            return;
        }
        let ps = self.tcr & tcr::PS_MASK;
        let tdr_ticks = if ps == 0 {
            self.prescaler = self.prescaler.wrapping_add(clocks as u8) & 0x7F;
            clocks
        } else {
            let div = 1u32 << ps;
            let phase = u32::from(self.prescaler) & (div - 1);
            let total = u64::from(phase) + u64::from(clocks);
            self.prescaler = self.prescaler.wrapping_add(clocks as u8) & 0x7F;
            (total / u64::from(div)) as u32
        };

        if tdr_ticks > 0 {
            let to_zero = if self.tdr == 0 { 256u32 } else { u32::from(self.tdr) };
            if tdr_ticks >= to_zero {
                self.tcr |= tcr::TIR;
            }
            self.tdr = self.tdr.wrapping_sub(tdr_ticks as u8);
        }
    }

    /// Fetches one opcode byte at `PC`, increments `PC`, and advances 1 cycle.
    #[inline(always)]
    fn fetch_opcode(&mut self, bus: &mut impl Bus) -> u8 {
        let addr = self.pc & self.model.addr_mask();
        self.pc = self.pc.wrapping_add(1) & self.model.addr_mask();
        let at = self.cycles;
        let byte =
            if addr < 0x0080 { self.read_internal(bus, addr, at) } else { bus.fetch(addr, at) };
        self.tick(bus, 1);
        byte
    }

    /// Fetches one operand byte at `PC`, increments `PC`, and advances 1 cycle.
    #[inline(always)]
    pub(crate) fn fetch_operand(&mut self, bus: &mut impl Bus) -> u8 {
        self.fetch_opcode(bus)
    }

    /// Reads one byte from `address` (internal I/O/RAM or external bus) and advances 1 cycle.
    #[inline(always)]
    pub(crate) fn read_byte(&mut self, bus: &mut impl Bus, address: u16) -> u8 {
        let addr = address & self.model.addr_mask();
        let at = self.cycles;
        let byte =
            if addr < 0x0080 { self.read_internal(bus, addr, at) } else { bus.read(addr, at) };
        self.tick(bus, 1);
        byte
    }

    /// Writes one byte to `address` (internal I/O/RAM or external bus) at the end of a 1-cycle
    /// write bus phase (timer ticks before internal timer register writes take effect).
    #[inline(always)]
    pub(crate) fn write_byte(&mut self, bus: &mut impl Bus, address: u16, value: u8) {
        let addr = address & self.model.addr_mask();
        let at = self.cycles;
        self.tick(bus, 1);
        if addr < 0x0080 {
            self.write_internal(bus, addr, value, at);
        } else {
            bus.write(addr, value, at);
        }
    }

    /// Pushes `value` to `SP`, decrements `SP` within the model's stack window, and advances 1
    /// cycle.
    #[inline(always)]
    pub(crate) fn push(&mut self, bus: &mut impl Bus, value: u8) {
        let addr = u16::from(self.model.normalize_sp(self.sp));
        self.sp = self.model.normalize_sp(self.sp.wrapping_sub(1));
        self.write_byte(bus, addr, value);
    }

    /// Increments `SP` within the model's stack window, reads the byte at `SP`, and advances 1
    /// cycle.
    #[inline(always)]
    pub(crate) fn pull(&mut self, bus: &mut impl Bus) -> u8 {
        self.sp = self.model.normalize_sp(self.sp.wrapping_add(1));
        let addr = u16::from(self.sp);
        self.read_byte(bus, addr)
    }

    /// Reads an internal I/O register (`$0000..=$000F`) or internal RAM (`$0010..=$007F`).
    fn read_internal(&mut self, bus: &mut impl Bus, addr: u16, at: u64) -> u8 {
        match addr {
            0x0000 => self.read_bidir_port(bus, port::A, 0xFF, at),
            0x0001 => self.read_bidir_port(bus, port::B, 0xFF, at),
            0x0002 => self.read_bidir_port(bus, port::C, self.model.port_c_mask(), at),
            0x0003 => {
                if self.model.has_port_d() {
                    bus.read_port(port::D, at)
                } else {
                    0xFF
                }
            }
            // DDRA, DDRB, DDRC are write-only on HMOS M6805 and read back $FF.
            0x0004..=0x0007 => 0xFF,
            0x0008 => self.tdr,
            0x0009 => self.tcr & !tcr::PSC,
            0x000A => {
                if self.model.has_misc() {
                    self.misc | 0x3F
                } else {
                    0xFF
                }
            }
            0x000B => {
                if self.model.has_pcr() {
                    self.pcr
                } else {
                    0xFF
                }
            }
            0x000C..=0x000D => 0xFF,
            0x000E => {
                if self.model.has_adc() {
                    // Conversion complete bit 7 reads high; unused bits 6..3 read low.
                    self.acr | 0x80
                } else {
                    0xFF
                }
            }
            0x000F => {
                if self.model.has_adc() {
                    let ch = self.acr & 0x07;
                    self.arr = bus.read_adc(ch, at);
                    self.arr
                } else {
                    0xFF
                }
            }
            0x0010..=0x007F => self.read_ram(addr),
            _ => unreachable!(),
        }
    }

    /// Writes an internal I/O register (`$0000..=$000F`) or internal RAM (`$0010..=$007F`).
    fn write_internal(&mut self, bus: &mut impl Bus, addr: u16, value: u8, at: u64) {
        match addr {
            0x0000 => self.write_port_latch(bus, port::A, value, 0xFF, at),
            0x0001 => self.write_port_latch(bus, port::B, value, 0xFF, at),
            0x0002 => self.write_port_latch(bus, port::C, value, self.model.port_c_mask(), at),
            0x0003 => {} // Port D is input-only (or unused).
            0x0004 => self.write_ddr(bus, port::A, value, 0xFF, at),
            0x0005 => self.write_ddr(bus, port::B, value, 0xFF, at),
            0x0006 => self.write_ddr(bus, port::C, value, self.model.port_c_mask(), at),
            0x0007 => {} // Unused.
            0x0008 => self.tdr = value,
            0x0009 => {
                if (value & tcr::PSC) != 0 {
                    self.prescaler = 0;
                }
                // Writing 0 to bit 7 clears TIR; writing 1 leaves TIR unchanged.
                let tir = self.tcr & value & tcr::TIR;
                self.tcr = tir | (value & 0x77);
            }
            0x000A => {
                if self.model.has_misc() {
                    // Writing 0 to bit 7 clears INT2_REQ; writing 1 leaves it unchanged.
                    let req = self.misc & value & misc::INT2_REQ;
                    let mask = value & misc::INT2_MASK;
                    self.misc = req | mask | 0x3F;
                }
            }
            0x000B => {
                if self.model.has_pcr() {
                    // Preserve VPON (bit 2 = 1 when Vpp absent) and unused upper bits 7..3 = 1.
                    self.pcr = (value & 0x03) | 0xFC;
                }
            }
            0x000C..=0x000D => {}
            0x000E => {
                if self.model.has_adc() {
                    self.acr = (value & 0x07) | 0x80;
                }
            }
            0x000F => {} // ARR is read-only.
            0x0010..=0x007F => self.write_ram(addr, value),
            _ => unreachable!(),
        }
    }

    #[inline(always)]
    fn read_bidir_port(&self, bus: &mut impl Bus, port_id: u8, width_mask: u8, at: u64) -> u8 {
        let idx = usize::from(port_id);
        let ddr = self.ddr[idx] & width_mask;
        let latch = self.port_latch[idx];
        let ext = bus.read_port(port_id, at);
        let combined = (latch & ddr) | (ext & !ddr);
        combined | !width_mask
    }

    #[inline(always)]
    fn write_port_latch(
        &mut self,
        bus: &mut impl Bus,
        port_id: u8,
        value: u8,
        width_mask: u8,
        at: u64,
    ) {
        let idx = usize::from(port_id);
        self.port_latch[idx] = value;
        let ddr = self.ddr[idx] & width_mask;
        let driven = (value & ddr) | !ddr;
        bus.write_port(port_id, driven, ddr, at);
    }

    #[inline(always)]
    fn write_ddr(&mut self, bus: &mut impl Bus, port_id: u8, value: u8, width_mask: u8, at: u64) {
        let idx = usize::from(port_id);
        let ddr = value & width_mask;
        self.ddr[idx] = ddr;
        let driven = (self.port_latch[idx] & ddr) | !ddr;
        bus.write_port(port_id, driven, ddr, at);
    }
}
