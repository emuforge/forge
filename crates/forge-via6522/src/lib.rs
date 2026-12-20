//! The MOS Technology 6522 VIA (Versatile Interface Adapter): two 8-bit ports with two control
//! lines each, two 16-bit timers, a shift register and an interrupt register.
//!
//! It knows no console. A machine puts levels on the input pins ([`Via6522::set_port_a`],
//! [`Via6522::set_ca1`] and so on), reads the output pins ([`Via6522::port_a`], [`Via6522::ca2`]),
//! and runs the clock with [`Via6522::run`], which may take many cycles at once.
//!
//! # What it rests on
//!
//! MOS Technology, *MCS6522 Versatile Interface Adapter* (preliminary data sheet, 1977), and
//! Synertek, *SY6522/SY6522A* data sheet: the register map, the peripheral, auxiliary and
//! interrupt registers, the handshakes, the timers' N + 1.5 and N + 2 cycles, and the eight modes
//! of the shift register.
#![forbid(unsafe_code)]

mod state;
#[cfg(test)]
mod tests;

/// The interrupt flags' bits in `IFR` and `IER`.
pub mod flag {
    /// CA2's edge.
    pub const CA2: u8 = 0x01;
    /// CA1's edge.
    pub const CA1: u8 = 0x02;
    /// Eight shifts are done.
    pub const SR: u8 = 0x04;
    /// CB2's edge.
    pub const CB2: u8 = 0x08;
    /// CB1's edge.
    pub const CB1: u8 = 0x10;
    /// Timer 2 ran out.
    pub const T2: u8 = 0x20;
    /// Timer 1 ran out.
    pub const T1: u8 = 0x40;
}

/// One of the two ports: its registers, its pins and its two control lines.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Port {
    /// The output register and the direction of each pin (1: output).
    out: u8,
    ddr: u8,
    /// What the machine puts on the pins, and what a latched input keeps of it.
    pins: u8,
    latch: u8,
    /// The levels of control line 1 (an input) and of control line 2 as an input.
    c1: bool,
    c2_in: bool,
    /// The level of control line 2 as a handshake or pulse output.
    c2_out: bool,
    /// A pulse ends with the next cycle.
    pulse: bool,
}

impl Port {
    const fn new() -> Self {
        Self {
            out: 0,
            ddr: 0,
            pins: 0xFF,
            latch: 0xFF,
            c1: true,
            c2_in: true,
            c2_out: true,
            pulse: false,
        }
    }

    /// The pins' levels: an undriven input floats high.
    const fn levels(&self) -> u8 {
        self.out & self.ddr | !self.ddr
    }
}

/// A 6522.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Via6522 {
    a: Port,
    b: Port,
    /// The peripheral and auxiliary control registers.
    pcr: u8,
    acr: u8,
    /// The interrupt flags and which of them interrupt.
    ifr: u8,
    ier: u8,
    /// Each timer's counter, its latch, and whether its end sets the flag.
    t1: u16,
    t1_latch: u16,
    t1_armed: bool,
    t2: u16,
    t2_latch: u8,
    t2_armed: bool,
    /// Timer 1's level for PB7.
    pb7: bool,
    /// The shift register, the shifts left, the cycles to the shift clock's next edge, and the
    /// levels of CB1 and CB2 as it drives them.
    sr: u8,
    shifts: u8,
    shift_in: u16,
    shift_clock: bool,
    shift_level: bool,
}

impl Default for Via6522 {
    fn default() -> Self {
        Self::new()
    }
}

/// Cycles until a timer at `count` sets its flag: `count` + 1.5 after it was loaded, seen at the
/// next whole cycle.
const fn cycles_left(count: u16) -> u32 {
    count.wrapping_add(1) as u32 + 1
}

impl Via6522 {
    /// The chip after power on. Its counters, latches and shift register are not defined then, and
    /// start full here.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            a: Port::new(),
            b: Port::new(),
            pcr: 0,
            acr: 0,
            ifr: 0,
            ier: 0,
            t1: 0xFFFF,
            t1_latch: 0xFFFF,
            t1_armed: false,
            t2: 0xFFFF,
            t2_latch: 0xFF,
            t2_armed: false,
            pb7: true,
            sr: 0xFF,
            shifts: 0,
            shift_in: 0,
            shift_clock: true,
            shift_level: true,
        }
    }

    /// `/RES`: clears every register but the timers, their latches and the shift register.
    pub fn reset(&mut self) {
        for p in [&mut self.a, &mut self.b] {
            p.out = 0;
            p.ddr = 0;
            p.c2_out = true;
            p.pulse = false;
        }
        self.pcr = 0;
        self.acr = 0;
        self.ifr = 0;
        self.ier = 0;
        self.t1_armed = false;
        self.t2_armed = false;
        self.pb7 = true;
        self.shifts = 0;
        self.shift_clock = true;
        self.shift_level = true;
    }

    /// Whether `/IRQ` is low.
    #[inline]
    #[must_use]
    pub const fn irq(&self) -> bool {
        self.ifr & self.ier & 0x7F != 0
    }

    /// Port A's pins as the chip drives them (an input reads 1).
    #[must_use]
    pub const fn port_a(&self) -> u8 {
        self.a.levels()
    }

    /// Port B's pins as the chip drives them (an input reads 1).
    #[must_use]
    pub const fn port_b(&self) -> u8 {
        if self.acr & 0x80 != 0 {
            self.b.levels() & 0x7F | (self.pb7 as u8) << 7
        } else {
            self.b.levels()
        }
    }

    /// CA2, as the chip drives it (an input reads 1).
    #[must_use]
    pub const fn ca2(&self) -> bool {
        Self::line2(self.pcr, &self.a)
    }

    /// CB2, as the chip drives it (an input reads 1).
    #[must_use]
    pub const fn cb2(&self) -> bool {
        match self.acr >> 2 & 7 {
            4..=7 => self.shift_level,
            0 => Self::line2(self.pcr >> 4, &self.b),
            _ => true,
        }
    }

    /// CB1, as the chip drives it for the shift register (an input reads 1).
    #[must_use]
    pub const fn cb1(&self) -> bool {
        match self.acr >> 2 & 3 {
            0 if self.acr & 0x10 == 0 => true,
            3 => true,
            _ => self.shift_clock,
        }
    }

    const fn line2(pcr: u8, port: &Port) -> bool {
        match pcr >> 1 & 7 {
            4 | 5 => port.c2_out,
            6 => false,
            _ => true,
        }
    }

    /// Puts levels on port A's pins.
    #[inline]
    pub fn set_port_a(&mut self, pins: u8) {
        self.a.pins = pins;
    }

    /// Puts levels on port B's pins. Timer 2 can count the falling edges of PB6.
    #[inline]
    pub fn set_port_b(&mut self, pins: u8) {
        let fell = self.b.pins & !pins & 0x40 != 0;
        self.b.pins = pins;
        if fell && self.acr & 0x20 != 0 {
            self.count_t2(1);
        }
    }

    /// Puts a level on CA1.
    pub fn set_ca1(&mut self, level: bool) {
        if level != self.a.c1 {
            self.a.c1 = level;
            if level == (self.pcr & 1 != 0) {
                self.ifr |= flag::CA1;
                self.a.latch = self.a.pins;
                if self.pcr >> 1 & 7 == 4 {
                    self.a.c2_out = true;
                }
            }
        }
    }

    /// Puts a level on CB1, which is also the shift register's clock in two of its modes.
    pub fn set_cb1(&mut self, level: bool) {
        if level != self.b.c1 {
            self.b.c1 = level;
            if self.acr >> 2 & 3 == 3 {
                self.shift_edge(level);
            }
            if level == (self.pcr & 0x10 != 0) {
                self.ifr |= flag::CB1;
                self.b.latch = self.b.pins;
                if self.pcr >> 5 & 7 == 4 {
                    self.b.c2_out = true;
                }
            }
        }
    }

    /// Puts a level on CA2, when it is an input.
    pub fn set_ca2(&mut self, level: bool) {
        let mode = self.pcr >> 1 & 7;
        if level != self.a.c2_in {
            self.a.c2_in = level;
            if mode < 4 && level == (mode & 2 != 0) {
                self.ifr |= flag::CA2;
            }
        }
    }

    /// Puts a level on CB2, when it is an input: also what the shift register shifts in.
    pub fn set_cb2(&mut self, level: bool) {
        let mode = self.pcr >> 5 & 7;
        if level != self.b.c2_in {
            self.b.c2_in = level;
            if mode < 4 && level == (mode & 2 != 0) {
                self.ifr |= flag::CB2;
            }
        }
    }

    /// Reads register `reg` (its low four bits).
    pub fn read(&mut self, reg: u8) -> u8 {
        match reg & 15 {
            0 => {
                self.port_flags_b();
                let pins = if self.acr & 2 != 0 && self.ifr_was(flag::CB1) {
                    self.b.latch
                } else {
                    self.b.pins
                };
                self.ifr &= !flag::CB1;
                // An output pin reads its register, whatever is on the pin.
                let v = self.b.out & self.b.ddr | pins & !self.b.ddr;
                if self.acr & 0x80 != 0 { v & 0x7F | u8::from(self.pb7) << 7 } else { v }
            }
            1 => {
                let v = self.port_a_in();
                self.port_flags_a();
                self.handshake_a();
                v
            }
            2 => self.b.ddr,
            3 => self.a.ddr,
            4 => {
                self.ifr &= !flag::T1;
                self.t1 as u8
            }
            5 => (self.t1 >> 8) as u8,
            6 => self.t1_latch as u8,
            7 => (self.t1_latch >> 8) as u8,
            8 => {
                self.ifr &= !flag::T2;
                self.t2 as u8
            }
            9 => (self.t2 >> 8) as u8,
            10 => {
                self.start_shift();
                self.sr
            }
            11 => self.acr,
            12 => self.pcr,
            13 => self.ifr & 0x7F | u8::from(self.irq()) << 7,
            14 => self.ier | 0x80,
            _ => self.port_a_in(),
        }
    }

    /// Writes register `reg` (its low four bits).
    pub fn write(&mut self, reg: u8, v: u8) {
        match reg & 15 {
            0 => {
                self.b.out = v;
                self.port_flags_b();
                self.ifr &= !flag::CB1;
                if matches!(self.pcr >> 5 & 7, 4 | 5) {
                    self.b.c2_out = false;
                    self.b.pulse = self.pcr >> 5 & 1 != 0;
                }
            }
            1 => {
                self.a.out = v;
                self.port_flags_a();
                self.handshake_a();
            }
            2 => self.b.ddr = v,
            3 => self.a.ddr = v,
            4 | 6 => self.t1_latch = self.t1_latch & 0xFF00 | u16::from(v),
            5 => {
                self.t1_latch = self.t1_latch & 0x00FF | u16::from(v) << 8;
                self.t1 = self.t1_latch;
                self.t1_armed = true;
                self.ifr &= !flag::T1;
                self.pb7 = false;
            }
            7 => {
                self.t1_latch = self.t1_latch & 0x00FF | u16::from(v) << 8;
                self.ifr &= !flag::T1;
            }
            8 => self.t2_latch = v,
            9 => {
                self.t2 = u16::from(v) << 8 | u16::from(self.t2_latch);
                self.t2_armed = true;
                self.ifr &= !flag::T2;
            }
            10 => {
                self.sr = v;
                self.start_shift();
            }
            11 => {
                if self.acr & 0x80 == 0 && v & 0x80 != 0 {
                    self.pb7 = !self.t1_armed;
                }
                let mode = v >> 2 & 7;
                if mode != self.acr >> 2 & 7 {
                    self.shifts = 0;
                    self.shift_clock = true;
                }
                self.acr = v;
                if mode == 4 {
                    // Shifts out for ever.
                    self.shift_in = self.shift_period();
                }
            }
            12 => {
                self.pcr = v;
                self.a.c2_out = true;
                self.b.c2_out = true;
            }
            13 => self.ifr &= !(v & 0x7F),
            14 => {
                if v & 0x80 != 0 {
                    self.ier |= v & 0x7F;
                } else {
                    self.ier &= !v;
                }
            }
            _ => self.a.out = v,
        }
    }

    /// Runs `cycles` of the clock.
    pub fn run(&mut self, cycles: u32) {
        if cycles == 0 {
            return;
        }
        for p in [&mut self.a, &mut self.b] {
            if p.pulse {
                p.pulse = false;
                p.c2_out = true;
            }
        }
        self.run_t1(cycles);
        if self.acr & 0x20 == 0 {
            self.count_t2(cycles);
        }
        if self.shifting() {
            self.run_shift(cycles);
        }
    }

    /// How many cycles from now a timer can first pull `/IRQ` if no register is touched;
    /// `u32::MAX` when none may. A machine that runs its processor ahead of the chip stops it there.
    #[must_use]
    pub fn cycles_to_irq(&self) -> u32 {
        let mut n = u32::MAX;
        let free = self.acr & 0x40 != 0;
        if self.ier & flag::T1 != 0 && (self.t1_armed || free) {
            n = cycles_left(self.t1);
        }
        if self.ier & flag::T2 != 0 && self.t2_armed && self.acr & 0x20 == 0 {
            n = n.min(cycles_left(self.t2));
        }
        if self.ier & flag::SR != 0 && self.shifting() && self.shifts > 0 {
            let edges = u32::from(self.shifts) * 2 - u32::from(!self.shift_clock);
            n = n.min(
                u32::from(self.shift_in.max(1)) + (edges - 1) * u32::from(self.shift_period()),
            );
        }
        n
    }

    const fn ifr_was(&self, flag: u8) -> bool {
        self.ifr & flag != 0
    }

    const fn port_a_in(&self) -> u8 {
        if self.acr & 1 != 0 && self.ifr & flag::CA1 != 0 {
            return self.a.latch;
        }
        // Port A reads its pins, those of the outputs too.
        self.a.pins & !self.a.ddr | self.a.out & self.a.ddr
    }

    /// An access to port A clears its flags, but an independent CA2's.
    fn port_flags_a(&mut self) {
        self.ifr &= !flag::CA1;
        if self.pcr >> 1 & 5 != 1 {
            self.ifr &= !flag::CA2;
        }
    }

    /// An access to port B clears CB2's flag, unless CB2 is independent.
    fn port_flags_b(&mut self) {
        if self.pcr >> 5 & 5 != 1 {
            self.ifr &= !flag::CB2;
        }
    }

    fn handshake_a(&mut self) {
        if matches!(self.pcr >> 1 & 7, 4 | 5) {
            self.a.c2_out = false;
            self.a.pulse = self.pcr >> 1 & 1 != 0;
        }
    }

    fn run_t1(&mut self, mut cycles: u32) {
        let free = self.acr & 0x40 != 0;
        loop {
            let left = cycles_left(self.t1);
            if cycles < left {
                self.t1 = self.t1.wrapping_sub(cycles as u16);
                return;
            }
            cycles -= left;
            if free {
                self.ifr |= flag::T1;
                self.pb7 = !self.pb7;
                self.t1 = self.t1_latch;
            } else {
                if std::mem::take(&mut self.t1_armed) {
                    self.ifr |= flag::T1;
                    self.pb7 = true;
                }
                self.t1 = 0xFFFE;
            }
        }
    }

    fn count_t2(&mut self, cycles: u32) {
        if self.t2_armed && cycles >= cycles_left(self.t2) {
            self.t2_armed = false;
            self.ifr |= flag::T2;
        }
        self.t2 = self.t2.wrapping_sub(cycles as u16);
    }

    /// Cycles between two edges of the shift clock that the chip makes.
    const fn shift_period(&self) -> u16 {
        if self.acr >> 2 & 3 == 2 { 1 } else { self.t2_latch as u16 + 2 }
    }

    /// Whether the chip makes the shift clock itself, and it runs.
    const fn shifting(&self) -> bool {
        match self.acr >> 2 & 7 {
            4 => true,
            1 | 2 | 5 | 6 => self.shifts > 0,
            _ => false,
        }
    }

    fn start_shift(&mut self) {
        self.ifr &= !flag::SR;
        self.shifts = 8;
        self.shift_in = self.shift_period() + 1;
    }

    fn run_shift(&mut self, mut cycles: u32) {
        while self.shifting() && cycles >= u32::from(self.shift_in) {
            cycles -= u32::from(self.shift_in);
            self.shift_in = self.shift_period();
            self.shift_clock = !self.shift_clock;
            self.shift_edge(self.shift_clock);
        }
        if self.shifting() {
            self.shift_in -= cycles as u16;
        }
    }

    /// An edge of the shift clock: a falling one puts the next bit out, a rising one takes one in.
    fn shift_edge(&mut self, high: bool) {
        let out = self.acr & 0x10 != 0;
        if !high {
            if out {
                self.shift_level = self.sr & 0x80 != 0;
                self.sr = self.sr.rotate_left(1);
            }
            return;
        }
        if !out {
            self.sr = self.sr << 1 | u8::from(self.b.c2_in);
        }
        if self.acr >> 2 & 7 != 4 && self.shifts > 0 {
            self.shifts -= 1;
            if self.shifts == 0 {
                self.ifr |= flag::SR;
            }
        }
    }
}
