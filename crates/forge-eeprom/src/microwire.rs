//! A 93C66 serial EEPROM of 512 bytes, organised as 512 words of 8 bits (its ORG pin tied to
//! ground), on a Microwire bus: CS, CLK, DI and DO.
//!
//! The protocol is the chip maker's data sheet's: Microchip's "93AA66A/B/C, 93LC66A/B/C,
//! 93C66A/B/C" (DS21795E), Table 1-4 ("Instruction set for x8 organization") and section 2.
//! Bits are taken on rising edges of CLK while CS is high. An instruction is a start bit (the
//! first 1 on DI), two opcode bits and nine address bits; WRITE and WRAL take eight data bits
//! more. A READ puts a dummy 0 on DO, then the data from bit 7 down, and goes on to the next
//! address while CS stays high. The chip powers up refusing writes (EWDS) until an EWEN.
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

/// The 93C66, in its x8 organisation.
#[derive(Clone, Debug)]
pub struct Eeprom93c66 {
    /// The 512 bytes.
    data: Vec<u8>,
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
    /// The next bit of a READ to put out, 0 to 7, from bit 7 down.
    read_bit: u8,
    /// DO.
    out: bool,
    /// Whether ERASE, WRITE, ERAL and WRAL are allowed (EWEN), or not (EWDS).
    writable: bool,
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
                if self.count == 11 {
                    self.command();
                }
            }
            DATA => {
                self.bits = self.bits << 1 | u16::from(di);
                self.count += 1;
                if self.count == 8 {
                    let value = self.bits as u8;
                    if self.writable {
                        if self.opcode == 1 {
                            self.data[usize::from(self.address)] = value;
                        } else {
                            self.data.fill(value);
                        }
                    }
                    self.finish();
                }
            }
            READ => {
                let byte = self.data[usize::from(self.address)];
                self.out = byte >> (7 - self.read_bit) & 1 != 0;
                self.read_bit += 1;
                if self.read_bit == 8 {
                    self.read_bit = 0;
                    self.address = (self.address + 1) % Self::SIZE as u16;
                }
            }
            _ => {}
        }
    }

    /// The opcode and address are in: Table 1-4.
    fn command(&mut self) {
        let opcode = (self.bits >> 9 & 3) as u8;
        self.address = self.bits & 0x1FF;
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
                    self.data[usize::from(self.address)] = 0xFF;
                }
                self.finish();
            }
            // The 00 group, by A8 and A7: 11 EWEN, 00 EWDS, 10 ERAL, 01 WRAL.
            _ => match self.address >> 7 {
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

    /// WRITE (`opcode` 1) or WRAL (0): eight data bits follow.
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
