//! A 93C46 serial EEPROM of 64 words of 16 bits (its ORG pin tied to VCC), on a Microwire bus: CS,
//! CLK, DI and DO.
//!
//! The protocol is the chip maker's data sheet's: Microchip's "93AA46A/B/C, 93LC46A/B/C,
//! 93C46A/B/C" (DS21749), the instruction set for x16 organization. It is
//! [`crate::microwire`]'s with a start bit, two opcode bits and six address bits, then
//! sixteen data bits from bit 15 down.
//!
//! Programming is done at once. DO says "ready" (1) at once too, unless the board gives the chip a
//! programming time ([`Eeprom93c46::with_programming_time`]) for a game that waits to see
//! "busy" (0) first.

use forge_state::{StateIo, Stateful};

/// What the chip is doing.
const IDLE: u8 = 0;
/// Taking the opcode and the address.
const COMMAND: u8 = 1;
/// Taking the data of a WRITE, or of a WRAL.
const WRITE: u8 = 2;
const WRITE_ALL: u8 = 3;
/// Putting out data.
const READ: u8 = 4;
/// Done: waiting for CS to fall.
const DONE: u8 = 5;

const WORDS: usize = 64;

/// The 93C46, in its x16 organisation.
#[derive(Clone, Debug)]
pub struct Eeprom93c46 {
    /// The words, high byte first.
    data: [u8; WORDS * 2],
    clk: bool,
    phase: u8,
    /// The bits taken so far in this phase, and how many; for a READ, the next bit to put out.
    bits: u16,
    count: u8,
    address: u8,
    cs: bool,
    /// DO.
    out: bool,
    /// How long programming takes, and what is left of it, in microseconds.
    programming: u32,
    busy: u32,
    /// Whether programming is allowed (EWEN), or not (EWDS).
    writable: bool,
}

impl Default for Eeprom93c46 {
    fn default() -> Self {
        Self::new()
    }
}

impl Eeprom93c46 {
    /// The size in bytes.
    pub const SIZE: usize = WORDS * 2;

    /// An erased chip: every bit 1.
    #[must_use]
    pub fn new() -> Self {
        Self {
            data: [0xff; WORDS * 2],
            clk: false,
            phase: IDLE,
            bits: 0,
            count: 0,
            address: 0,
            cs: false,
            out: true,
            programming: 0,
            busy: 0,
            writable: false,
        }
    }

    /// An erased chip that is busy for `micros` microseconds after each programming instruction;
    /// the board tells it of time with [`Self::advance`]. The data sheet has 2 to 6 ms.
    #[must_use]
    pub fn with_programming_time(micros: u32) -> Self {
        Self { programming: micros, ..Self::new() }
    }

    /// Time passes.
    pub fn advance(&mut self, micros: u32) {
        self.busy = self.busy.saturating_sub(micros);
    }

    /// The 128 bytes, each word's high byte first.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Puts back what was kept: its start, when it is not longer than the chip.
    pub fn load(&mut self, kept: &[u8]) -> bool {
        if kept.is_empty() || kept.len() > Self::SIZE {
            return false;
        }
        self.data[..kept.len()].copy_from_slice(kept);
        true
    }

    /// DO: the data or the ready status, or 1 while nothing drives it.
    #[must_use]
    pub fn output(&self) -> bool {
        self.out && !(self.cs && self.busy != 0)
    }

    /// The board drives CS, CLK and DI.
    pub fn wire(&mut self, cs: bool, clk: bool, di: bool) {
        let rise = clk && !self.clk;
        self.clk = clk;
        self.cs = cs;
        if !cs {
            self.phase = IDLE;
            self.out = true;
        } else if rise && self.busy == 0 {
            self.clock(di);
        }
    }

    fn word(&self) -> u16 {
        let at = usize::from(self.address) * 2;
        u16::from_be_bytes([self.data[at], self.data[at + 1]])
    }

    fn store(&mut self, address: u8, val: u16) {
        if self.writable {
            let at = usize::from(address) * 2;
            self.data[at..at + 2].copy_from_slice(&val.to_be_bytes());
        }
    }

    /// Takes `n` bits of a phase; true when they are all in.
    fn take(&mut self, di: bool, n: u8) -> bool {
        self.bits = (self.bits << 1) | u16::from(di);
        self.count += 1;
        self.count == n
    }

    fn start(&mut self, phase: u8) {
        (self.phase, self.bits, self.count) = (phase, 0, 0);
    }

    /// A programming instruction is done.
    fn finish(&mut self) {
        if self.writable {
            self.busy = self.programming;
        }
        self.phase = DONE;
        self.out = true;
    }

    /// One rising edge of CLK with CS high.
    fn clock(&mut self, di: bool) {
        match self.phase {
            IDLE => {
                if di {
                    self.start(COMMAND);
                }
            }
            COMMAND => {
                if self.take(di, 8) {
                    self.command();
                }
            }
            WRITE => {
                if self.take(di, 16) {
                    self.store(self.address, self.bits);
                    self.finish();
                }
            }
            WRITE_ALL => {
                if self.take(di, 16) {
                    for n in 0..WORDS as u8 {
                        self.store(n, self.bits);
                    }
                    self.finish();
                }
            }
            READ => {
                self.out = (self.word() >> (15 - self.count)) & 1 != 0;
                self.count += 1;
                if self.count == 16 {
                    // It goes on with the next word while CS stays high.
                    self.count = 0;
                    self.address = (self.address + 1) % WORDS as u8;
                }
            }
            _ => {}
        }
    }

    /// The opcode and the address are in.
    fn command(&mut self) {
        self.address = self.bits as u8 & 0x3f;
        match (self.bits >> 6, self.address >> 4) {
            // READ, with a dummy 0 before the data.
            (2, _) => {
                self.start(READ);
                self.out = false;
            }
            (1, _) => self.start(WRITE),
            // ERASE.
            (3, _) => {
                self.store(self.address, 0xffff);
                self.finish();
            }
            // The 00 group, by the two highest address bits: EWEN, ERAL, WRAL, EWDS.
            (_, 3) => {
                self.writable = true;
                self.phase = DONE;
            }
            (_, 2) => {
                for n in 0..WORDS as u8 {
                    self.store(n, 0xffff);
                }
                self.finish();
            }
            (_, 1) => self.start(WRITE_ALL),
            _ => {
                self.writable = false;
                self.phase = DONE;
            }
        }
    }
}

impl Stateful for Eeprom93c46 {
    fn state(&mut self, io: &mut StateIo) {
        io.bytes(&mut self.data);
        self.clk.state(io);
        self.phase.state(io);
        self.bits.state(io);
        self.count.state(io);
        self.address.state(io);
        self.cs.state(io);
        self.out.state(io);
        self.busy.state(io);
        self.writable.state(io);
        self.address %= WORDS as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sends bits, the highest of `n` first, and gives what DO said after each.
    fn send(chip: &mut Eeprom93c46, val: u32, n: u32) -> u32 {
        (0..n).rev().fold(0, |seen, bit| {
            let di = (val >> bit) & 1 != 0;
            chip.wire(true, false, di);
            chip.wire(true, true, di);
            (seen << 1) | u32::from(chip.output())
        })
    }

    fn command(chip: &mut Eeprom93c46, opcode: u32, address: u32) {
        chip.wire(false, false, false);
        send(chip, (1 << 8) | (opcode << 6) | address, 9);
    }

    #[test]
    fn a_word_is_written_after_ewen_and_read_back() {
        let mut chip = Eeprom93c46::new();
        command(&mut chip, 1, 5);
        send(&mut chip, 0x1234, 16);
        command(&mut chip, 2, 5);
        assert_eq!(send(&mut chip, 0, 16), 0xffff, "not before EWEN");
        command(&mut chip, 0, 0x30);
        command(&mut chip, 1, 5);
        send(&mut chip, 0x1234, 16);
        assert!(chip.output(), "ready");
        command(&mut chip, 2, 5);
        assert!(!chip.output(), "the dummy bit");
        assert_eq!(send(&mut chip, 0, 32), 0x1234_ffff, "and the next word");
        assert_eq!(chip.data()[10..12], [0x12, 0x34]);
    }

    #[test]
    fn erase_and_write_all_reach_every_word() {
        let mut chip = Eeprom93c46::new();
        command(&mut chip, 0, 0x30);
        command(&mut chip, 0, 0x10);
        send(&mut chip, 0xa55a, 16);
        assert!(chip.data().as_chunks::<2>().0.iter().all(|w| *w == [0xa5, 0x5a]));
        command(&mut chip, 3, 63);
        assert_eq!(chip.data()[124..], [0xa5, 0x5a, 0xff, 0xff]);
        command(&mut chip, 0, 0x00);
        command(&mut chip, 0, 0x20);
        assert_eq!(chip.data()[0], 0xa5, "EWDS stops it");
    }

    #[test]
    fn programming_shows_busy_for_its_time() {
        let mut chip = Eeprom93c46::with_programming_time(2000);
        command(&mut chip, 0, 0x30);
        command(&mut chip, 1, 5);
        send(&mut chip, 0x1234, 16);
        chip.wire(false, false, false);
        assert!(chip.output(), "nothing drives DO without CS");
        chip.wire(true, false, false);
        assert!(!chip.output());
        chip.advance(1999);
        assert!(!chip.output());
        chip.advance(1);
        assert!(chip.output());
        command(&mut chip, 2, 5);
        assert_eq!(send(&mut chip, 0, 16), 0x1234);
    }

    #[test]
    fn a_savestate_in_the_middle_of_a_read_goes_on() {
        let mut chip = Eeprom93c46::new();
        chip.load(&[0x12, 0x34, 0x56, 0x78]);
        command(&mut chip, 2, 0);
        send(&mut chip, 0, 7);
        let mut io = StateIo::save_into(Vec::new());
        chip.state(&mut io);
        let mut other = Eeprom93c46::new();
        other.state(&mut StateIo::load(io.into_bytes()));
        assert_eq!(send(&mut chip, 0, 25), send(&mut other, 0, 25));
    }
}
