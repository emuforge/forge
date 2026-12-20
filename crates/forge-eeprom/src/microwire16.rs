//! A 93C46 serial EEPROM of 128 bytes, organised as 64 words of 16 bits (its ORG pin high, or a
//! chip without one, such as the 93C45), on a Microwire bus: CS, CLK, DI and DO.
//!
//! The protocol is Microchip's data sheet's, "93AA46A/B/C, 93LC46A/B/C, 93C46A/B/C" (DS20001749),
//! Table 2-2 ("Instruction set for x16 organization") and section 2. Bits are taken on rising
//! edges of CLK while CS is high. An instruction is a start bit (the first 1 on DI), two opcode
//! bits and six address bits; WRITE and WRAL take sixteen data bits more. A READ puts a dummy 0 on
//! DO, then the data from bit 15 down, and goes on to the next word while CS stays high. The chip
//! powers up refusing writes (EWDS) until an EWEN.
//!
//! As in [`crate::microwire`], programming is done at once where the chip takes milliseconds, and
//! DO is 1 while nothing drives it.

use forge_state::{StateIo, Stateful};

/// What the chip is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// Waiting for a start bit.
    #[default]
    Idle,
    /// Taking the opcode and the address.
    Command,
    /// Taking the word of a WRITE.
    Write,
    /// Taking the word of a WRAL.
    WriteAll,
    /// Putting out data.
    Read,
    /// Done: waiting for CS to fall.
    Done,
}

impl Phase {
    const ALL: [Self; 6] =
        [Self::Idle, Self::Command, Self::Write, Self::WriteAll, Self::Read, Self::Done];
}

/// The 93C46, in its x16 organisation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Eeprom93c46 {
    /// The words, each with its high byte first.
    data: [u8; Self::SIZE],
    clk: bool,
    phase: Phase,
    /// The bits taken so far in this phase, and how many.
    bits: u32,
    count: u8,
    address: u8,
    /// The bit of a READ that comes next, from 15 down.
    read_bit: u8,
    out: bool,
    writable: bool,
}

impl Default for Eeprom93c46 {
    fn default() -> Self {
        Self::new()
    }
}

impl Eeprom93c46 {
    /// The size in bytes.
    pub const SIZE: usize = 128;

    /// An erased chip: every bit 1.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            data: [0xFF; Self::SIZE],
            clk: false,
            phase: Phase::Idle,
            bits: 0,
            count: 0,
            address: 0,
            read_bit: 15,
            out: true,
            writable: false,
        }
    }

    /// The board drives CS, CLK and DI.
    pub fn wire(&mut self, cs: bool, clk: bool, di: bool) {
        let rise = clk && !self.clk;
        self.clk = clk;
        if !cs {
            self.phase = Phase::Idle;
            self.out = true;
        } else if rise {
            self.clock(di);
        }
    }

    /// DO: the data or the ready status, or 1 while nothing drives it.
    #[inline]
    #[must_use]
    pub const fn output(&self) -> bool {
        self.out
    }

    /// The 128 bytes, each word's high byte first.
    #[must_use]
    pub const fn data(&self) -> &[u8; Self::SIZE] {
        &self.data
    }

    /// Puts back what was kept, when it is the chip's size.
    pub fn load(&mut self, kept: &[u8]) -> bool {
        let Ok(kept) = kept.try_into() else { return false };
        self.data = kept;
        true
    }

    fn word(&mut self) -> &mut [u8] {
        let at = usize::from(self.address & 63) * 2;
        &mut self.data[at..at + 2]
    }

    fn take(&mut self, di: bool) {
        self.bits = self.bits << 1 | u32::from(di);
        self.count += 1;
    }

    fn begin(&mut self, phase: Phase) {
        self.phase = phase;
        self.bits = 0;
        self.count = 0;
    }

    /// A rising edge of CLK with CS high.
    fn clock(&mut self, di: bool) {
        match self.phase {
            Phase::Idle if di => self.begin(Phase::Command),
            Phase::Idle | Phase::Done => {}
            Phase::Command => {
                self.take(di);
                if self.count == 8 {
                    self.command();
                }
            }
            Phase::Write | Phase::WriteAll => {
                self.take(di);
                if self.count == 16 {
                    let word = (self.bits as u16).to_be_bytes();
                    if self.writable {
                        if self.phase == Phase::Write {
                            self.word().copy_from_slice(&word);
                        } else {
                            self.data.as_chunks_mut::<2>().0.fill(word);
                        }
                    }
                    self.phase = Phase::Done;
                    self.out = true;
                }
            }
            Phase::Read => {
                let bit = self.read_bit;
                let word = self.word();
                let word = u16::from_be_bytes([word[0], word[1]]);
                self.out = word >> bit & 1 != 0;
                if bit == 0 {
                    self.read_bit = 15;
                    self.address = (self.address + 1) & 63;
                } else {
                    self.read_bit = bit - 1;
                }
            }
        }
    }

    /// The opcode and the address are in.
    fn command(&mut self) {
        self.address = (self.bits & 0x3F) as u8;
        self.phase = Phase::Done;
        match (self.bits >> 6 & 3, self.address >> 4) {
            (2, _) => {
                self.phase = Phase::Read;
                self.read_bit = 15;
                self.out = false;
            }
            (1, _) => self.begin(Phase::Write),
            (3, _) if self.writable => self.word().fill(0xFF),
            (0, 3) => self.writable = true,
            (0, 0) => self.writable = false,
            (0, 2) if self.writable => self.data.fill(0xFF),
            (0, 1) => self.begin(Phase::WriteAll),
            _ => {}
        }
    }
}

impl Stateful for Eeprom93c46 {
    fn state(&mut self, io: &mut StateIo) {
        io.bytes(&mut self.data);
        self.clk.state(io);
        let mut phase = self.phase as u8;
        phase.state(io);
        self.phase = Phase::ALL.get(usize::from(phase)).copied().unwrap_or_default();
        self.bits.state(io);
        self.count.state(io);
        self.address.state(io);
        self.read_bit.state(io);
        self.read_bit &= 15;
        self.out.state(io);
        self.writable.state(io);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clocks `bits` (a string of 0 and 1) in, and returns what DO says after each.
    fn clock(e: &mut Eeprom93c46, bits: &str) -> String {
        bits.chars()
            .map(|b| {
                e.wire(true, false, b == '1');
                e.wire(true, true, b == '1');
                if e.output() { '1' } else { '0' }
            })
            .collect()
    }

    fn select(e: &mut Eeprom93c46) {
        e.wire(false, false, false);
    }

    #[test]
    fn a_word_is_written_only_after_ewen_and_read_back_with_a_dummy_zero_before_it() {
        let mut e = Eeprom93c46::new();
        clock(&mut e, "0101000010 1010010111000011".replace(' ', "").as_str());
        select(&mut e);
        assert_eq!(e.data()[4], 0xFF, "refused: no EWEN yet");
        clock(&mut e, "100110000");
        select(&mut e);
        clock(&mut e, "1010000101010010111000011");
        select(&mut e);
        assert_eq!(&e.data()[4..6], &[0xA5, 0xC3]);
        assert!(clock(&mut e, "110000010").ends_with('0'));
        assert_eq!(clock(&mut e, &"0".repeat(17)), "10100101110000111");
    }

    #[test]
    fn erase_and_write_all_reach_every_word() {
        let mut e = Eeprom93c46::new();
        for command in ["100110000", "1000100000001001000110100"] {
            clock(&mut e, command);
            select(&mut e);
        }
        assert!(e.data().chunks(2).all(|w| w == [0x12, 0x34]));
        clock(&mut e, "111000001");
        select(&mut e);
        assert_eq!(&e.data()[..6], &[0x12, 0x34, 0xFF, 0xFF, 0x12, 0x34]);
        clock(&mut e, "100100000");
        assert_eq!(e.data(), &[0xFF; 128]);
    }

    #[test]
    fn a_savestate_in_the_middle_of_a_read_goes_on_in_this_layout() {
        let mut e = Eeprom93c46::new();
        e.load(&[0x5A; 128]);
        clock(&mut e, "110000010101");
        let mut io = StateIo::save();
        e.state(&mut io);
        let mut other = Eeprom93c46::new();
        other.state(&mut StateIo::load(io.into_bytes()));
        assert_eq!(e, other);
        assert_eq!(clock(&mut e, "0000000"), clock(&mut other, "0000000"));
        let mut io = StateIo::probe();
        e.state(&mut io);
        assert_eq!(io.shape(), "128,1,1,4,1,1,1,1,1,");
    }
}
