//! The MOS Technology 6522 Versatile Interface Adapter (VIA).
//!
//! Two ports of eight lines, each with two lines for handshakes, two timers of 16 bits, a shift
//! register, and flags that interrupt. [`Via::tick`] counts cycles of the bus clock, as many at once as
//! there are; a machine calls it before each access and whenever it looks at an output.
//! [`Via::cycles_to_irq`] says how far a processor can run ahead of the chip.
//!
//! Sources (facts only): MOS Technology, *MCS6522 Versatile Interface Adapter* (preliminary data sheet,
//! 1977), and Synertek, *SY6522/SY6522A* data sheet: the registers, the handshakes, the timers' N + 1.5
//! and N + 2 cycles, and the eight modes of the shift register.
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

mod state;
#[cfg(test)]
mod tests;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

    /// What the chip drives; its inputs are high.
    const fn lines(&self) -> u8 {
        self.out & self.direction | !self.direction
    }

    /// The outputs' register, and `pins` for the inputs.
    const fn levels(&self, pins: u8) -> u8 {
        self.out & self.direction | pins & !self.direction
    }
}

/// A 6522.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Via {
    a: Port,
    b: Port,
    /// Each timer's count, and whether the next cycle loads it, which it does not count.
    t1: u16,
    t1_load: bool,
    t1_latch: u16,
    t1_armed: bool,
    /// Timer 1's output on `PB7`.
    pb7: bool,
    t2: u16,
    t2_load: bool,
    t2_low: u8,
    t2_armed: bool,
    shift: u8,
    /// Bits still to shift, cycles until the shift clock's next edge, and the levels of `CB1` and
    /// `CB2` as the shift register drives them.
    bits: u8,
    until: u32,
    clock: bool,
    data: bool,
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
            t1_load: false,
            t1_latch: 0xFFFF,
            t1_armed: false,
            pb7: true,
            t2: 0xFFFF,
            t2_load: false,
            t2_low: 0xFF,
            t2_armed: false,
            shift: 0,
            bits: 0,
            until: 0,
            clock: true,
            data: true,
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
        (self.clock, self.data) = (true, true);
    }

    /// The interrupt line, true while it is active (low on the pin).
    #[inline]
    #[must_use]
    pub const fn irq(&self) -> bool {
        self.flags & self.enabled & 0x7F != 0
    }

    /// Cycles until a timer or the shift register can first interrupt when nobody touches the chip;
    /// `u32::MAX` when none can.
    #[must_use]
    pub fn cycles_to_irq(&self) -> u32 {
        let mut n = u32::MAX;
        if self.enabled & flag::T1 != 0 && (self.t1_armed || self.acr & 0x40 != 0) {
            n = if self.t1_load { u32::from(self.t1_latch) + 2 } else { u32::from(self.t1) + 1 };
        }
        if self.enabled & flag::T2 != 0 && self.t2_armed && self.acr & 0x20 == 0 {
            n = n.min(u32::from(self.t2) + 1 + u32::from(self.t2_load));
        }
        if self.enabled & flag::SHIFT != 0 && self.shifting() && self.bits > 0 && self.mode() != 4 {
            // A bit ends with the clock's rise.
            let edges = u32::from(self.bits) * 2 - u32::from(!self.clock);
            n = n.min(self.until + (edges - 1) * self.half_bit());
        }
        n.max(1)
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
        let counted = cycles - u32::from(std::mem::take(&mut self.t2_load));
        if self.acr & 0x20 == 0 {
            if counted > u32::from(self.t2) && std::mem::take(&mut self.t2_armed) {
                self.flags |= flag::T2;
            }
            self.t2 = self.t2.wrapping_sub(counted as u16);
        }
        if self.shifting() {
            self.tick_shift(cycles);
        }
    }

    fn tick_t1(&mut self, mut left: u32) {
        loop {
            if self.t1_load {
                // Many whole periods at once.
                let period = u32::from(self.t1_latch) + 2;
                if self.acr & 0x40 != 0 && left > period {
                    let whole = (left - 1) / period;
                    self.flags |= flag::T1;
                    self.pb7 ^= whole & 1 != 0;
                    left -= whole * period;
                }
                (self.t1, self.t1_load) = (self.t1_latch, false);
                left -= 1;
            }
            let count = u32::from(self.t1);
            if left <= count {
                self.t1 -= left as u16;
                return;
            }
            // It stands at $FFFF for a cycle.
            left -= count + 1;
            self.t1 = 0xFFFF;
            if self.acr & 0x40 != 0 {
                self.flags |= flag::T1;
                self.pb7 = !self.pb7;
                self.t1_load = true;
            } else if std::mem::take(&mut self.t1_armed) {
                self.flags |= flag::T1;
                self.pb7 = true;
            }
            if left == 0 {
                return;
            }
        }
    }

    /// The shift register's mode.
    const fn mode(&self) -> u8 {
        self.acr >> 2 & 7
    }

    /// Whether the chip itself clocks the shift register now.
    const fn shifting(&self) -> bool {
        match self.mode() {
            4 => true,
            1 | 2 | 5 | 6 => self.bits > 0,
            _ => false,
        }
    }

    /// Cycles between two edges of the shift clock: one, or a run of timer 2's low half.
    const fn half_bit(&self) -> u32 {
        if matches!(self.mode(), 2 | 6) { 1 } else { self.t2_low as u32 + 2 }
    }

    fn start_shift(&mut self) {
        self.flags &= !flag::SHIFT;
        (self.bits, self.until, self.clock) = (8, self.half_bit() + 1, true);
    }

    fn tick_shift(&mut self, mut cycles: u32) {
        while self.shifting() && cycles >= self.until {
            cycles -= self.until;
            self.until = self.half_bit();
            self.clock = !self.clock;
            self.shift_edge(self.clock);
        }
        if self.shifting() {
            self.until -= cycles;
        }
    }

    /// An edge of the shift clock: the falling one puts a bit out, the rising one takes one in.
    fn shift_edge(&mut self, high: bool) {
        let out = self.acr & 0x10 != 0;
        if !high {
            if out {
                self.data = self.shift & 0x80 != 0;
                self.shift = self.shift.rotate_left(1);
            }
            return;
        }
        if !out {
            self.shift = self.shift << 1 | u8::from(self.b.c2);
        }
        match self.mode() {
            // It goes round for ever.
            4 => return,
            // A clock from outside goes on, and every eighth pulse is told.
            3 | 7 if self.bits == 0 => self.bits = 8,
            _ => {}
        }
        self.bits = self.bits.saturating_sub(1);
        if self.bits == 0 {
            self.flags |= flag::SHIFT;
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
                let mut value = self.b.levels(pins);
                if self.acr & 0x80 != 0 {
                    value = value & 0x7F | u8::from(self.pb7) << 7;
                }
                self.touch(true, false);
                value
            }
            n @ (1 | 15) => {
                let held = self.acr & 1 != 0 && self.flags & flag::CA1 != 0;
                // Port A gives its pins, and nothing pulls an output off its register here.
                let value = if held { self.a.latch } else { self.a.levels(self.a.pins) };
                if n == 1 {
                    self.touch(false, false);
                }
                value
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
                (self.t1_load, self.t1_armed) = (true, true);
                self.flags &= !flag::T1;
                self.pb7 = false;
            }
            7 => {
                self.t1_latch = self.t1_latch & 0xFF | u16::from(value) << 8;
                self.flags &= !flag::T1;
            }
            8 => self.t2_low = value,
            9 => {
                self.t2 = u16::from_be_bytes([value, self.t2_low]);
                (self.t2_load, self.t2_armed) = (true, true);
                self.flags &= !flag::T2;
            }
            10 => {
                self.shift = value;
                self.start_shift();
            }
            11 => {
                let was = self.mode();
                self.acr = value;
                if self.mode() != was {
                    (self.bits, self.until, self.clock) = (0, self.half_bit(), true);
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
        match self.mode() {
            0 => self.b.c2_out,
            4.. => self.data,
            _ => true,
        }
    }

    /// The level that the chip gives `CB1`: the shift register's clock, when it makes one.
    #[must_use]
    pub const fn cb1(&self) -> bool {
        self.clock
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
            self.t2 = self.t2.wrapping_sub(1);
            if self.t2 == 0 && std::mem::take(&mut self.t2_armed) {
                self.flags |= flag::T2;
            }
        }
    }

    fn set_c1(&mut self, b: bool, high: bool) {
        let control = if b { self.pcr >> 4 } else { self.pcr };
        let port = if b { &mut self.b } else { &mut self.a };
        let was = std::mem::replace(&mut port.c1, high);
        if was != high && high == (control & 1 != 0) {
            port.latch = port.levels(port.pins);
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

    /// The level on `CB1`, which is the shift register's clock in two of its modes.
    pub fn set_cb1(&mut self, high: bool) {
        if high != self.b.c1 && matches!(self.mode(), 3 | 7) {
            self.shift_edge(high);
        }
        self.set_c1(true, high);
    }

    /// The level on `CB2` from outside.
    pub fn set_cb2(&mut self, high: bool) {
        self.set_c2(true, high);
    }
}
