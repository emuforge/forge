//! The special registers and what is behind them: ports, timers, the timer/event counter, the
//! serial interface, the A/D converter and the interrupt flags.
//!
//! The counters are worked out from the cycle count when a program or an interrupt looks at
//! them, not stepped: [`Cpu::sync`] adds the ticks of the two prescaler outputs since the last
//! time, and [`Io::next_event`] says when an unmasked source speaks next.

use crate::{Bus, Cpu, Port, flag};

/// Special register numbers, as `MOV A,sr` and `MOV sr,A` give them.
mod sr {
    pub const PA: u8 = 0x00;
    pub const PB: u8 = 0x01;
    pub const PC: u8 = 0x02;
    pub const PD: u8 = 0x03;
    pub const PF: u8 = 0x05;
    pub const MKH: u8 = 0x06;
    pub const MKL: u8 = 0x07;
    pub const ANM: u8 = 0x08;
    pub const SMH: u8 = 0x09;
    pub const SML: u8 = 0x0A;
    pub const EOM: u8 = 0x0B;
    pub const ETMM: u8 = 0x0C;
    pub const TMM: u8 = 0x0D;
    pub const MM: u8 = 0x10;
    pub const MCC: u8 = 0x11;
    pub const MA: u8 = 0x12;
    pub const MB: u8 = 0x13;
    pub const MC: u8 = 0x14;
    pub const MF: u8 = 0x17;
    pub const TXB: u8 = 0x18;
    pub const RXB: u8 = 0x19;
    pub const TM0: u8 = 0x1A;
    pub const TM1: u8 = 0x1B;
    pub const CR0: u8 = 0x20;
    pub const CR3: u8 = 0x23;
    pub const ZCM: u8 = 0x28;
}

/// States of the prescaler outputs phi12 and phi384 (12 and 384 crystal clocks).
const PHI12: u64 = 4;
const PHI384: u64 = 128;
/// `SMH`: the clock in the I/O interface mode is started for one character.
const TSK: u8 = 0x40;
/// `SMH`: I/O interface mode.
const IOE: u8 = 0x20;
/// `SMH`: the receiver and the transmitter are on.
const RXE: u8 = 0x08;
const TXE: u8 = 0x04;
/// `MM`: the memory on the chip is on.
const RAE: u8 = 0x08;

/// The state of the peripherals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Io {
    /// Output latches of ports A, B, C, D and F.
    pub latch: [u8; 5],
    /// Mode registers of the same ports: a 1 makes the pin an input. Port D has one bit for all.
    pub mode: [u8; 5],
    /// `MCC`: the pins of port C that belong to a peripheral.
    pub mcc: u8,
    /// `MM`: memory mapping.
    pub mm: u8,
    /// Interrupt and test flags ([`flag`]).
    pub irr: u32,
    /// `MKL` and `MKH`: a 1 masks the source.
    pub mask: [u8; 2],
    /// `TMM`: timer mode.
    pub tmm: u8,
    /// `TM0` and `TM1`.
    pub tm: [u8; 2],
    /// Timer 0 and timer 1.
    pub cnt: [u8; 2],
    /// The timer flip-flop `TO`.
    pub to: bool,
    /// `ETMM`: timer/event counter mode.
    pub etmm: u8,
    /// `EOM`: timer/event counter output mode.
    pub eom: u8,
    /// `ETM0` and `ETM1`.
    pub etm: [u16; 2],
    /// Timer/event counter.
    pub ecnt: u16,
    /// Its capture register.
    pub ecpt: u16,
    /// The level on `CI`.
    pub(crate) ci: bool,
    /// `SMH` and `SML`: serial mode.
    pub smh: u8,
    /// `SML`.
    pub sml: u8,
    /// Characters waiting to be sent and received last.
    pub txb: u8,
    /// `RXB`.
    pub rxb: u8,
    pub(crate) shift: u8,
    /// Bits left to receive and send, and when the next one is due.
    pub(crate) rx_bits: u8,
    pub(crate) tx_bits: u8,
    pub(crate) rx_at: u64,
    pub(crate) tx_at: u64,
    /// When the board lets `INT2` fall.
    pub(crate) int2_at: u64,
    /// `ANM`: A/D converter mode.
    pub anm: u8,
    /// `CR0` to `CR3`: A/D results.
    pub cr: [u8; 4],
    /// The state at which the running conversion began, and its place in the round of four.
    pub(crate) adc_at: u64,
    pub(crate) adc_slot: u8,
    /// `ZCM`: zero-crossing mode.
    pub zcm: u8,
    pub(crate) synced: u64,
}

impl Default for Io {
    fn default() -> Self {
        Self::new()
    }
}

/// An 8-bit up-counter that clears when it reaches `top`: the ticks until it does.
const fn ticks_left(cnt: u8, top: u8) -> u64 {
    match top.wrapping_sub(cnt) {
        0 => 256,
        n => n as u64,
    }
}

/// `top` as a period: 0 counts 256.
const fn period(top: u8) -> u64 {
    if top == 0 { 256 } else { top as u64 }
}

/// Counts `n` ticks; how often the counter reached `top`.
const fn count(cnt: &mut u8, top: u8, n: u64) -> u64 {
    let first = ticks_left(*cnt, top);
    if n < first {
        *cnt = cnt.wrapping_add(n as u8);
        return 0;
    }
    let after = n - first;
    *cnt = (after % period(top)) as u8;
    1 + after / period(top)
}

impl Io {
    /// The peripherals after a reset.
    #[must_use]
    pub fn new() -> Self {
        let mut io = Self {
            latch: [0; 5],
            mode: [0xFF; 5],
            mcc: 0,
            mm: 0,
            irr: 1 << flag::SB,
            mask: [0xFF; 2],
            tmm: 0xFF,
            tm: [0; 2],
            cnt: [0; 2],
            to: false,
            etmm: 0xFF,
            eom: 0,
            etm: [0; 2],
            ecnt: 0,
            ecpt: 0,
            ci: true,
            smh: 0,
            sml: 0,
            txb: 0,
            rxb: 0,
            shift: 0,
            rx_bits: 0,
            tx_bits: 0,
            rx_at: 0,
            tx_at: 0,
            int2_at: u64::MAX,
            anm: 0,
            cr: [0; 4],
            adc_at: 0,
            adc_slot: 0,
            zcm: 0xFE,
            synced: 0,
        };
        io.reset(0);
        io
    }

    pub(crate) fn reset(&mut self, at: u64) {
        self.mode = [0xFF; 5];
        self.mcc = 0;
        self.mm = RAE;
        self.irr &= 1 << flag::SB;
        self.mask = [0xFF; 2];
        self.tmm = 0xFF;
        self.cnt = [0; 2];
        self.to = false;
        self.etmm = 0xFF;
        self.eom = 0;
        self.ecnt = 0;
        self.smh = 0;
        self.sml = 0;
        self.rx_bits = 0;
        self.tx_bits = 0;
        self.int2_at = u64::MAX;
        self.anm = 0;
        self.adc_at = at;
        self.adc_slot = 0;
        self.zcm = 0xFE;
        self.synced = at;
    }

    #[inline(always)]
    pub(crate) const fn ram_enabled(&self) -> bool {
        self.mm & RAE != 0
    }

    /// The masked interrupts, in [`flag`] order. `NMI` has no mask.
    pub(crate) const fn masked(&self) -> u32 {
        (self.mask[0] as u32 & 0xFE) | (self.mask[1] as u32 & 7) << 8
    }

    const fn wants(&self, flag: u8) -> bool {
        (self.irr | self.masked()) & 1 << flag == 0
    }

    /// States of one tick of timer `t`'s own clock; `None` when the other timer or a pin gives it.
    const fn timer_clock(&self, t: usize) -> Option<u64> {
        let (stopped, source) = if t == 0 {
            (self.tmm & 0x10, self.tmm >> 2 & 3)
        } else {
            (self.tmm & 0x80, self.tmm >> 5 & 3)
        };
        match source {
            0 if stopped == 0 => Some(PHI12),
            1 if stopped == 0 => Some(PHI384),
            _ => None,
        }
    }

    /// Whether timer 1 counts timer 0's matches.
    const fn chained(&self) -> bool {
        self.tmm & 0xE0 == 0x60
    }

    /// States of one serial clock, when the chip makes it at a fixed rate.
    const fn serial_clock(&self) -> u64 {
        match self.smh & 3 {
            // Half a period of `TO` each time the flip-flop turns.
            0 => {
                let timer = match self.tmm & 3 {
                    0 => self.timer_period(0),
                    1 => self.timer_period(1),
                    _ => None,
                };
                match timer {
                    Some(states) => states * 2,
                    None => PHI12,
                }
            }
            1 => PHI384,
            _ => 8,
        }
    }

    const fn timer_period(&self, t: usize) -> Option<u64> {
        if t == 1 && self.chained() {
            return match self.timer_clock(0) {
                Some(c) => Some(c * period(self.tm[0]) * period(self.tm[1])),
                None => None,
            };
        }
        match self.timer_clock(t) {
            Some(c) => Some(c * period(self.tm[t])),
            None => None,
        }
    }

    /// States of one bit sent: the clock itself, or 16 or 64 of them in the asynchronous mode.
    const fn bit_time(&self) -> u64 {
        let by = match self.sml & 3 {
            2 if self.smh & IOE == 0 => 16,
            3 if self.smh & IOE == 0 => 64,
            _ => 1,
        };
        self.serial_clock() * by
    }

    /// States of one A/D conversion.
    const fn conversion(&self) -> u64 {
        if self.anm & 0x10 != 0 { 144 } else { 192 }
    }

    /// Whether the timer/event counter runs on phi12, and the ticks until it reaches `to`.
    const fn ecnt_runs(&self) -> bool {
        self.etmm & 0x0C != 0 && (self.etmm & 3 == 0 || (self.etmm & 3 == 1 && self.ci))
    }

    /// Whether `ECNT` starts again at `ETM1`.
    const fn ecnt_clears(&self) -> bool {
        self.etmm & 0x0C == 0x0C
    }

    fn ecnt_ticks(&self, to: u16) -> Option<u64> {
        let full = match to.wrapping_sub(self.ecnt) {
            0 => 0x1_0000,
            n => u64::from(n),
        };
        if !self.ecnt_clears() {
            return Some(full);
        }
        let top = u64::from(self.etm[1]).max(1);
        let (cnt, to) = (u64::from(self.ecnt), u64::from(to));
        if cnt < top && to > cnt && to <= top {
            Some(to - cnt)
        } else if cnt < top {
            (to <= top).then_some(top - cnt + to)
        } else {
            Some(full)
        }
    }

    /// The state at which [`Cpu::sync`] is needed next.
    pub(crate) fn next_event(&self) -> u64 {
        let mut next = self.int2_at;
        let base = self.synced;
        let mut at = |clock: u64, ticks: u64| next = next.min((base / clock + ticks) * clock);
        if self.wants(flag::FT0)
            && let Some(c) = self.timer_clock(0)
        {
            at(c, ticks_left(self.cnt[0], self.tm[0]));
        }
        if self.wants(flag::FT1) {
            if self.chained() {
                if let Some(c) = self.timer_clock(0) {
                    let more = ticks_left(self.cnt[1], self.tm[1]) - 1;
                    at(c, ticks_left(self.cnt[0], self.tm[0]) + more * period(self.tm[0]));
                }
            } else if let Some(c) = self.timer_clock(1) {
                at(c, ticks_left(self.cnt[1], self.tm[1]));
            }
        }
        if self.ecnt_runs() {
            for i in 0..2 {
                if self.wants(flag::FE0 + i)
                    && let Some(ticks) = self.ecnt_ticks(self.etm[usize::from(i)])
                {
                    at(PHI12, ticks);
                }
            }
        }
        if self.rx_bits != 0 {
            next = next.min(self.rx_at);
        }
        if self.tx_bits != 0 {
            next = next.min(self.tx_at);
        }
        if self.wants(flag::FAD) {
            next = next.min(self.adc_at + self.conversion() * u64::from(4 - self.adc_slot));
        }
        next
    }

    /// The flip-flop `TO` turned `n` times.
    const fn toggle(&mut self, n: u64) {
        if n & 1 != 0 {
            self.to = !self.to;
        }
    }

    /// Counts `n` ticks of phi12 on `ECNT`.
    fn count_ecnt(&mut self, mut n: u64) {
        while n != 0 {
            let (a, b) = (self.ecnt_ticks(self.etm[0]), self.ecnt_ticks(self.etm[1]));
            let over = 0x1_0000 - u64::from(self.ecnt);
            let step = n.min(a.unwrap_or(n)).min(b.unwrap_or(n)).min(over);
            self.ecnt = self.ecnt.wrapping_add(step as u16);
            n -= step;
            if step == over {
                self.irr |= 1 << flag::OV;
            }
            if self.ecnt == self.etm[0] {
                self.irr |= 1 << flag::FE0;
            }
            if self.ecnt == self.etm[1] {
                self.irr |= 1 << flag::FE1;
                if self.ecnt_clears() {
                    self.ecnt = 0;
                }
            }
        }
    }

    /// The pins of port `p` as the chip drives them, inputs high.
    const fn pins(&self, p: usize) -> u8 {
        let inputs = if p == Port::C as usize { self.mode[p] | self.mcc } else { self.mode[p] };
        self.latch[p] | inputs
    }
}

impl Cpu {
    /// Brings the peripherals up to the current state.
    #[cold]
    #[inline(never)]
    pub fn sync(&mut self, bus: &mut impl Bus) {
        let now = self.cycles;
        let io = &mut self.io;
        let ticks = |clock: u64| now / clock - io.synced / clock;
        let (phi12, phi384) = (ticks(PHI12), ticks(PHI384));
        let of = |clock: Option<u64>| match clock {
            Some(PHI12) => phi12,
            Some(_) => phi384,
            None => 0,
        };
        let (own0, own1) = (of(io.timer_clock(0)), of(io.timer_clock(1)));
        io.synced = now;
        let m0 = if own0 != 0 { count(&mut io.cnt[0], io.tm[0], own0) } else { 0 };
        let own1 = if io.chained() { m0 } else { own1 };
        let m1 = if own1 != 0 { count(&mut io.cnt[1], io.tm[1], own1) } else { 0 };
        io.irr |= u32::from(m0 != 0) << flag::FT0 | u32::from(m1 != 0) << flag::FT1;
        match io.tmm & 3 {
            0 => io.toggle(m0),
            1 => io.toggle(m1),
            _ => {}
        }
        if phi12 != 0 && io.ecnt_runs() {
            io.count_ecnt(phi12);
        }
        while io.rx_bits != 0 && io.rx_at <= now {
            let bit = bus.serial_in(io.rx_at);
            // The I/O interface sends and receives the top bit first, the others the bottom one.
            io.shift = if io.smh & IOE != 0 {
                io.shift << 1 | u8::from(bit)
            } else {
                io.shift >> 1 | u8::from(bit) << 7
            };
            io.rx_bits -= 1;
            io.rx_at += io.bit_time();
            if io.rx_bits == 0 {
                io.rxb = io.shift;
                io.irr |= 1 << flag::FSR;
            }
        }
        while io.tx_bits != 0 && io.tx_at <= now {
            io.tx_bits = 0;
            io.irr |= 1 << flag::FST;
            bus.serial_out(io.txb, io.tx_at);
        }
        if now >= io.int2_at {
            io.irr |= 1 << flag::F2;
            io.int2_at = bus.next_int2(now);
        }
        let step = io.conversion();
        let done = (now - io.adc_at) / step;
        if done != 0 {
            // Only the last round of conversions can still be read.
            let rounds = u64::from(io.adc_slot) + done;
            for i in done.saturating_sub(4)..done {
                let slot = (u64::from(io.adc_slot) + i) as u8 & 3;
                let channel =
                    if io.anm & 1 != 0 { io.anm >> 1 & 7 } else { io.anm >> 1 & 4 | slot };
                io.cr[usize::from(slot)] = bus.read_adc(channel);
            }
            if rounds >= 4 {
                io.irr |= 1 << flag::FAD;
            }
            io.adc_slot = rounds as u8 & 3;
            io.adc_at += done * step;
        }
        self.refresh();
    }

    /// The level on the `CI` pin: a falling edge captures `ECNT` and can clear it.
    pub fn set_ci(&mut self, bus: &mut impl Bus, level: bool) {
        if level == self.io.ci {
            return;
        }
        self.sync(bus);
        self.io.ci = level;
        if !level {
            if self.io.etmm & 3 == 2 {
                self.io.count_ecnt(1);
            }
            self.io.ecpt = self.io.ecnt;
            self.io.irr |= 1 << flag::FEIN;
            if self.io.etmm & 0x0C == 0x08 {
                self.io.ecnt = 0;
            }
        }
        self.refresh();
    }

    /// A character arrives whole at the receiver, for a board that does not model `RXD`'s bits:
    /// nothing happens with the receiver off, and one that was not read yet is an error.
    pub fn serial_receive(&mut self, val: u8) {
        if self.io.smh & RXE == 0 {
            return;
        }
        if self.io.irr & 1 << flag::FSR != 0 {
            self.io.irr |= 1 << flag::ER;
        }
        self.io.rxb = val;
        self.request(flag::FSR);
    }

    /// `SKIT` and `SKNIT`: whether `flag` is set, clearing it.
    pub(crate) fn test_flag(&mut self, bus: &mut impl Bus, flag: u8) -> bool {
        self.spin.touched = true;
        self.sync(bus);
        let set = self.io.irr & 1 << flag != 0;
        if set {
            self.io.irr &= !(1 << flag);
            self.refresh();
        }
        set
    }

    pub(crate) fn read_ecnt(&mut self, bus: &mut impl Bus, capture: bool) -> u16 {
        self.spin.touched = true;
        self.sync(bus);
        if capture { self.io.ecpt } else { self.io.ecnt }
    }

    pub(crate) fn write_etm(&mut self, bus: &mut impl Bus, i: usize, val: u16) {
        self.spin.touched = true;
        self.sync(bus);
        self.io.etm[i] = val;
        self.refresh();
    }

    const fn port(sr: u8) -> Option<Port> {
        match sr {
            sr::PA => Some(Port::A),
            sr::PB => Some(Port::B),
            sr::PC => Some(Port::C),
            sr::PD => Some(Port::D),
            sr::PF => Some(Port::F),
            _ => None,
        }
    }

    /// Reads a special register.
    pub(crate) fn read_sr(&mut self, bus: &mut impl Bus, sr: u8) -> u8 {
        self.spin.touched = true;
        if let Some(port) = Self::port(sr) {
            let p = port as usize;
            // An output reads its latch, an input its pin.
            let inputs = self.io.mode[p];
            let pins = if inputs != 0 { bus.read_port(port, self.cycles) } else { 0 };
            return self.io.latch[p] & !inputs | pins & inputs;
        }
        self.sync(bus);
        match sr {
            sr::MKH => self.io.mask[1],
            sr::MKL => self.io.mask[0],
            sr::ANM => self.io.anm,
            sr::SMH => self.io.smh,
            sr::EOM => self.io.eom,
            sr::TMM => self.io.tmm,
            sr::RXB => self.io.rxb,
            sr::CR0..=sr::CR3 => self.io.cr[usize::from(sr & 3)],
            _ => 0xFF,
        }
    }

    /// Writes a special register, in an instruction of `states`, whose end starts the serial clock.
    pub(crate) fn write_sr(&mut self, bus: &mut impl Bus, sr: u8, val: u8, states: u32) {
        self.spin.touched = true;
        if let Some(port) = Self::port(sr) {
            self.io.latch[port as usize] = val;
            bus.write_port(port, self.io.pins(port as usize), self.cycles);
            let int2_at = bus.next_int2(self.cycles);
            if int2_at != self.io.int2_at {
                self.io.int2_at = int2_at;
                self.refresh();
            }
            return;
        }
        self.sync(bus);
        let io = &mut self.io;
        match sr {
            sr::MA | sr::MB | sr::MC | sr::MCC | sr::MF => {
                let port = match sr {
                    sr::MA => Port::A,
                    sr::MB => Port::B,
                    sr::MF => Port::F,
                    _ => Port::C,
                };
                let p = port as usize;
                let before = io.pins(p);
                if sr == sr::MCC {
                    io.mcc = val
                } else {
                    io.mode[p] = val
                }
                let after = io.pins(p);
                if after != before {
                    bus.write_port(port, after, self.cycles);
                }
                return;
            }
            sr::MM => io.mm = val,
            sr::MKH => io.mask[1] = val,
            sr::MKL => io.mask[0] = val,
            sr::TM0 | sr::TM1 => io.tm[usize::from(sr & 1)] = val,
            sr::TMM => {
                io.tmm = val;
                if val & 0x10 != 0 {
                    io.cnt[0] = 0;
                }
                if val & 0x80 != 0 {
                    io.cnt[1] = 0;
                }
                if val & 3 == 3 {
                    io.to = false;
                }
            }
            sr::ETMM => {
                io.etmm = val;
                if val & 0x0C == 0 {
                    io.ecnt = 0;
                }
            }
            sr::EOM => io.eom = val,
            sr::ANM => {
                io.anm = val;
                io.adc_at = self.cycles;
                io.adc_slot = 0;
            }
            sr::ZCM => io.zcm = val,
            sr::SML => io.sml = val,
            sr::SMH => {
                io.smh = val & !TSK;
                if val & (IOE | RXE | TSK) == IOE | RXE | TSK && val & 3 != 3 {
                    io.rx_bits = 8;
                    io.rx_at = self.cycles + u64::from(states) + io.bit_time();
                } else if val & RXE == 0 {
                    io.rx_bits = 0;
                }
            }
            sr::TXB => {
                io.txb = val;
                if io.smh & TXE != 0 {
                    let data = if io.sml & 0x0C == 0x0C { 8 } else { 7 };
                    let frame = if io.smh & IOE != 0 || io.sml & 3 == 0 {
                        data
                    } else {
                        1 + data
                            + u64::from(io.sml >> 4 & 1)
                            + if io.sml & 0x80 != 0 { 2 } else { 1 }
                    };
                    io.tx_bits = 1;
                    io.tx_at = self.cycles + u64::from(states) + frame * io.bit_time();
                }
            }
            _ => {}
        }
        self.refresh();
    }
}
