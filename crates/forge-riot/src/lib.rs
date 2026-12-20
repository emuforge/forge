//! The MOS Technology 6532 RIOT (RAM-I/O-Timer): 128 bytes of static RAM, two 8-bit bidirectional
//! I/O ports (`PORTA`, `PORTB`), PA7 edge detection, and a programmable interval timer.
//!
//! It knows no console: a machine maps its RAM (`$00..$7F` when `/RS` is low) and registers
//! (`$00..$1F` when `/RS` is high), provides external pin levels via [`Riot::set_port_a_in`] and
//! [`Riot::set_port_b_in`], and steps the timer with [`Riot::tick`].
//!
//! # What it rests on
//!
//! - MOS Technology, *MCS6532 RAM-I/O-Timer (RIOT)* data sheet (1976): register decoding on A0–A4,
//!   interval prescalers (1, 8, 64, 1024), immediate first-cycle decrement and `/1` counting after
//!   underflow, PA7 edge detection, and interrupt flag clearing.
//! - Steve Wright, *Stella Programmer's Guide* (1979), for Atari 2600 RIOT timer usage (facts only).
#![forbid(unsafe_code)]

mod state;
#[cfg(test)]
mod tests;

/// Prescaler intervals selected by address bits A1:A0 when writing to the timer (MCS6532 data
/// sheet, "Interval Timer").
const PRESCALERS: [u16; 4] = [1, 8, 64, 1024];

/// A MOS 6532 RIOT chip: 128 bytes of RAM, two 8-bit I/O ports, PA7 edge detector, and timer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Riot {
    /// 128 bytes of internal static RAM.
    pub ram: [u8; 128],
    /// Port A output latch (`DRA`).
    pub port_a_out: u8,
    /// Port A data direction register (`DDRA`: 1 = output, 0 = input).
    pub ddr_a: u8,
    /// External levels applied to Port A pins (1 = high, 0 = low).
    pub port_a_in: u8,
    /// Port B output latch (`DRB`).
    pub port_b_out: u8,
    /// Port B data direction register (`DDRB`: 1 = output, 0 = input).
    pub ddr_b: u8,
    /// External levels applied to Port B pins (1 = high, 0 = low).
    pub port_b_in: u8,

    /// Current 8-bit interval timer value (`INTIM`).
    timer: u8,
    /// Active prescaler interval: 1, 8, 64, or 1024.
    prescaler: u16,
    /// Clocks remaining until the next decrement (`1..=prescaler`).
    sub: u16,
    /// True once the timer has wrapped `0 -> $FF`; while set, the timer decrements by 1 every
    /// clock until a new timer interval is written.
    underflowed: bool,
    /// True only on the exact cycle the `0 -> $FF` underflow occurred; reading `INTIM` on that
    /// cycle does not clear `timer_irq_flag` (MCS6532 hardware quirk).
    underflow_this_cycle: bool,
    /// Latched timer interrupt flag (bit 7 of `INSTAT`).
    timer_irq_flag: bool,
    /// Whether timer interrupts drive `/IRQ` (selected by A3 on timer writes / `INTIM` reads).
    timer_irq_enable: bool,

    /// PA7 positive edge select (`true` = rising edge, `false` = falling edge).
    pa7_positive_edge: bool,
    /// Whether PA7 edge interrupts drive `/IRQ`.
    pa7_irq_enable: bool,
    /// Latched PA7 edge interrupt flag (bit 6 of `INSTAT`).
    pa7_irq_flag: bool,
    /// Previous sampled level of Port A bit 7 for edge detection.
    pa7_prev: bool,
}

impl Default for Riot {
    fn default() -> Self {
        Self::new()
    }
}

impl Riot {
    /// Creates a RIOT at power on: RAM cleared, ports set to inputs (external pins high), and
    /// interval timer starting in `T1024T` mode from `3` with interrupts disabled.
    ///
    /// Initial RAM and timer state on real 6532 silicon are uninitialized at power-on; starting in
    /// `T1024T` with a small non-zero count is deterministic and ensures games that poll `INTIM == 0`
    /// or `INSTAT` bit 7 on frame 0 before their first `TIMxT` write (e.g. *Pitfall II*, *Miner 2049er*)
    /// observe both `0` and underflow within the first frame.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ram: [0; 128],
            port_a_out: 0,
            ddr_a: 0,
            port_a_in: 0xFF,
            port_b_out: 0,
            ddr_b: 0,
            port_b_in: 0xFF,
            timer: 10,
            prescaler: 1024,
            sub: 1024,
            underflowed: false,
            underflow_this_cycle: false,
            timer_irq_flag: false,
            timer_irq_enable: false,
            pa7_positive_edge: false,
            pa7_irq_enable: false,
            pa7_irq_flag: false,
            pa7_prev: true,
        }
    }

    /// Resets the I/O registers and interrupt enables (MCS6532 `/RES` clears `DRA`, `DDRA`,
    /// `DRB`, `DDRB`, and disables interrupts; RAM is preserved).
    pub fn reset(&mut self) {
        self.port_a_out = 0;
        self.ddr_a = 0;
        self.port_b_out = 0;
        self.ddr_b = 0;
        self.timer_irq_enable = false;
        self.pa7_irq_enable = false;
        self.pa7_irq_flag = false;
        self.timer_irq_flag = false;
        self.underflow_this_cycle = false;
    }

    /// Updates external input pins on Port A and runs PA7 edge detection.
    #[inline]
    pub fn set_port_a_in(&mut self, value: u8) {
        self.port_a_in = value;
        self.check_pa7_edge();
    }

    /// Updates external input pins on Port B.
    #[inline]
    pub fn set_port_b_in(&mut self, value: u8) {
        self.port_b_in = value;
    }

    /// Effective logic levels on Port A pins: output latch where `DDRA` is 1, external input where
    /// `DDRA` is 0.
    #[inline]
    #[must_use]
    pub fn port_a_pins(&self) -> u8 {
        (self.port_a_out & self.ddr_a) | (self.port_a_in & !self.ddr_a)
    }

    /// Effective logic levels on Port B pins: output latch where `DDRB` is 1, external input where
    /// `DDRB` is 0.
    #[inline]
    #[must_use]
    pub fn port_b_pins(&self) -> u8 {
        (self.port_b_out & self.ddr_b) | (self.port_b_in & !self.ddr_b)
    }

    /// Whether the RIOT is currently asserting `/IRQ` (active low on hardware -> `true` here).
    #[inline]
    #[must_use]
    pub fn irq(&self) -> bool {
        (self.timer_irq_flag && self.timer_irq_enable) || (self.pa7_irq_flag && self.pa7_irq_enable)
    }

    /// Current 8-bit timer counter without side effects (for inspection and tests).
    #[inline]
    #[must_use]
    pub fn timer_value(&self) -> u8 {
        self.timer
    }

    /// Current interrupt flag byte (`bit 7` = timer, `bit 6` = PA7) without side effects.
    #[inline]
    #[must_use]
    pub fn interrupt_flags(&self) -> u8 {
        (u8::from(self.timer_irq_flag) << 7) | (u8::from(self.pa7_irq_flag) << 6)
    }

    /// Reads a byte from internal 128-byte RAM (`address & 0x7F`).
    #[inline]
    #[must_use]
    pub fn read_ram(&self, address: u16) -> u8 {
        self.ram[usize::from(address & 0x7F)]
    }

    /// Writes a byte to internal 128-byte RAM (`address & 0x7F`).
    #[inline]
    pub fn write_ram(&mut self, address: u16, value: u8) {
        self.ram[usize::from(address & 0x7F)] = value;
    }

    /// Reads an I/O or timer register (MCS6532 data sheet, Table 1, `/RS = 1`, `A0..A4`).
    ///
    /// - `A2 == 0`: `0` = `SWCHA` (`PORTA`), `1` = `SWACNT` (`DDRA`), `2` = `SWCHB` (`PORTB`),
    ///   `3` = `SWBCNT` (`DDRB`).
    /// - `A2 == 1, A0 == 0`: read `INTIM`, set timer IRQ enable from `A3`, and clear the timer
    ///   interrupt flag (unless underflow occurred on this exact cycle).
    /// - `A2 == 1, A0 == 1`: read `INSTAT` (bit 7 = timer flag, bit 6 = PA7 flag) and clear the
    ///   PA7 interrupt flag.
    #[inline]
    pub fn read_reg(&mut self, address: u16) -> u8 {
        if address & 0x04 == 0 {
            match address & 0x03 {
                0 => self.port_a_pins(),
                1 => self.ddr_a,
                2 => self.port_b_pins(),
                _ => self.ddr_b,
            }
        } else if address & 0x01 == 0 {
            self.timer_irq_enable = (address & 0x08) != 0;
            if !self.underflow_this_cycle {
                self.timer_irq_flag = false;
            }
            self.timer
        } else {
            let flags = self.interrupt_flags();
            self.pa7_irq_flag = false;
            flags
        }
    }

    /// Writes an I/O, edge-detect, or timer register (MCS6532 data sheet, Table 1, `/RS = 1`).
    ///
    /// - `A2 == 0`: `0` = `SWCHA`, `1` = `SWACNT`, `2` = `SWCHB`, `3` = `SWBCNT`.
    /// - `A2 == 1, A4 == 0`: PA7 edge detect control (`A0` = positive edge, `A1` = IRQ enable).
    /// - `A2 == 1, A4 == 1`: write timer (`A1:A0` selects prescaler 1/8/64/1024, `A3` = IRQ
    ///   enable). Clears the timer interrupt flag and schedules the first decrement on the next
    ///   clock cycle.
    #[inline]
    pub fn write_reg(&mut self, address: u16, value: u8) {
        if address & 0x04 == 0 {
            match address & 0x03 {
                0 => {
                    self.port_a_out = value;
                    self.check_pa7_edge();
                }
                1 => {
                    self.ddr_a = value;
                    self.check_pa7_edge();
                }
                2 => self.port_b_out = value,
                _ => self.ddr_b = value,
            }
        } else if address & 0x10 == 0 {
            self.pa7_positive_edge = (address & 0x01) != 0;
            self.pa7_irq_enable = (address & 0x02) != 0;
        } else {
            self.timer = value;
            self.prescaler = PRESCALERS[usize::from(address & 0x03)];
            // MCS6532 data sheet: writing TIMxT immediately begins the first decrement on the
            // very next clock cycle, then counts every `prescaler` cycles until `0 -> $FF`.
            self.sub = 1;
            self.underflowed = false;
            self.underflow_this_cycle = false;
            self.timer_irq_flag = false;
            self.timer_irq_enable = (address & 0x08) != 0;
        }
    }

    /// Clocks until the timer next passes from 0 to $FF, the only moment at which the chip raises an
    /// interrupt by itself: [`Riot::tick`] of fewer changes neither flag.
    #[must_use]
    pub fn clocks_to_underflow(&self) -> u32 {
        if self.underflowed {
            u32::from(self.timer) + 1
        } else {
            u32::from(self.sub) + u32::from(self.timer) * u32::from(self.prescaler)
        }
    }

    /// Advances the timer by one CPU clock cycle.
    #[inline(always)]
    pub fn tick_one(&mut self) {
        self.underflow_this_cycle = false;
        if self.underflowed {
            if self.timer == 0 {
                self.timer = 0xFF;
                self.timer_irq_flag = true;
                self.underflow_this_cycle = true;
            } else {
                self.timer -= 1;
            }
            return;
        }
        self.sub -= 1;
        if self.sub == 0 {
            if self.timer == 0 {
                self.timer = 0xFF;
                self.underflowed = true;
                self.timer_irq_flag = true;
                self.underflow_this_cycle = true;
            } else {
                self.timer -= 1;
                self.sub = self.prescaler;
            }
        }
    }

    /// Advances the timer by `cycles` CPU clock cycles in O(1) time, producing the exact same
    /// state as calling [`Riot::tick_one`] `cycles` times.
    #[inline]
    pub fn tick(&mut self, cycles: u32) {
        if cycles == 1 {
            self.tick_one();
            return;
        }
        if cycles == 0 {
            return;
        }
        self.underflow_this_cycle = false;
        if self.underflowed {
            // Check whether `timer` crosses `0 -> $FF` at least once during `cycles` `/1` ticks.
            let to_wrap = u32::from(self.timer) + 1;
            if cycles >= to_wrap {
                self.timer_irq_flag = true;
                let rem = cycles - to_wrap;
                self.underflow_this_cycle = rem.is_multiple_of(256);
            }
            self.timer = self.timer.wrapping_sub(cycles as u8);
            return;
        }
        let sub = u32::from(self.sub);
        if cycles < sub {
            self.sub -= cycles as u16;
            return;
        }
        // Cycles to reach and perform the `0 -> $FF` underflow:
        // `sub` cycles for the first decrement, then `timer * prescaler` cycles for the rest.
        let prescaler = u32::from(self.prescaler);
        let to_underflow = sub + u32::from(self.timer) * prescaler;
        if cycles < to_underflow {
            // Reaches at least one decrement, but does not underflow.
            let after_first = cycles - sub;
            let extra_decs = after_first / prescaler;
            let rem = after_first % prescaler;
            self.timer -= (1 + extra_decs) as u8;
            self.sub = (prescaler - rem) as u16;
        } else {
            // Underflows on cycle `to_underflow`, then decrements at `/1` for the remaining cycles.
            let rem = cycles - to_underflow;
            self.underflowed = true;
            self.timer_irq_flag = true;
            self.underflow_this_cycle = rem.is_multiple_of(256);
            self.sub = 0;
            self.timer = 0xFFu8.wrapping_sub(rem as u8);
        }
    }

    /// Checks Port A bit 7 for a configured edge transition.
    #[inline]
    fn check_pa7_edge(&mut self) {
        let now = (self.port_a_pins() & 0x80) != 0;
        if now != self.pa7_prev && now == self.pa7_positive_edge {
            self.pa7_irq_flag = true;
        }
        self.pa7_prev = now;
    }
}
