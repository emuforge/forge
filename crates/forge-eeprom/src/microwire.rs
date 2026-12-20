//! A 93C66 serial EEPROM of 512 bytes, organised as 512 words of 8 bits (its ORG pin tied to
//! ground) or 256 of 16 bits (ORG tied high), on a Microwire bus: CS, CLK, DI and DO.
//!
//! The protocol is the chip maker's data sheet's: Microchip's "93AA66A/B/C, 93LC66A/B/C,
//! 93C66A/B/C" (DS21795E), Tables 1-3 ("Instruction set for x16 organization") and 1-4 ("... x8
//! organization") and section 2.
//! Bits are taken on rising edges of CLK while CS is high. An instruction is a start bit (the
//! first 1 on DI), two opcode bits and nine address bits, or eight for words of 16 bits; WRITE and
//! WRAL take a word of data more. A READ puts a dummy 0 on DO, then the data from the highest bit
//! down, and goes on to the next address while CS stays high. The chip powers up refusing writes (EWDS) until an EWEN.
//!
//! Programming is self-timed on the chip and takes milliseconds; here it is done at once, and DO
//! says "ready" (1) at once: a simplification. DO is high-impedance while CS is low or no
//! instruction drives it; what a board reads then is its own business ([`Eeprom93c66::output`]
//! gives 1, as a pulled-up line would: a guess, named by each board that uses it).

use forge_state::{StateIo, Stateful};

/// What the chip is doing.
const IDLE: u8 = 0;
/// Taking the opcode and the address.
const COMMAND: u8 = 1;
/// Taking the data of a WRITE or a WRAL.
const DATA: u8 = 2;
/// Putting out data.
const READ: u8 = 3;
/// Done: waiting for CS to fall.
const DONE: u8 = 4;

/// The 93C66, in its x8 ([`Eeprom93c66::new`]) or x16 ([`Eeprom93c66::new_x16`]) organisation.
#[derive(Clone, Debug)]
pub struct Eeprom93c66 {
    /// The 512 bytes; a word of 16 bits has its high byte first.
    data: Vec<u8>,
    /// Bits in a word, 8 or 16: the ORG pin, which a board ties, so it is not in a state.
    word: u8,
    cs: bool,
    clk: bool,
    /// What the chip is doing: one of the constants above.
    phase: u8,
    /// The bits taken so far in this phase, and how many.
    bits: u16,
    count: u8,
    /// The opcode (with its two address bits for the 00 group) and the address.
    opcode: u8,
    address: u16,
    /// The next bit of a READ to put out, from 0 for the word's highest.
    read_bit: u8,
    /// DO.
    out: bool,
    /// Whether ERASE, WRITE, ERAL and WRAL are allowed (EWEN), or not (EWDS).
    writable: bool,
    /// A programming instruction ended since [`Eeprom93c66::take_programmed`] asked; not in a state.
    programmed: bool,
}

impl Default for Eeprom93c66 {
    fn default() -> Self {
        Self::new()
    }
}

impl Eeprom93c66 {
    /// The size in bytes.
    pub const SIZE: usize = 512;

    /// A chip that is erased: every bit 1 (an ERASE "forces all data bits ... to the logical '1'
    /// state", and a new chip is taken to be so: a guess).
    #[must_use]
    pub fn new() -> Self {
        Self {
            data: vec![0xFF; Self::SIZE],
            word: 8,
            cs: false,
            clk: false,
            phase: IDLE,
            bits: 0,
            count: 0,
            opcode: 0,
            address: 0,
            read_bit: 0,
            out: true,
            writable: false,
            programmed: false,
        }
    }

    /// As [`Eeprom93c66::new`], with ORG tied high: 256 words of 16 bits.
    #[must_use]
    pub fn new_x16() -> Self {
        Self { word: 16, ..Self::new() }
    }

    /// Address bits of an instruction: 9, or 8 for words of 16 bits.
    fn address_bits(&self) -> u8 {
        if self.word == 16 { 8 } else { 9 }
    }

    /// The word at `address`.
    fn word_at(&self, address: u16) -> u16 {
        let i = usize::from(address);
        if self.word == 16 {
            u16::from_be_bytes([self.data[i * 2], self.data[i * 2 + 1]])
        } else {
            u16::from(self.data[i])
        }
    }

    /// Stores a word at `address`.
    fn set_word(&mut self, address: u16, value: u16) {
        let i = usize::from(address);
        if self.word == 16 {
            self.data[i * 2..i * 2 + 2].copy_from_slice(&value.to_be_bytes());
        } else {
            self.data[i] = value as u8;
        }
    }

    /// The board drives CS, CLK and DI.
    pub fn wire(&mut self, cs: bool, clk: bool, di: bool) {
        let rise = clk && !self.clk;
        self.clk = clk;
        if !cs {
            // "DO will enter the High-Z state on the falling edge of CS", and the next
            // instruction begins with a start bit.
            self.cs = false;
            self.phase = IDLE;
            self.out = true;
            return;
        }
        self.cs = true;
        if rise {
            self.clock(di);
        }
    }

    /// DO: the data or the ready status, or 1 while nothing drives it.
    #[must_use]
    pub fn output(&self) -> bool {
        self.out
    }

    /// Whether a programming instruction ended since the last call. A board whose program waits
    /// for the chip holds DO low from then on for the time the programming takes.
    pub fn take_programmed(&mut self) -> bool {
        std::mem::take(&mut self.programmed)
    }

    /// The 512 bytes, which the battery-less chip keeps.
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

    /// One rising edge of CLK with CS high.
    fn clock(&mut self, di: bool) {
        match self.phase {
            // "The Start bit is detected by the device if CS and DI are both high with respect to
            // the positive edge of CLK for the first time."
            IDLE => {
                if di {
                    self.phase = COMMAND;
                    self.bits = 0;
                    self.count = 0;
                }
            }
            COMMAND => {
                self.bits = self.bits << 1 | u16::from(di);
                self.count += 1;
                if self.count == self.address_bits() + 2 {
                    self.command();
                }
            }
            DATA => {
                self.bits = self.bits << 1 | u16::from(di);
                self.count += 1;
                if self.count == self.word {
                    let value = self.bits;
                    if self.writable {
                        if self.opcode == 1 {
                            self.set_word(self.address, value);
                        } else {
                            for address in 0..1 << self.address_bits() {
                                self.set_word(address, value);
                            }
                        }
                    }
                    self.finish();
                }
            }
            READ => {
                let word = self.word_at(self.address);
                self.out = word >> (self.word - 1 - self.read_bit) & 1 != 0;
                self.read_bit += 1;
                if self.read_bit == self.word {
                    self.read_bit = 0;
                    self.address = (self.address + 1) & ((1 << self.address_bits()) - 1);
                }
            }
            _ => {}
        }
    }

    /// The opcode and address are in: Table 1-3 or 1-4.
    fn command(&mut self) {
        let address_bits = self.address_bits();
        let opcode = (self.bits >> address_bits & 3) as u8;
        self.address = self.bits & ((1 << address_bits) - 1);
        match opcode {
            // READ: "A dummy zero bit precedes the 8-bit ... output string."
            2 => {
                self.phase = READ;
                self.read_bit = 0;
                self.out = false;
            }
            // WRITE.
            1 => self.take_data(1),
            // ERASE.
            3 => {
                if self.writable {
                    self.set_word(self.address, 0xFFFF);
                }
                self.finish();
            }
            // The 00 group, by the two highest address bits: 11 EWEN, 00 EWDS, 10 ERAL, 01 WRAL.
            _ => match self.address >> (address_bits - 2) {
                3 => {
                    self.writable = true;
                    self.phase = DONE;
                }
                0 => {
                    self.writable = false;
                    self.phase = DONE;
                }
                2 => {
                    if self.writable {
                        self.data.fill(0xFF);
                    }
                    self.finish();
                }
                _ => self.take_data(0),
            },
        }
    }

    /// WRITE (`opcode` 1) or WRAL (0): a word of data follows.
    fn take_data(&mut self, opcode: u8) {
        self.opcode = opcode;
        self.phase = DATA;
        self.bits = 0;
        self.count = 0;
    }

    /// A programming instruction is done: DO says ready.
    fn finish(&mut self) {
        self.phase = DONE;
        self.out = true;
        self.programmed = self.writable;
    }
}

impl Stateful for Eeprom93c66 {
    fn state(&mut self, io: &mut StateIo) {
        io.bytes(&mut self.data);
        self.cs.state(io);
        self.clk.state(io);
        self.phase.state(io);
        self.bits.state(io);
        self.count.state(io);
        self.opcode.state(io);
        self.address.state(io);
        self.read_bit.state(io);
        self.out.state(io);
        self.writable.state(io);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clocks `count` bits of `bits` in, the highest first.
    fn send(chip: &mut Eeprom93c66, bits: u32, count: u32) {
        for n in (0..count).rev() {
            let di = bits >> n & 1 != 0;
            chip.wire(true, false, di);
            chip.wire(true, true, di);
        }
    }

    fn deselect(chip: &mut Eeprom93c66) {
        chip.wire(false, false, false);
    }

    #[test]
    fn words_of_16_bits_are_written_and_read_in_order() {
        let mut chip = Eeprom93c66::new_x16();
        send(&mut chip, 0b100_1100_0000, 11);
        deselect(&mut chip);
        send(&mut chip, 0b101_0000_0011, 11);
        send(&mut chip, 0xA51C, 16);
        assert!(chip.output());
        deselect(&mut chip);
        assert_eq!(chip.data()[6..8], [0xA5, 0x1C]);

        send(&mut chip, 0b110_0000_0010, 11);
        assert!(!chip.output());
        let mut read = 0u32;
        for _ in 0..32 {
            send(&mut chip, 0, 1);
            read = read << 1 | u32::from(chip.output());
        }
        assert_eq!(read, 0xFFFF_A51C);
    }

    #[test]
    fn a_write_before_ewen_changes_nothing() {
        let mut chip = Eeprom93c66::new_x16();
        send(&mut chip, 0b101_0000_0011, 11);
        send(&mut chip, 0x1234, 16);
        assert_eq!(chip.data()[6..8], [0xFF, 0xFF]);
    }
}
