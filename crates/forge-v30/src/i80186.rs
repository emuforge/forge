//! What an Intel 80186 has on its chip besides the CPU ([`crate::I80186`]): three timers, two DMA
//! channels, the interrupt controller in its master mode, and the registers of the chip selects.
//!
//! Written from Intel's *80186 Hardware Reference Manual*. The board gives the time in CPU clocks:
//! [`Peripherals::advance`] brings the timers there, and [`Peripherals::next_event`] says when the next one
//! expires. The registers lie in a block of 256 bytes at [`Peripherals::base`]. A DMA transfer is
//! [`Peripherals::transfer`], and the board moves the data.
//!
//! Not here, as no board needed them: timers that count their input pins, cascaded and iRMX interrupt
//! modes, and `RES`'s effect on the chip-select outputs.

use forge_state::{StateIo, Stateful};

/// Bits of a timer's control register.
mod timer {
    pub const ENABLE: u16 = 0x8000;
    pub const INHIBIT: u16 = 0x4000;
    pub const INTERRUPT: u16 = 0x2000;
    /// The second maximum counts now.
    pub const IN_USE: u16 = 0x1000;
    pub const MAXIMUM: u16 = 0x0020;
    /// Timer 2 is the clock.
    pub const PRESCALED: u16 = 0x0008;
    pub const EXTERNAL: u16 = 0x0004;
    /// Both maxima in turn.
    pub const ALTERNATE: u16 = 0x0002;
    pub const CONTINUOUS: u16 = 0x0001;
}

/// Bits of a DMA channel's control register.
mod dma {
    pub const TERMINATE: u16 = 0x0200;
    pub const INTERRUPT: u16 = 0x0100;
    pub const SYNC: u16 = 0x00C0;
    pub const CHANGE: u16 = 0x0004;
    pub const START: u16 = 0x0002;
    pub const WORD: u16 = 0x0001;
}

/// Clocks of a timer's step.
const STEP: u64 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Timer {
    count: u16,
    max: [u16; 2],
    control: u16,
    /// When `count` was right.
    at: u64,
}

forge_state::state_struct!(Timer { count, max, control, at });

impl Timer {
    fn runs(&self) -> bool {
        self.control & (timer::ENABLE | timer::EXTERNAL) == timer::ENABLE
    }

    /// Steps until the maximum in use.
    fn left(&self) -> u64 {
        let max = self.max[usize::from(self.control & timer::IN_USE != 0)];
        match max.wrapping_sub(self.count) {
            0 => 0x1_0000,
            n => u64::from(n),
        }
    }

    /// When it expires, if it counts the clock.
    fn due(&self) -> Option<u64> {
        (self.runs() && self.control & timer::PRESCALED == 0).then(|| self.at + self.left() * STEP)
    }

    /// Its count at `now`, which is not after it expires.
    fn count_at(&self, now: u64) -> u16 {
        if self.due().is_some() {
            self.count.wrapping_add((now.saturating_sub(self.at) / STEP) as u16)
        } else {
            self.count
        }
    }

    /// It comes to its maximum. Returns whether its output pin rises: after a low pulse of one clock, or,
    /// with two maxima, when the first one counts again.
    fn expire(&mut self) -> bool {
        self.count = 0;
        self.control |= timer::MAXIMUM;
        let last = if self.control & timer::ALTERNATE != 0 {
            self.control ^= timer::IN_USE;
            self.control & timer::IN_USE == 0
        } else {
            true
        };
        if last && self.control & timer::CONTINUOUS == 0 {
            self.control &= !timer::ENABLE;
        }
        last
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Channel {
    source: u32,
    target: u32,
    count: u16,
    control: u16,
}

forge_state::state_struct!(Channel { source, target, count, control });

/// One DMA transfer: the board reads `source` and writes it to `target`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transfer {
    /// The source's address, and whether it is a port.
    pub source: (u32, bool),
    /// The target's address, and whether it is a port.
    pub target: (u32, bool),
    /// A word and not a byte.
    pub word: bool,
}

/// The sources of interrupts in their default order: the timers, the DMA channels and `INT0` to `INT3`;
/// each one's bit in the mask, request and in-service registers.
const SOURCES: [u16; 7] = [0x01, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80];

/// The chip's own devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peripherals {
    timers: [Timer; 3],
    channels: [Channel; 2],
    /// The control registers of [`SOURCES`]: priority, mask (8) and level (16).
    levels: [u16; 7],
    priority_mask: u16,
    in_service: u16,
    /// Requests of the DMA channels and of `INT0` to `INT3`, as [`SOURCES`]' bits.
    requests: u16,
    timer_requests: u8,
    lines: u8,
    /// `UMCS`, `LMCS`, `PACS`, `MMCS` and `MPCS`.
    selects: [u16; 5],
    relocation: u16,
    /// The type of the interrupt that waits.
    vector: Option<u8>,
}

impl Default for Peripherals {
    fn default() -> Self {
        Self::new()
    }
}

impl Peripherals {
    /// As after a reset.
    #[must_use]
    pub const fn new() -> Self {
        const TIMER: Timer = Timer { count: 0, max: [0; 2], control: 0, at: 0 };
        const CHANNEL: Channel = Channel { source: 0, target: 0, count: 0, control: 0 };
        Self {
            timers: [TIMER; 3],
            channels: [CHANNEL; 2],
            levels: [0x0F; 7],
            priority_mask: 7,
            in_service: 0,
            requests: 0,
            timer_requests: 0,
            lines: 0,
            selects: [0xFFFB, 0, 0, 0, 0],
            relocation: 0x20FF,
            vector: None,
        }
    }

    /// The reset pin. The interrupt pins stay as they are, and only a new rise asks.
    pub fn reset(&mut self) {
        *self = Self { lines: self.lines, ..Self::new() };
    }

    /// Where the registers are, and whether that is in the port space.
    #[must_use]
    pub const fn base(&self) -> (u32, bool) {
        ((self.relocation as u32 & 0xFFF) << 8, self.relocation & 0x1000 == 0)
    }

    /// Where the seven peripheral chip selects of 128 bytes begin, and whether that is in the port
    /// space; `None` until the program set both registers.
    #[must_use]
    pub const fn peripheral_select(&self) -> Option<(u32, bool)> {
        let (at, mode) = (self.selects[2], self.selects[4]);
        if at == 0 || mode == 0 {
            return None;
        }
        Some(((at as u32 & 0xFFC0) << 4, mode & 0x40 == 0))
    }

    /// The type of the interrupt that the CPU should take, for [`crate::Bus::poll_irq`].
    #[inline]
    #[must_use]
    pub const fn pending(&self) -> Option<u8> {
        self.vector
    }

    /// The CPU takes it, for [`crate::Bus::ack_irq`].
    pub fn acknowledge(&mut self) {
        let Some(source) = self.winner() else { return };
        if source == 0 {
            self.timer_requests &= self.timer_requests.wrapping_sub(1);
        } else if source < 3 || self.levels[source] & 0x10 == 0 {
            self.requests &= !SOURCES[source];
        }
        self.in_service |= SOURCES[source];
        self.decide();
    }

    /// The pin `INT0` to `INT3`.
    pub fn set_int(&mut self, pin: usize, on: bool) {
        let bit = 1 << (pin & 3);
        let was = self.lines & bit != 0;
        self.lines = if on { self.lines | bit } else { self.lines & !bit };
        let source = 3 + (pin & 3);
        if on && !was {
            self.requests |= SOURCES[source];
        } else if !on {
            // A request has to stay until it is taken.
            self.requests &= !SOURCES[source];
        }
        self.decide();
    }

    /// The source that wins: the lowest priority number, above all in service and within the mask.
    fn winner(&self) -> Option<usize> {
        let serving = (0..7)
            .filter(|&s| self.in_service & SOURCES[s] != 0)
            .map(|s| self.levels[s] & 7)
            .min()
            .unwrap_or(8)
            .min(self.priority_mask + 1);
        (0..7)
            .filter(|&s| {
                let asks =
                    if s == 0 { self.timer_requests != 0 } else { self.requests & SOURCES[s] != 0 };
                asks && self.levels[s] & 8 == 0 && self.levels[s] & 7 < serving
            })
            .min_by_key(|&s| self.levels[s] & 7)
    }

    fn decide(&mut self) {
        if self.requests == 0 && self.timer_requests == 0 {
            self.vector = None;
            return;
        }
        self.vector = self.winner().map(|s| match s {
            0 => [8, 18, 19][self.timer_requests.trailing_zeros().min(2) as usize],
            s => 9 + s as u8,
        });
    }

    fn end_of_interrupt(&mut self, value: u16) {
        let source = if value & 0x8000 != 0 {
            (0..7)
                .filter(|&s| self.in_service & SOURCES[s] != 0)
                .min_by_key(|&s| self.levels[s] & 7)
        } else {
            match value & 31 {
                8 | 18 | 19 => Some(0),
                n @ 10..=15 => Some(usize::from(n) - 9),
                _ => None,
            }
        };
        if let Some(s) = source {
            self.in_service &= !SOURCES[s];
        }
        self.decide();
    }

    /// When the next timer expires.
    #[must_use]
    pub fn next_event(&self) -> Option<u64> {
        self.timers.iter().filter_map(Timer::due).min()
    }

    /// Brings the timers to `now`. Returns the timers (bits 0 to 2) whose output pin rose.
    pub fn advance(&mut self, now: u64) -> u8 {
        let mut rose = 0;
        let mut asked = false;
        while let Some(at) = self.next_event().filter(|&at| at <= now) {
            let mut which = 0u8;
            for (n, t) in self.timers.iter_mut().enumerate() {
                if t.due() == Some(at) {
                    which |= 1 << n;
                    t.at = at;
                }
            }
            if which & 4 != 0 {
                for (n, t) in self.timers[..2].iter_mut().enumerate() {
                    if t.runs() && t.control & timer::PRESCALED != 0 {
                        if t.left() == 1 {
                            which |= 1 << n;
                        } else {
                            t.count = t.count.wrapping_add(1);
                        }
                    }
                }
            }
            for (n, t) in self.timers.iter_mut().enumerate() {
                if which >> n & 1 != 0 {
                    rose |= u8::from(t.expire()) << n;
                    if t.control & timer::INTERRUPT != 0 {
                        self.timer_requests |= 1 << n;
                        asked = true;
                    }
                }
            }
        }
        if asked {
            self.decide();
        }
        rose
    }

    /// Whether channel `n` would move something, `request` being its `DRQ` pin.
    #[inline]
    #[must_use]
    pub const fn wants(&self, n: usize, request: bool) -> bool {
        let c = self.channels[n].control;
        c & dma::START != 0 && (request || c & dma::SYNC == 0)
    }

    /// Channel `n` does one transfer, of two bus cycles of 4 clocks.
    pub fn transfer(&mut self, n: usize) -> Transfer {
        let c = &mut self.channels[n & 1];
        let word = c.control & dma::WORD != 0;
        let step = if word { 2 } else { 1 };
        let moved = Transfer {
            source: (c.source, c.control & 0x1000 == 0),
            target: (c.target, c.control & 0x8000 == 0),
            word,
        };
        let walk = |at: u32, up: bool, down: bool| match (up, down) {
            (true, false) => at.wrapping_add(step) & 0xF_FFFF,
            (false, true) => at.wrapping_sub(step) & 0xF_FFFF,
            _ => at,
        };
        c.source = walk(c.source, c.control & 0x0400 != 0, c.control & 0x0800 != 0);
        c.target = walk(c.target, c.control & 0x2000 != 0, c.control & 0x4000 != 0);
        c.count = c.count.wrapping_sub(1);
        if c.count == 0 && (c.control & dma::TERMINATE != 0 || c.control & dma::SYNC == 0) {
            c.control &= !dma::START;
            if c.control & dma::INTERRUPT != 0 {
                self.requests |= SOURCES[1 + (n & 1)];
                self.decide();
            }
        }
        moved
    }

    /// Reads the word at `offset` of the block, at `now`, to which [`Self::advance`] came.
    pub fn read(&mut self, offset: u8, now: u64) -> u16 {
        match offset & 0xFE {
            at @ (0x24 | 0x26) => match self.vector {
                Some(v) => {
                    if at == 0x24 {
                        self.acknowledge();
                    }
                    0x8000 | u16::from(v)
                }
                None => 0,
            },
            0x28 => (0..7).fold(0, |m, s| m | if self.levels[s] & 8 != 0 { SOURCES[s] } else { 0 }),
            0x2A => self.priority_mask,
            0x2C => self.in_service,
            0x2E => self.requests | u16::from(self.timer_requests != 0),
            0x30 => u16::from(self.timer_requests),
            at @ 0x32..=0x3E => self.levels[usize::from(at - 0x32) / 2],
            at @ 0x50..=0x66 => {
                let t = &self.timers[usize::from(at - 0x50) / 8];
                match at & 6 {
                    0 => t.count_at(now),
                    2 => t.max[0],
                    4 => t.max[1],
                    _ => t.control,
                }
            }
            at @ 0xA0..=0xA8 => self.selects[usize::from(at - 0xA0) / 2],
            at @ (0xC0..=0xCA | 0xD0..=0xDA) => {
                let c = &self.channels[usize::from(at >> 4 & 1)];
                match at & 15 {
                    0 => c.source as u16,
                    2 => (c.source >> 16) as u16,
                    4 => c.target as u16,
                    6 => (c.target >> 16) as u16,
                    8 => c.count,
                    _ => c.control,
                }
            }
            0xFE => self.relocation,
            _ => 0,
        }
    }

    /// Writes the word at `offset` of the block, at `now`, to which [`Self::advance`] came.
    pub fn write(&mut self, offset: u8, value: u16, now: u64) {
        match offset & 0xFE {
            0x22 => self.end_of_interrupt(value),
            0x28 => {
                for (level, bit) in self.levels.iter_mut().zip(SOURCES) {
                    *level = *level & !8 | if value & bit != 0 { 8 } else { 0 };
                }
                self.decide();
            }
            0x2A => {
                self.priority_mask = value & 7;
                self.decide();
            }
            0x2C => {
                self.in_service = value & 0xFD;
                self.decide();
            }
            0x2E => {
                self.requests = self.requests & !0x0C | value & 0x0C;
                self.decide();
            }
            0x30 => {
                self.timer_requests = value as u8 & 7;
                self.decide();
            }
            at @ 0x32..=0x3E => {
                self.levels[usize::from(at - 0x32) / 2] = value & 0x7F;
                self.decide();
            }
            at @ 0x50..=0x66 => {
                let t = &mut self.timers[usize::from(at - 0x50) / 8];
                (t.count, t.at) = (t.count_at(now), now);
                match at & 6 {
                    0 => t.count = value,
                    2 => t.max[0] = value,
                    4 => t.max[1] = value,
                    _ => {
                        let keep = timer::IN_USE
                            | if value & timer::INHIBIT == 0 { timer::ENABLE } else { 0 };
                        let was = t.control;
                        t.control = was & keep | value & !keep & !timer::INHIBIT;
                        if t.control & timer::ALTERNATE == 0 || t.control & timer::ENABLE == 0 {
                            t.control &= !timer::IN_USE;
                        }
                    }
                }
            }
            at @ 0xA0..=0xA8 => self.selects[usize::from(at - 0xA0) / 2] = value,
            at @ (0xC0..=0xCA | 0xD0..=0xDA) => {
                let c = &mut self.channels[usize::from(at >> 4 & 1)];
                let low = |old: u32| old & 0xF_0000 | u32::from(value);
                let high = |old: u32| old & 0xFFFF | u32::from(value & 15) << 16;
                match at & 15 {
                    0 => c.source = low(c.source),
                    2 => c.source = high(c.source),
                    4 => c.target = low(c.target),
                    6 => c.target = high(c.target),
                    8 => c.count = value,
                    _ => {
                        let keep = if value & dma::CHANGE == 0 { dma::START } else { 0 };
                        c.control = c.control & keep | value & !keep & !dma::CHANGE;
                    }
                }
            }
            0xFE => self.relocation = value,
            _ => {}
        }
    }

    /// The timers' clock goes on from `now` and not from `was`.
    pub fn move_clock(&mut self, was: u64, now: u64) {
        for t in &mut self.timers {
            (t.count, t.at) = (t.count_at(was), now);
        }
    }
}

impl Stateful for Peripherals {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"P186", 1, |io, _| {
            self.timers.state(io);
            self.channels.state(io);
            self.levels.state(io);
            self.priority_mask.state(io);
            self.in_service.state(io);
            self.requests.state(io);
            self.timer_requests.state(io);
            self.lines.state(io);
            self.selects.state(io);
            self.relocation.state(io);
        });
        if io.loading() {
            for l in &mut self.levels {
                *l &= 0x7F;
            }
            self.priority_mask &= 7;
            self.decide();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_interrupts_at_its_maximum_and_goes_on() {
        let mut p = Peripherals::new();
        p.write(0x32, 0, 0);
        p.write(0x52, 100, 0);
        p.write(0x56, 0xE001, 0);
        assert_eq!(p.next_event(), Some(400));
        assert_eq!(p.advance(399), 0);
        assert_eq!(p.read(0x50, 399), 99);
        assert_eq!(p.advance(400), 1);
        assert_eq!(p.pending(), Some(8));
        p.acknowledge();
        assert_eq!(p.pending(), None);
        assert_eq!(p.next_event(), Some(800));
        // Another one waits until the first ends.
        assert_eq!(p.advance(800), 1);
        assert_eq!(p.pending(), None);
        p.write(0x22, 0x8000, 800);
        assert_eq!(p.pending(), Some(8));
    }

    #[test]
    fn timer_2_clocks_a_timer_that_asks_for_it_and_a_timer_stops_when_it_is_not_continuous() {
        let mut p = Peripherals::new();
        p.write(0x62, 10, 0);
        p.write(0x66, 0xC001, 0);
        p.write(0x52, 3, 0);
        p.write(0x56, 0xC008, 0);
        assert_eq!(p.advance(119), 4);
        assert_eq!(p.advance(120), 5);
        assert_eq!(p.read(0x56, 120) & 0x8000, 0);
        assert_eq!(p.advance(400), 4);
    }

    #[test]
    fn the_lower_number_wins_and_int0_is_type_12() {
        let mut p = Peripherals::new();
        p.write(0x38, 5, 0);
        p.write(0x3A, 2, 0);
        p.set_int(0, true);
        assert_eq!(p.pending(), Some(12));
        p.set_int(1, true);
        assert_eq!(p.pending(), Some(13));
        p.acknowledge();
        assert_eq!(p.pending(), None);
        p.write(0x22, 13, 0);
        assert_eq!(p.pending(), Some(12));
        // It goes when its pin does.
        p.set_int(0, false);
        assert_eq!(p.pending(), None);
    }

    #[test]
    fn a_dma_channel_moves_until_its_count_ends() {
        let mut p = Peripherals::new();
        p.write(0x34, 0, 0);
        for (at, v) in
            [(0xC0, 0x2345), (0xC2, 1), (0xC4, 0x40), (0xC6, 0), (0xC8, 2), (0xCA, 0x1786)]
        {
            p.write(at, v, 0);
        }
        assert!(!p.wants(0, false) && p.wants(0, true));
        let t = p.transfer(0);
        assert_eq!((t.source, t.target, t.word), ((0x1_2345, false), (0x40, true), false));
        assert_eq!(p.transfer(0).source.0, 0x1_2346);
        assert!(!p.wants(0, true));
        assert_eq!(p.pending(), Some(10));
        assert_eq!(p.read(0xC8, 0), 0);
    }
}
