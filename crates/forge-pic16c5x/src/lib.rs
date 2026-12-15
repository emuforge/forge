//! Microchip PIC16C5X 12-bit baseline RISC microcontroller family (`PIC16C54`, `PIC16C55`,
//! `PIC16C56`, `PIC16C57`, and `PIC16C58`), written from scratch from the Microchip PIC16C5X
//! Datasheet (DS30453) under MPL-2.0.
//!
//! **What it rests on** is listed in the crate's `README.md`.
//!
//! # Architecture overview
//!
//! - **Harvard 12-bit instruction bus:** Program ROM is fetched as 12-bit words via
//!   [`Bus::read_rom`]. Each chip variant defines its program memory size, PC mask, and reset
//!   vector at the top of ROM (`0x1FF`, `0x3FF`, or `0x7FF`).
//! - **33 baseline instructions:** All 18 byte-oriented, 4 bit-oriented, and 11 literal/control
//!   instructions from DS30453 Table 8-2 with exact instruction-cycle timing (1 cycle normal;
//!   2 cycles for `GOTO`, `CALL`, `RETLW`, taken skips, and writes to `PCL`).
//! - **Data memory & banking:** Special Function Registers occupy `0x00..=0x06` (`0x00..=0x07` on
//!   devices with Port C). `PIC16C57` and `PIC16C58` provide 4 RAM banks at `0x10..=0x1F` selected
//!   by `FSR<6:5>`, plus indirect addressing through `INDF` (`0x00`).
//! - **2-level hardware call stack:** Fixed two-entry shift stack (`stack[0]` / `stack[1]`) pushed
//!   by `CALL` and popped by `RETLW`.
//! - **I/O ports & TRIS masks:** 4-bit `PORTA`, 8-bit `PORTB`, and (on `PIC16C55`/`PIC16C57`)
//!   8-bit `PORTC`, with read-modify-write pin sampling and `TRIS` direction masking.
//! - **Timer0 (`TMR0`) & Watchdog Timer (WDT):** Shared 8-bit prescaler controlled by `OPTION`,
//!   internal Fosc/4 or external `T0CKI` edge clocking, 2-cycle write inhibit after writing `TMR0`,
//!   and WDT timeout / `SLEEP` wake-up resets.
//! - Pure safe Rust (`#![forbid(unsafe_code)]`), zero heap allocations during execution, and full
//!   [`forge_state::Stateful`] savestate support.
//!
//! ```
//! use forge_pic16c5x::{Bus, Cpu, Variant};
//!
//! struct Rom {
//!     words: [u16; 512],
//! }
//!
//! impl Bus for Rom {
//!     fn read_rom(&mut self, addr: u16) -> u16 {
//!         self.words[usize::from(addr)]
//!     }
//! }
//!
//! let mut bus = Rom { words: [0x000; 512] };
//! bus.words[0x1FF] = 0xA00; // GOTO 0x000 (reset vector)
//! bus.words[0x000] = 0xC2A; // MOVLW 0x2A
//! bus.words[0x001] = 0x028; // MOVWF 0x08
//! bus.words[0x002] = 0xA02; // GOTO 0x002
//!
//! let mut cpu = Cpu::new(Variant::Pic16c54);
//! cpu.run(&mut bus, 6);
//! assert_eq!(cpu.w, 0x2A);
//! assert_eq!(cpu.read_ram(0x08), 0x2A);
//! assert_eq!(cpu.pc, 0x002);
//! ```
#![forbid(unsafe_code)]

mod execute;
mod state;

/// Special Function Register addresses (`0x00..=0x07`).
pub mod reg {
    /// Indirect Data Address (`INDF`, `0x00`): accesses the register addressed by `FSR`.
    pub const INDF: u8 = 0x00;
    /// Real-Time Clock/Counter (`TMR0` / `RTCC`, `0x01`).
    pub const TMR0: u8 = 0x01;
    /// Program Counter low byte (`PCL`, `0x02`).
    pub const PCL: u8 = 0x02;
    /// Status register (`STATUS`, `0x03`).
    pub const STATUS: u8 = 0x03;
    /// File Select Register (`FSR`, `0x04`).
    pub const FSR: u8 = 0x04;
    /// 4-bit I/O Port A (`PORTA`, `0x05`, `RA3:RA0`).
    pub const PORTA: u8 = 0x05;
    /// 8-bit I/O Port B (`PORTB`, `0x06`, `RB7:RB0`).
    pub const PORTB: u8 = 0x06;
    /// 8-bit I/O Port C (`PORTC`, `0x07`, `RC7:RC0` on PIC16C55/57; GPR on PIC16C54/56/58).
    pub const PORTC: u8 = 0x07;
}

/// Bit masks for the `STATUS` register (`0x03`: `PA2 PA1 PA0 /TO /PD Z DC C`).
pub mod status {
    /// Program page preselect bit 2 (bit 7, unused for paging on 54..58, R/W general purpose).
    pub const PA2: u8 = 0x80;
    /// Program page preselect bit 1 (bit 6, maps to `PC<10>` on PIC16C57/58).
    pub const PA1: u8 = 0x40;
    /// Program page preselect bit 0 (bit 5, maps to `PC<9>` on PIC16C56/57/58).
    pub const PA0: u8 = 0x20;
    /// Time-out bit (`/TO`, bit 4, read-only: `1` after POR/`CLRWDT`/`SLEEP`, `0` on WDT timeout).
    pub const NOT_TO: u8 = 0x10;
    /// Power-down bit (`/PD`, bit 3, read-only: `1` after POR/`CLRWDT`, `0` after `SLEEP`).
    pub const NOT_PD: u8 = 0x08;
    /// Zero flag (`Z`, bit 2).
    pub const Z: u8 = 0x04;
    /// Digit carry / not-borrow flag (`DC`, bit 1).
    pub const DC: u8 = 0x02;
    /// Carry / not-borrow flag (`C`, bit 0).
    pub const C: u8 = 0x01;
    /// Mask of bits writable by normal register writes (all except read-only `/TO` and `/PD`).
    pub const WRITABLE: u8 = 0xE7;
    /// Mask of the three page preselect bits (`PA2:PA0`).
    pub const PA_MASK: u8 = 0xE0;
}

/// Bit masks for the 6-bit write-only `OPTION` register (`-- T0CS T0SE PSA PS2 PS1 PS0`).
pub mod option {
    /// TMR0 clock source select (bit 5: `0` = internal instruction clock, `1` = `T0CKI` pin).
    pub const T0CS: u8 = 0x20;
    /// TMR0 source edge select (bit 4: `0` = low-to-high rising edge, `1` = high-to-low falling).
    pub const T0SE: u8 = 0x10;
    /// Prescaler assignment (bit 3: `0` = assigned to `TMR0`, `1` = assigned to `WDT`).
    pub const PSA: u8 = 0x08;
    /// Prescaler rate select bits (`PS2:PS0`, bits 2..0).
    pub const PS_MASK: u8 = 0x07;
    /// Mask of all 6 implemented `OPTION` bits (`0x3F`).
    pub const MASK: u8 = 0x3F;
}

/// Default Watchdog Timer base period in instruction cycles (18 ms nominal at 4 MHz Fosc / 1 MHz
/// instruction rate, per DS30453 Section 7.6).
pub const DEFAULT_WDT_PERIOD: u32 = 18_000;

/// Supported Microchip PIC16C5X 12-bit baseline MCU variants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Variant {
    /// PIC16C54: 512x12 ROM (`0x000..=0x1FF`), 32-byte register file (25 GPRs), Ports A and B.
    #[default]
    Pic16c54 = 0,
    /// PIC16C55: 512x12 ROM (`0x000..=0x1FF`), 32-byte register file (24 GPRs), Ports A, B, and C.
    Pic16c55 = 1,
    /// PIC16C56: 1024x12 ROM (`0x000..=0x3FF`), 32-byte register file (25 GPRs), Ports A and B.
    Pic16c56 = 2,
    /// PIC16C57: 2048x12 ROM (`0x000..=0x7FF`), 72-byte banked RAM (8 global + 4x16), Ports A, B,
    /// and C.
    Pic16c57 = 3,
    /// PIC16C58: 2048x12 ROM (`0x000..=0x7FF`), 73-byte banked RAM (9 global + 4x16), Ports A and
    /// B.
    Pic16c58 = 4,
}

impl Variant {
    /// Converts a serialized discriminant back to a [`Variant`].
    #[must_use]
    pub(crate) const fn from_u8(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Pic16c54),
            1 => Some(Self::Pic16c55),
            2 => Some(Self::Pic16c56),
            3 => Some(Self::Pic16c57),
            4 => Some(Self::Pic16c58),
            _ => None,
        }
    }

    /// Number of 12-bit words in program ROM (`512`, `1024`, or `2048`).
    #[inline(always)]
    #[must_use]
    pub const fn rom_words(self) -> usize {
        match self {
            Self::Pic16c54 | Self::Pic16c55 => 512,
            Self::Pic16c56 => 1024,
            Self::Pic16c57 | Self::Pic16c58 => 2048,
        }
    }

    /// Program counter bit mask (`0x1FF`, `0x3FF`, or `0x7FF`).
    #[inline(always)]
    #[must_use]
    pub const fn pc_mask(self) -> u16 {
        match self {
            Self::Pic16c54 | Self::Pic16c55 => 0x01FF,
            Self::Pic16c56 => 0x03FF,
            Self::Pic16c57 | Self::Pic16c58 => 0x07FF,
        }
    }

    /// Hardware reset vector address at the top of program ROM (`0x1FF`, `0x3FF`, or `0x7FF`).
    #[inline(always)]
    #[must_use]
    pub const fn reset_vector(self) -> u16 {
        self.pc_mask()
    }

    /// Number of general-purpose RAM bytes implemented by this variant.
    #[inline(always)]
    #[must_use]
    pub const fn ram_bytes(self) -> usize {
        match self {
            Self::Pic16c54 | Self::Pic16c56 => 25,
            Self::Pic16c55 => 24,
            Self::Pic16c57 => 72,
            Self::Pic16c58 => 73,
        }
    }

    /// Whether 8-bit `PORTC` (`0x07`) is present (`PIC16C55` and `PIC16C57`).
    #[inline(always)]
    #[must_use]
    pub const fn has_port_c(self) -> bool {
        matches!(self, Self::Pic16c55 | Self::Pic16c57)
    }

    /// Whether `FSR<6:5>` selects among 4 RAM banks at `0x10..=0x1F` (`PIC16C57` and `PIC16C58`).
    #[inline(always)]
    #[must_use]
    pub const fn has_banked_ram(self) -> bool {
        matches!(self, Self::Pic16c57 | Self::Pic16c58)
    }

    /// Unimplemented upper bits of `FSR` that always read as `1` (`0xE0` on 54/55/56, `0x80` on
    /// 57/58).
    #[inline(always)]
    #[must_use]
    pub const fn fsr_fixed_bits(self) -> u8 {
        if self.has_banked_ram() { 0x80 } else { 0xE0 }
    }
}

/// External program ROM and I/O port interface connected to a PIC16C5X MCU.
pub trait Bus {
    /// Reads a 12-bit instruction word from program ROM at `addr`.
    ///
    /// `addr` is always masked to the variant's PC width (`0..rom_words`). Only the lower 12 bits
    /// of the returned word (`0x000..=0xFFF`) are decoded.
    fn read_rom(&mut self, addr: u16) -> u16;

    /// Reads the external pin levels on 4-bit Port A (`RA3:RA0`).
    ///
    /// Only bits configured as inputs (`TRISA` bit = `1`) are sampled from this value; output bits
    /// read back the internal `PORTA` latch. Bits 7..4 always read as `0`. Defaults to `0x0F`.
    fn read_port_a(&mut self) -> u8 {
        0x0F
    }

    /// Observes the effective output pin state driven on 4-bit Port A (`(port_a & !tris_a) & 0x0F`).
    ///
    /// Called when `PORTA` is written while at least one pin is an output, or when `TRISA` changes.
    fn write_port_a(&mut self, value: u8) {
        let _ = value;
    }

    /// Reads the external pin levels on 8-bit Port B (`RB7:RB0`).
    ///
    /// Only bits configured as inputs (`TRISB` bit = `1`) are sampled from this value; output bits
    /// read back the internal `PORTB` latch. Defaults to `0xFF`.
    fn read_port_b(&mut self) -> u8 {
        0xFF
    }

    /// Observes the effective output pin state driven on 8-bit Port B (`port_b & !tris_b`).
    ///
    /// Called when `PORTB` is written while at least one pin is an output, or when `TRISB` changes.
    fn write_port_b(&mut self, value: u8) {
        let _ = value;
    }

    /// Reads the external pin levels on 8-bit Port C (`RC7:RC0`, `PIC16C55`/`PIC16C57` only).
    ///
    /// Only bits configured as inputs (`TRISC` bit = `1`) are sampled from this value; output bits
    /// read back the internal `PORTC` latch. Defaults to `0xFF`.
    fn read_port_c(&mut self) -> u8 {
        0xFF
    }

    /// Observes the effective output pin state driven on 8-bit Port C (`port_c & !tris_c`,
    /// `PIC16C55`/`PIC16C57` only).
    ///
    /// Called when `PORTC` is written while at least one pin is an output, or when `TRISC` changes.
    fn write_port_c(&mut self, value: u8) {
        let _ = value;
    }

    /// Optional external `T0CKI` pin level sampled once per instruction cycle.
    ///
    /// Returns `None` by default so push-style [`Cpu::set_t0cki`] calls are not overridden.
    /// Override to return `Some(high)` for pull-style `T0CKI` clocking when `OPTION.T0CS == 1`.
    fn read_t0cki(&mut self) -> Option<bool> {
        None
    }
}

/// Microchip PIC16C5X MCU state: CPU registers, 2-level stack, banked RAM, I/O ports, `TMR0`,
/// prescaler, and Watchdog Timer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    variant: Variant,
    /// 8-bit working register (`W`).
    pub w: u8,
    /// Program counter (`PC`), masked to the variant's ROM width (9, 10, or 11 bits).
    pub pc: u16,
    /// Status register (`STATUS`: `PA2 PA1 PA0 /TO /PD Z DC C`).
    pub status: u8,
    /// File Select Register (`FSR`): bits 4..0 select indirect address; bits 6..5 select RAM bank
    /// on PIC16C57/58. Unimplemented upper bits are always `1`.
    pub fsr: u8,
    /// 8-bit Timer0 / Real-Time Clock Counter (`TMR0`).
    pub tmr0: u8,
    /// 6-bit write-only `OPTION` register (`T0CS T0SE PSA PS2 PS1 PS0`), resets to `0x3F`.
    pub option: u8,
    /// Port A tri-state control register (`1` = input, `0` = output), resets to `0xFF`.
    pub tris_a: u8,
    /// Port B tri-state control register (`1` = input, `0` = output), resets to `0xFF`.
    pub tris_b: u8,
    /// Port C tri-state control register (`1` = input, `0` = output), resets to `0xFF`.
    pub tris_c: u8,
    /// Port A 4-bit output latch (`RA3:RA0`).
    pub port_a: u8,
    /// Port B 8-bit output latch (`RB7:RB0`).
    pub port_b: u8,
    /// Port C 8-bit output latch (`RC7:RC0`, PIC16C55/57 only).
    pub port_c: u8,
    /// 2-level hardware call stack (`stack[0]` is top / Level 1, `stack[1]` is Level 2).
    pub stack: [u16; 2],
    /// 8-bit shared prescaler counter (`0..=255`) assigned to `TMR0` (`PSA=0`) or `WDT` (`PSA=1`).
    pub prescaler: u8,
    /// Whether the MCU is halted in power-down `SLEEP` mode.
    pub sleeping: bool,
    /// Internal general-purpose RAM: indices `0..9` back global `0x07..=0x0F`, and indices `9..73`
    /// back the 4 banks of 16 bytes at `0x10..=0x1F` (`bank 0..=3`).
    ram: [u8; 73],
    /// Remaining instruction cycles for which `TMR0` incrementing is inhibited after a write (0..=2).
    tmr0_inhibit: u8,
    /// Last observed logic level on the external `T0CKI` pin for edge detection.
    t0cki: bool,
    /// Whether the Watchdog Timer configuration fuse (`WDTE`) is enabled.
    wdt_enabled: bool,
    /// Base WDT timeout period in instruction cycles before the prescaler.
    wdt_period: u32,
    /// Current WDT base cycle counter (`0..wdt_period`).
    wdt_counter: u32,
    /// Total instruction cycles elapsed since power-on.
    cycles: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new(Variant::default())
    }
}

impl Cpu {
    /// Creates a freshly powered-on PIC16C5X MCU for `variant`.
    ///
    /// Matches Power-On Reset (POR) per DS30453 Table 7-1:
    /// - `PC` = reset vector at top of ROM (`0x1FF`, `0x3FF`, or `0x7FF`)
    /// - `STATUS` = `0x18` (`/TO = 1`, `/PD = 1`, `PA2:PA0 = 0`)
    /// - `FSR` = fixed upper bits (`0xE0` on 54/55/56, `0x80` on 57/58)
    /// - `OPTION` = `0x3F`, `TRISA`/`TRISB`/`TRISC` = `0xFF`
    /// - `WDT` disabled by default (enable with [`Cpu::set_wdt_enabled`])
    #[must_use]
    pub const fn new(variant: Variant) -> Self {
        Self {
            variant,
            w: 0,
            pc: variant.reset_vector(),
            status: status::NOT_TO | status::NOT_PD,
            fsr: variant.fsr_fixed_bits(),
            tmr0: 0,
            option: option::MASK,
            tris_a: 0xFF,
            tris_b: 0xFF,
            tris_c: 0xFF,
            port_a: 0,
            port_b: 0,
            port_c: 0,
            stack: [0; 2],
            prescaler: 0,
            sleeping: false,
            ram: [0; 73],
            tmr0_inhibit: 0,
            t0cki: false,
            wdt_enabled: false,
            wdt_period: DEFAULT_WDT_PERIOD,
            wdt_counter: 0,
            cycles: 0,
        }
    }

    /// Returns the PIC16C5X variant configured for this MCU.
    #[inline(always)]
    #[must_use]
    pub const fn variant(&self) -> Variant {
        self.variant
    }

    /// Total instruction cycles (`Fosc / 4`) elapsed since power-on.
    #[inline(always)]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Remaining `TMR0` write-inhibit cycles (`0..=2`).
    #[inline(always)]
    #[must_use]
    pub const fn tmr0_inhibit(&self) -> u8 {
        self.tmr0_inhibit
    }

    /// Current cached level of the external `T0CKI` pin.
    #[inline(always)]
    #[must_use]
    pub const fn t0cki(&self) -> bool {
        self.t0cki
    }

    /// Whether the Watchdog Timer (`WDTE`) is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn wdt_enabled(&self) -> bool {
        self.wdt_enabled
    }

    /// Enables or disables the Watchdog Timer (`WDTE` configuration fuse).
    #[inline(always)]
    pub fn set_wdt_enabled(&mut self, enabled: bool) {
        self.wdt_enabled = enabled;
    }

    /// Base Watchdog Timer timeout period in instruction cycles (before the prescaler).
    #[inline(always)]
    #[must_use]
    pub const fn wdt_period(&self) -> u32 {
        self.wdt_period
    }

    /// Configures the base Watchdog Timer timeout period in instruction cycles (minimum 1).
    #[inline(always)]
    pub fn set_wdt_period(&mut self, cycles: u32) {
        self.wdt_period = if cycles == 0 { 1 } else { cycles };
    }

    /// Current Watchdog Timer base cycle counter.
    #[inline(always)]
    #[must_use]
    pub const fn wdt_counter(&self) -> u32 {
        self.wdt_counter
    }

    /// Effective output bits currently driven on 4-bit Port A (`(port_a & !tris_a) & 0x0F`).
    #[inline(always)]
    #[must_use]
    pub const fn port_a_output(&self) -> u8 {
        (self.port_a & !self.tris_a) & 0x0F
    }

    /// Effective output bits currently driven on 8-bit Port B (`port_b & !tris_b`).
    #[inline(always)]
    #[must_use]
    pub const fn port_b_output(&self) -> u8 {
        self.port_b & !self.tris_b
    }

    /// Effective output bits currently driven on 8-bit Port C (`port_c & !tris_c`), or `0` on
    /// variants without Port C.
    #[inline(always)]
    #[must_use]
    pub const fn port_c_output(&self) -> u8 {
        if self.variant.has_port_c() { self.port_c & !self.tris_c } else { 0 }
    }

    /// Maps a 7-bit register file address (`0x00..=0x7F`) to its index in `self.ram`, returning
    /// `None` for SFR addresses or unimplemented banks.
    #[inline(always)]
    const fn ram_index(&self, addr: u8) -> Option<usize> {
        let low = addr & 0x1F;
        if low < 0x07 || (low == 0x07 && self.variant.has_port_c()) {
            return None;
        }
        if low < 0x10 {
            Some((low - 0x07) as usize)
        } else {
            let bank =
                if self.variant.has_banked_ram() { ((addr >> 5) & 0x03) as usize } else { 0 };
            Some(9 + bank * 16 + (low - 0x10) as usize)
        }
    }

    /// Reads a general-purpose RAM byte by its 7-bit file address (`0x07..=0x1F`, and on
    /// `PIC16C57`/`PIC16C58` banked addresses `0x30..=0x3F`, `0x50..=0x5F`, `0x70..=0x7F`).
    ///
    /// Returns `0` for SFR addresses (`0x00..=0x06`, and `0x07` on `PIC16C55`/`PIC16C57`).
    #[inline(always)]
    #[must_use]
    pub const fn read_ram(&self, addr: u8) -> u8 {
        match self.ram_index(addr) {
            Some(idx) => self.ram[idx],
            None => 0,
        }
    }

    /// Writes a general-purpose RAM byte by its 7-bit file address.
    ///
    /// Writes to SFR addresses (`0x00..=0x06`, and `0x07` on `PIC16C55`/`PIC16C57`) are ignored.
    #[inline(always)]
    pub fn write_ram(&mut self, addr: u8, value: u8) {
        if let Some(idx) = self.ram_index(addr) {
            self.ram[idx] = value;
        }
    }

    /// Asserts an external `/MCLR` hardware reset per DS30453 Table 7-1 & Table 7-2.
    ///
    /// Preserves RAM, `W`, `TMR0`, `FSR`, and elapsed cycle count. Resets `PC` to the variant's
    /// reset vector, clears `STATUS<PA2:PA0>`, sets `OPTION = 0x3F` and `TRIS* = 0xFF`, and clears
    /// the WDT counter, prescaler, and `TMR0` inhibit counter. If waking from `SLEEP`, sets
    /// `/TO = 1` and `/PD = 0`; otherwise preserves `/TO` and `/PD`.
    pub fn reset(&mut self) {
        if self.sleeping {
            self.sleeping = false;
            self.status = (self.status & 0x07) | status::NOT_TO;
        } else {
            self.status &= !status::PA_MASK;
        }
        self.pc = self.variant.reset_vector();
        self.option = option::MASK;
        self.tris_a = 0xFF;
        self.tris_b = 0xFF;
        self.tris_c = 0xFF;
        self.wdt_counter = 0;
        self.prescaler = 0;
        self.tmr0_inhibit = 0;
    }

    /// Performs a full Power-On Reset (POR), preserving only the variant, WDT configuration, and
    /// elapsed cycle count.
    pub fn power_on_reset(&mut self) {
        let (variant, wdt_enabled, wdt_period, cycles) =
            (self.variant, self.wdt_enabled, self.wdt_period, self.cycles);
        *self = Self { wdt_enabled, wdt_period, cycles, ..Self::new(variant) };
    }

    /// Sets the external `T0CKI` pin level (`true` = high, `false` = low).
    ///
    /// When `OPTION.T0CS == 1` (external clock mode) and the MCU is not in `SLEEP`, a transition
    /// matching `OPTION.T0SE` (`0` = rising, `1` = falling) clocks `TMR0` (through the prescaler
    /// if `OPTION.PSA == 0`) unless `TMR0` is in its 2-cycle write inhibit window.
    pub fn set_t0cki(&mut self, high: bool) {
        let edge = self.update_t0cki_edge(high);
        if edge && !self.sleeping && (self.option & option::T0CS) != 0 && self.tmr0_inhibit == 0 {
            self.clock_tmr0();
        }
    }

    /// Updates the stored `T0CKI` level and returns `true` if an edge matching `OPTION.T0SE`
    /// occurred.
    #[inline(always)]
    fn update_t0cki_edge(&mut self, high: bool) -> bool {
        let prev = self.t0cki;
        self.t0cki = high;
        if (self.option & option::T0SE) != 0 {
            prev && !high // Falling edge (high-to-low)
        } else {
            !prev && high // Rising edge (low-to-high)
        }
    }

    /// Executes instructions (or sleep cycles) until [`Cpu::cycles`] reaches or exceeds `until`.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        while self.cycles < until {
            self.step(bus);
        }
    }

    /// Executes one instruction (or advances 1 cycle if in `SLEEP` mode).
    ///
    /// Returns the number of instruction cycles elapsed (1 or 2).
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        let start = self.cycles;

        if self.sleeping {
            self.tick_cycle(bus, false, false);
            return (self.cycles - start) as u32;
        }

        let op = bus.read_rom(self.pc & self.variant.pc_mask()) & 0x0FFF;
        self.pc = self.pc.wrapping_add(1) & self.variant.pc_mask();

        let outcome = self.execute(bus, op);

        // Cycle 1 of the instruction.
        let reset = self.tick_cycle(bus, outcome.tmr0_written, outcome.wdt_cleared);
        // Cycle 2 (pipeline flush for branches, calls, returns, skips, or PCL writes).
        if outcome.cycles == 2 && !reset {
            self.tick_cycle(bus, false, false);
        }

        (self.cycles - start) as u32
    }

    /// Advances the MCU by 1 instruction cycle: polls optional `Bus::read_t0cki`, ticks `TMR0` /
    /// write-inhibit, and ticks `WDT` if enabled. Returns `true` if a WDT timeout reset occurred.
    fn tick_cycle(&mut self, bus: &mut impl Bus, tmr0_written: bool, wdt_cleared: bool) -> bool {
        self.cycles += 1;

        let ext_edge = bus.read_t0cki().is_some_and(|level| self.update_t0cki_edge(level));

        if !tmr0_written {
            if self.tmr0_inhibit > 0 {
                self.tmr0_inhibit -= 1;
            } else if !self.sleeping && ((self.option & option::T0CS) == 0 || ext_edge) {
                self.clock_tmr0();
            }
        }

        if self.wdt_enabled && !wdt_cleared {
            return self.tick_wdt(bus);
        }
        false
    }

    /// Clocks `TMR0` by one pulse (either through the shared prescaler when `PSA == 0`, or 1:1
    /// directly when `PSA == 1`).
    #[inline(always)]
    fn clock_tmr0(&mut self) {
        if (self.option & option::PSA) == 0 {
            let limit = 2u16 << (self.option & option::PS_MASK);
            let next = u16::from(self.prescaler) + 1;
            if next >= limit {
                self.prescaler = 0;
                self.tmr0 = self.tmr0.wrapping_add(1);
            } else {
                self.prescaler = next as u8;
            }
        } else {
            self.tmr0 = self.tmr0.wrapping_add(1);
        }
    }

    /// Advances the Watchdog Timer by 1 instruction cycle. Returns `true` if a WDT timeout reset
    /// occurred.
    fn tick_wdt(&mut self, bus: &mut impl Bus) -> bool {
        let period = self.wdt_period.max(1);
        self.wdt_counter += 1;
        if self.wdt_counter < period {
            return false;
        }
        self.wdt_counter = 0;

        if (self.option & option::PSA) != 0 {
            let limit = 1u16 << (self.option & option::PS_MASK);
            let next = u16::from(self.prescaler) + 1;
            if next >= limit {
                self.prescaler = 0;
                self.wdt_timeout(bus);
                return true;
            }
            self.prescaler = next as u8;
            false
        } else {
            self.wdt_timeout(bus);
            true
        }
    }

    /// Applies a Watchdog Timer timeout reset (or wake-up from `SLEEP`) per DS30453 Table 7-2.
    fn wdt_timeout(&mut self, bus: &mut impl Bus) {
        if self.sleeping {
            self.sleeping = false;
            // WDT wake-up from SLEEP: PA2:PA0 = 0, /TO = 0, /PD = 0.
            self.status &= 0x07;
        } else {
            // WDT reset during normal operation: PA2:PA0 = 0, /TO = 0, /PD unchanged.
            self.status &= 0x0F;
        }
        self.pc = self.variant.reset_vector();
        self.option = option::MASK;
        let old_tris_a = self.tris_a;
        let old_tris_b = self.tris_b;
        let old_tris_c = self.tris_c;
        self.tris_a = 0xFF;
        self.tris_b = 0xFF;
        self.tris_c = 0xFF;
        self.wdt_counter = 0;
        self.prescaler = 0;
        self.tmr0_inhibit = 0;

        if (old_tris_a & 0x0F) != 0x0F {
            bus.write_port_a(0);
        }
        if old_tris_b != 0xFF {
            bus.write_port_b(0);
        }
        if self.variant.has_port_c() && old_tris_c != 0xFF {
            bus.write_port_c(0);
        }
    }

    /// Resolves a 5-bit instruction file address `f` (`0x00..=0x1F`) into a physical 7-bit address
    /// `(bank << 5) | reg`. Returns `None` when indirect addressing (`f == 0x00`) points back to
    /// `INDF` (`FSR<4:0> == 0`).
    #[inline(always)]
    pub(crate) fn resolve_file_addr(&self, f: u8) -> Option<u8> {
        let f5 = f & 0x1F;
        let bank = if self.variant.has_banked_ram() { (self.fsr >> 5) & 0x03 } else { 0 };
        if f5 == reg::INDF {
            let ind = self.fsr & 0x1F;
            if ind == reg::INDF { None } else { Some((bank << 5) | ind) }
        } else {
            Some((bank << 5) | f5)
        }
    }

    /// Reads a resolved file register (or returns `0` for `None`, i.e., indirect read of `INDF`).
    pub(crate) fn read_file(&self, bus: &mut impl Bus, resolved: Option<u8>) -> u8 {
        let Some(addr) = resolved else {
            return 0x00;
        };
        let low = addr & 0x1F;
        match low {
            reg::INDF => 0x00,
            reg::TMR0 => self.tmr0,
            reg::PCL => (self.pc & 0xFF) as u8,
            reg::STATUS => self.status,
            reg::FSR => self.fsr | self.variant.fsr_fixed_bits(),
            reg::PORTA => {
                let tris = self.tris_a & 0x0F;
                let ext = if tris != 0 { bus.read_port_a() & tris } else { 0 };
                ((self.port_a & !tris) | ext) & 0x0F
            }
            reg::PORTB => {
                let ext = if self.tris_b != 0 { bus.read_port_b() & self.tris_b } else { 0 };
                (self.port_b & !self.tris_b) | ext
            }
            reg::PORTC if self.variant.has_port_c() => {
                let ext = if self.tris_c != 0 { bus.read_port_c() & self.tris_c } else { 0 };
                (self.port_c & !self.tris_c) | ext
            }
            _ => self.read_ram(addr),
        }
    }

    /// Writes `value` to a resolved file register. Returns `(pcl_written, tmr0_written)`.
    pub(crate) fn write_file(
        &mut self,
        bus: &mut impl Bus,
        resolved: Option<u8>,
        value: u8,
    ) -> (bool, bool) {
        let Some(addr) = resolved else {
            // Indirect write to INDF is a no-op (DS30453 Section 4.8).
            return (false, false);
        };
        let low = addr & 0x1F;
        match low {
            reg::INDF => (false, false),
            reg::TMR0 => {
                self.tmr0 = value;
                if (self.option & option::PSA) == 0 {
                    self.prescaler = 0;
                }
                self.tmr0_inhibit = 2;
                (false, true)
            }
            reg::PCL => {
                // Writing PCL clears PC<8> and loads PA1:PA0 into PC<10:9> (DS30453 Section 4.5).
                let page = u16::from((self.status >> 5) & 0x03) << 9;
                self.pc = (page | u16::from(value)) & self.variant.pc_mask();
                (true, false)
            }
            reg::STATUS => {
                // /TO (bit 4) and /PD (bit 3) are read-only and cannot be written by software.
                self.status = (self.status & !status::WRITABLE) | (value & status::WRITABLE);
                (false, false)
            }
            reg::FSR => {
                self.fsr = value | self.variant.fsr_fixed_bits();
                (false, false)
            }
            reg::PORTA => {
                self.port_a = value & 0x0F;
                if (!self.tris_a & 0x0F) != 0 {
                    bus.write_port_a(self.port_a_output());
                }
                (false, false)
            }
            reg::PORTB => {
                self.port_b = value;
                if !self.tris_b != 0 {
                    bus.write_port_b(self.port_b_output());
                }
                (false, false)
            }
            reg::PORTC if self.variant.has_port_c() => {
                self.port_c = value;
                if !self.tris_c != 0 {
                    bus.write_port_c(self.port_c_output());
                }
                (false, false)
            }
            _ => {
                self.write_ram(addr, value);
                (false, false)
            }
        }
    }

    /// Pushes `self.pc` onto the 2-level hardware call stack (`stack[1] = stack[0]`,
    /// `stack[0] = pc`).
    #[inline(always)]
    pub(crate) fn push_stack(&mut self, addr: u16) {
        self.stack[1] = self.stack[0];
        self.stack[0] = addr & self.variant.pc_mask();
    }

    /// Pops the top entry from the 2-level hardware call stack (`ret = stack[0]`,
    /// `stack[0] = stack[1]`).
    #[inline(always)]
    pub(crate) fn pop_stack(&mut self) -> u16 {
        let ret = self.stack[0] & self.variant.pc_mask();
        self.stack[0] = self.stack[1];
        ret
    }
}
