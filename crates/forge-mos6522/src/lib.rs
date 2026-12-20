//! The MOS Technology 6522 Versatile Interface Adapter (VIA).
//!
//! Two ports of eight lines, each with two lines for handshakes, two timers of 16 bits, a shift
//! register, and flags that interrupt. [`Via::tick`] counts cycles of the bus clock; a machine calls it
//! before each access and whenever it looks at an output.
//!
//! Source (facts only): MOS Technology, *MCS6522 Versatile Interface Adapter* data sheet, 1977. The
//! shift register's clock is counted for the modes that the bus clock or timer 2 drives; its data
//! comes from and goes to the `CB2` line.
//!
//! ```
//! use forge_mos6522::Via;
//!
//! let mut via = Via::new();
//! via.write(14, 0xC0); // timer 1 interrupts
//! via.write(4, 10);
//! via.write(5, 0);
//! via.tick(11);
//! assert!(!via.irq());
//! via.tick(1);
//! assert!(via.irq());
//! via.read(4);
//! assert!(!via.irq());
//! ```
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// The interrupt flags, from bit 0.
mod flag {
    pub const CA2: u8 = 0x01;
    pub const CA1: u8 = 0x02;
    pub const SHIFT: u8 = 0x04;
    pub const CB2: u8 = 0x08;
    pub const CB1: u8 = 0x10;
    pub const T2: u8 = 0x20;
    pub const T1: u8 = 0x40;
}

/// One port with its two handshake lines.
#[derive(Clone, Copy, Debug)]
struct Port {
    out: u8,
    direction: u8,
    pins: u8,
    /// The pins when `C1` was last active, which a read gives while its flag is set.
    latch: u8,
    c1: bool,
    c2: bool,
    /// The level that the chip gives `C2`, and whether a pulse of one cycle ends with the next one.
    c2_out: bool,
    pulse: bool,
}

impl Port {
    const fn new() -> Self {
        Self {
            out: 0,
            direction: 0,
            pins: 0xFF,
            latch: 0xFF,
            c1: true,
            c2: true,
            c2_out: true,
            pulse: false,
        }
    }

    const fn lines(&self) -> u8 {
        self.out & self.direction | !self.direction
    }
}

impl Stateful for Port {
    fn state(&mut self, io: &mut StateIo) {
        self.out.state(io);
        self.direction.state(io);
        self.pins.state(io);
        self.latch.state(io);
        self.c1.state(io);
        self.c2.state(io);
        self.c2_out.state(io);
        self.pulse.state(io);
    }
}

/// A 6522.
#[derive(Clone, Debug)]
pub struct Via {
    a: Port,
    b: Port,
    /// Each timer as the next cycle finds it, plus one; below zero once it ran out.
    t1: i32,
    t1_latch: u16,
    t1_armed: bool,
    /// Timer 1's output on `PB7`.
    pb7: bool,
    t2: i32,
    t2_low: u8,
    t2_armed: bool,
    shift: u8,
    /// Bits still to shift, and cycles until the next one.
    bits: u8,
    until: u32,
    /// The auxiliary and the peripheral control register.
    acr: u8,
    pcr: u8,
    flags: u8,
    enabled: u8,
}

impl Default for Via {
    fn default() -> Self {
        Self::new()
    }
}

impl Via {
    /// A chip after reset, with every input line high.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            a: Port::new(),
            b: Port::new(),
            t1: 0xFFFF,
            t1_latch: 0xFFFF,
            t1_armed: false,
            pb7: true,
            t2: 0xFFFF,
            t2_low: 0xFF,
            t2_armed: false,
            shift: 0,
            bits: 0,
            until: 0,
            acr: 0,
            pcr: 0,
            flags: 0,
            enabled: 0,
        }
    }

    /// The reset pin: every register but the timers and the shift register is cleared.
    pub fn reset(&mut self) {
        for p in [&mut self.a, &mut self.b] {
            (p.out, p.direction, p.c2_out, p.pulse) = (0, 0, true, false);
        }
        (self.t1_armed, self.t2_armed, self.pb7, self.bits) = (false, false, true, 0);
        (self.acr, self.pcr, self.flags, self.enabled) = (0, 0, 0, 0);
    }

    /// The interrupt line, true while it is active (low on the pin).
    #[must_use]
    pub const fn irq(&self) -> bool {
        self.flags & self.enabled & 0x7F != 0
    }

    /// Cycles after which a timer could change a flag; the chip does nothing by itself before.
    #[must_use]
    pub fn quiet(&self) -> u32 {
        let mut n = u32::MAX;
        if self.t1_armed || self.acr & 0x40 != 0 {
            n = n.min((self.t1 + 1).max(1) as u32);
        }
        if self.t2_armed && self.acr & 0x20 == 0 {
            n = n.min((self.t2 + 1).max(1) as u32);
        }
        if self.bits != 0 {
            n = n.min(self.until.max(1));
        }
        n
    }

    /// Counts `cycles` of the bus clock.
    pub fn tick(&mut self, cycles: u32) {
        if cycles == 0 {
            return;
        }
        for p in [&mut self.a, &mut self.b] {
            if std::mem::take(&mut p.pulse) {
                p.c2_out = true;
            }
        }
        self.tick_t1(cycles);
        if self.acr & 0x20 == 0 {
            self.t2 -= cycles.min(0x7FFF_0000) as i32;
            if self.t2 < 0 {
                if std::mem::take(&mut self.t2_armed) {
                    self.flags |= flag::T2;
                }
                self.t2 = self.t2.rem_euclid(0x1_0000);
            }
        }
        self.tick_shift(cycles);
    }

    fn tick_t1(&mut self, cycles: u32) {
        let mut left = i64::from(cycles);
        while left > i64::from(self.t1) {
            // It reads $FFFF for a cycle.
            left -= i64::from(self.t1) + 1;
            if self.acr & 0x40 != 0 {
                self.flags |= flag::T1;
                self.pb7 = !self.pb7;
                // The next cycle loads the latch.
                self.t1 = i32::from(self.t1_latch) + 1;
                if left == 0 {
                    return;
                }
                // Many whole periods at once.
                let period = i64::from(self.t1) + 1;
                let whole = left / period;
                if whole > 1 {
                    self.pb7 ^= whole & 1 != 0;
                    left -= whole * period;
                }
            } else {
                if std::mem::take(&mut self.t1_armed) {
                    self.flags |= flag::T1;
                    self.pb7 = true;
                }
                self.t1 = 0xFFFF;
            }
        }
        self.t1 -= left as i32;
    }

    fn tick_shift(&mut self, mut cycles: u32) {
        while self.bits != 0 && cycles >= self.until {
            cycles -= self.until;
            self.until = self.shift_period();
            let way = self.acr & 0x10 != 0;
            let into = if way { self.shift >> 7 != 0 } else { self.b.c2 };
            if way {
                self.b.c2_out = into;
            }
            self.shift = self.shift << 1 | u8::from(into);
            // Mode 4 goes round for ever.
            if self.acr >> 2 & 7 != 4 {
                self.bits -= 1;
                if self.bits == 0 {
                    self.flags |= flag::SHIFT;
                }
            }
        }
        self.until -= cycles.min(self.until);
    }

    /// Cycles for a bit: two of the bus clock, or two runs of timer 2's low half.
    const fn shift_period(&self) -> u32 {
        if matches!(self.acr >> 2 & 7, 2 | 6) { 2 } else { 2 * (self.t2_low as u32 + 2) }
    }

    fn start_shift(&mut self) {
        self.flags &= !flag::SHIFT;
        // Nothing clocks modes 0, 3 and 7 from inside.
        if !matches!(self.acr >> 2 & 7, 0 | 3 | 7) {
            self.bits = 8;
            self.until = self.shift_period();
        }
    }

    /// A read or write of a port's data register answers its handshake lines.
    fn touch(&mut self, b: bool, writes: bool) {
        let control = if b { self.pcr >> 4 } else { self.pcr };
        let (one, two) = if b { (flag::CB1, flag::CB2) } else { (flag::CA1, flag::CA2) };
        self.flags &= !one;
        // An independent input keeps its flag.
        if control & 0x0A != 0x02 {
            self.flags &= !two;
        }
        let port = if b { &mut self.b } else { &mut self.a };
        // Port B only answers writes.
        if b && !writes {
            return;
        }
        match control >> 1 & 7 {
            4 => port.c2_out = false,
            5 => (port.c2_out, port.pulse) = (false, true),
            _ => {}
        }
    }

    /// Reads register `register` (its low four bits).
    pub fn read(&mut self, register: u8) -> u8 {
        match register & 15 {
            0 => {
                let held = self.acr & 2 != 0 && self.flags & flag::CB1 != 0;
                let pins = if held { self.b.latch } else { self.b.pins };
                let d = self.b.direction;
                let mut value = self.b.out & d | pins & !d;
                if self.acr & 0x80 != 0 {
                    value = value & 0x7F | u8::from(self.pb7) << 7;
                }
                self.touch(true, false);
                value
            }
            n @ (1 | 15) => {
                let held = self.acr & 1 != 0 && self.flags & flag::CA1 != 0;
                let pins = if held { self.a.latch } else { self.a.pins };
                if n == 1 {
                    self.touch(false, false);
                }
                // Port A's pins are read as they are: an output that nothing pulls is its register.
                let d = self.a.direction;
                self.a.out & d | pins & !d
            }
            2 => self.b.direction,
            3 => self.a.direction,
            4 => {
                self.flags &= !flag::T1;
                self.t1 as u8
            }
            5 => (self.t1 >> 8) as u8,
            6 => self.t1_latch as u8,
            7 => (self.t1_latch >> 8) as u8,
            8 => {
                self.flags &= !flag::T2;
                self.t2 as u8
            }
            9 => (self.t2 >> 8) as u8,
            10 => {
                let value = self.shift;
                self.start_shift();
                value
            }
            11 => self.acr,
            12 => self.pcr,
            13 => self.flags & 0x7F | u8::from(self.irq()) << 7,
            _ => self.enabled | 0x80,
        }
    }

    /// Writes register `register` (its low four bits).
    pub fn write(&mut self, register: u8, value: u8) {
        match register & 15 {
            0 => {
                self.b.out = value;
                self.touch(true, true);
            }
            1 => {
                self.a.out = value;
                self.touch(false, true);
            }
            15 => self.a.out = value,
            2 => self.b.direction = value,
            3 => self.a.direction = value,
            4 | 6 => self.t1_latch = self.t1_latch & 0xFF00 | u16::from(value),
            5 => {
                self.t1_latch = self.t1_latch & 0xFF | u16::from(value) << 8;
                self.t1 = i32::from(self.t1_latch) + 1;
                self.t1_armed = true;
                self.flags &= !flag::T1;
                self.pb7 = false;
            }
            7 => {
                self.t1_latch = self.t1_latch & 0xFF | u16::from(value) << 8;
                self.flags &= !flag::T1;
            }
            8 => self.t2_low = value,
            9 => {
                self.t2 = i32::from(value) << 8 | i32::from(self.t2_low);
                self.t2 += i32::from(self.acr & 0x20 == 0);
                self.t2_armed = true;
                self.flags &= !flag::T2;
            }
            10 => {
                self.shift = value;
                self.start_shift();
            }
            11 => {
                self.acr = value;
                if matches!(value >> 2 & 7, 0 | 3 | 7) {
                    self.bits = 0;
                } else if value >> 2 & 7 == 4 {
                    (self.bits, self.until) = (8, self.shift_period());
                }
            }
            12 => {
                self.pcr = value;
                for (port, control) in [(&mut self.a, value), (&mut self.b, value >> 4)] {
                    // The line is an input, answers accesses, or is held.
                    port.c2_out = control >> 1 & 7 != 6;
                    port.pulse = false;
                }
            }
            13 => self.flags &= !value,
            _ => {
                if value & 0x80 != 0 {
                    self.enabled |= value & 0x7F;
                } else {
                    self.enabled &= !value;
                }
            }
        }
    }

    /// What port A drives; its inputs are high.
    #[must_use]
    pub const fn port_a(&self) -> u8 {
        self.a.lines()
    }

    /// What port B drives; its inputs are high.
    #[must_use]
    pub const fn port_b(&self) -> u8 {
        if self.acr & 0x80 != 0 {
            self.b.lines() & 0x7F | (self.pb7 as u8) << 7
        } else {
            self.b.lines()
        }
    }

    /// The level that the chip gives `CA2`; high while it is an input.
    #[must_use]
    pub const fn ca2(&self) -> bool {
        self.a.c2_out
    }

    /// The level that the chip gives `CB2`; high while it is an input.
    #[must_use]
    pub const fn cb2(&self) -> bool {
        self.b.c2_out
    }

    /// The levels on port A's pins.
    pub const fn set_port_a(&mut self, pins: u8) {
        self.a.pins = pins;
    }

    /// The levels on port B's pins. Timer 2 can count how often `PB6` falls.
    pub fn set_port_b(&mut self, pins: u8) {
        let fell = self.b.pins & !pins & 0x40 != 0;
        self.b.pins = pins;
        if fell && self.acr & 0x20 != 0 {
            self.t2 -= 1;
            if self.t2 == 0 && std::mem::take(&mut self.t2_armed) {
                self.flags |= flag::T2;
            }
            self.t2 = self.t2.rem_euclid(0x1_0000);
        }
    }

    fn set_c1(&mut self, b: bool, high: bool) {
        let control = if b { self.pcr >> 4 } else { self.pcr };
        let port = if b { &mut self.b } else { &mut self.a };
        let was = std::mem::replace(&mut port.c1, high);
        if was != high && high == (control & 1 != 0) {
            port.latch = port.pins;
            self.flags |= if b { flag::CB1 } else { flag::CA1 };
            // The other side answered.
            if control >> 1 & 7 == 4 {
                port.c2_out = true;
            }
        }
    }

    fn set_c2(&mut self, b: bool, high: bool) {
        let control = if b { self.pcr >> 4 } else { self.pcr };
        let port = if b { &mut self.b } else { &mut self.a };
        let was = std::mem::replace(&mut port.c2, high);
        if was != high && control & 8 == 0 && high == (control & 4 != 0) {
            self.flags |= if b { flag::CB2 } else { flag::CA2 };
        }
    }

    /// The level on `CA1`.
    pub fn set_ca1(&mut self, high: bool) {
        self.set_c1(false, high);
    }

    /// The level on `CA2` from outside.
    pub fn set_ca2(&mut self, high: bool) {
        self.set_c2(false, high);
    }

    /// The level on `CB1`.
    pub fn set_cb1(&mut self, high: bool) {
        self.set_c1(true, high);
    }

    /// The level on `CB2` from outside.
    pub fn set_cb2(&mut self, high: bool) {
        self.set_c2(true, high);
    }
}

impl Stateful for Via {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"6522", 1, |io, _| {
            self.a.state(io);
            self.b.state(io);
            self.t1.state(io);
            self.t1_latch.state(io);
            self.t1_armed.state(io);
            self.pb7.state(io);
            self.t2.state(io);
            self.t2_low.state(io);
            self.t2_armed.state(io);
            self.shift.state(io);
            self.bits.state(io);
            self.until.state(io);
            self.acr.state(io);
            self.pcr.state(io);
            self.flags.state(io);
            self.enabled.state(io);
            if io.loading() {
                self.t1 = self.t1.clamp(0, 0x1_0000);
                self.t2 = self.t2.clamp(0, 0x1_0000);
                self.bits = self.bits.min(8);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_1_runs_again_by_itself_every_n_plus_2_cycles() {
        let mut via = Via::new();
        via.write(14, 0xC0);
        via.write(11, 0xC0);
        via.write(4, 8);
        via.write(5, 0);
        let mut at = Vec::new();
        for cycle in 1..=40 {
            via.tick(1);
            if via.irq() {
                at.push(cycle);
                via.read(4);
            }
        }
        assert_eq!(at, [10, 20, 30, 40]);
    }

    #[test]
    fn many_cycles_at_once_are_the_same_as_one_by_one() {
        for mode in [0x00, 0x40, 0xC0] {
            for n in [1, 9, 10, 11, 57, 400, 70_000] {
                let mut one = Via::new();
                one.write(11, mode | 0x18);
                one.write(4, 8);
                one.write(8, 50);
                one.write(5, 0);
                one.write(9, 0);
                one.write(10, 0xA5);
                let mut many = one.clone();
                for _ in 0..n {
                    one.tick(1);
                }
                many.tick(n);
                assert_eq!(format!("{one:?}"), format!("{many:?}"), "{mode:02X} {n}");
            }
        }
    }

    #[test]
    fn timer_2_counts_how_often_pb6_falls() {
        let mut via = Via::new();
        via.write(14, 0xA0);
        via.write(11, 0x20);
        via.write(8, 3);
        via.write(9, 0);
        for n in 1..=3 {
            via.tick(100);
            assert!(!via.irq());
            via.set_port_b(0xBF);
            assert_eq!(via.irq(), n == 3);
            via.set_port_b(0xFF);
        }
    }

    #[test]
    fn ca1_sets_its_flag_at_the_chosen_edge_and_a_read_of_port_a_clears_it() {
        let mut via = Via::new();
        via.write(14, 0x82);
        via.write(12, 0x01);
        via.set_ca1(false);
        assert!(!via.irq());
        via.set_ca1(true);
        assert!(via.irq());
        via.read(1);
        assert!(!via.irq());
    }

    #[test]
    fn a_write_to_port_a_gives_ca2_a_pulse_of_a_cycle() {
        let mut via = Via::new();
        via.write(12, 0x0A);
        assert!(via.ca2());
        via.write(1, 0x55);
        assert!(!via.ca2());
        via.tick(1);
        assert!(via.ca2());
    }

    #[test]
    fn eight_bits_shifted_with_the_bus_clock_take_sixteen_cycles() {
        let mut via = Via::new();
        via.write(14, 0x84);
        via.write(11, 0x18);
        via.write(10, 0xF0);
        via.tick(15);
        assert!(!via.irq());
        via.tick(1);
        assert!(via.irq());
        assert_eq!(via.read(10), 0xF0);
    }
}
