//! Serial EEPROMs on a two-wire bus (I²C): a 24C02 (256 bytes, addressed by a device byte and a
//! word address) and Xicor's X24C01 (128 bytes, whose first byte is the word address itself).
//!
//! A board gives it the levels of the clock (SCL) and data (SDA) lines after each change, and
//! reads back what it drives on SDA. The memory is the board's, passed in at each call, so that a
//! board can keep it with the rest of what a battery keeps.
//!
//! The protocol is from the chips' data sheets: Atmel's AT24C01D/AT24C02D (document 8871F) for
//! the 24C02, and Xicor's X24C01 for the X24C01. Each rule names the section it rests on.
//!
//! A write is kept in the chip's page buffer and goes to the memory at the stop condition, as the
//! data sheets say; the self-timed write cycle (up to 5 ms) is not emulated, so the chip answers
//! again at once.

use forge_state::{StateIo, Stateful};

/// Which chip it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    /// A 24C02: a device byte of %1010 A2 A1 A0 R/W, then a word address; 8-byte pages
    /// (AT24C02D: "8-byte Page Write Mode"). `device` is its A2-A0 pins.
    C24C02 {
        /// The value of its A2, A1 and A0 pins.
        device: u8,
    },
    /// Xicor's X24C01: "a start condition followed by a seven bit word address and a R/W bit";
    /// 4-byte pages ("Four Byte Page Write Mode").
    X24C01,
}

impl Chip {
    /// Bytes of memory.
    #[must_use]
    pub const fn size(self) -> usize {
        match self {
            Self::C24C02 { .. } => 256,
            Self::X24C01 => 128,
        }
    }

    /// Bytes in a page write.
    const fn page(self) -> u8 {
        match self {
            Self::C24C02 { .. } => 8,
            Self::X24C01 => 4,
        }
    }
}

/// Where the chip is in a transfer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// Waiting for a start condition.
    #[default]
    Standby,
    /// Taking the first byte: the device byte, or the X24C01's word address.
    First,
    /// Taking the 24C02's word address.
    Word,
    /// Taking data to write.
    Write,
    /// Sending data.
    Read,
}

impl Phase {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::First,
            2 => Self::Word,
            3 => Self::Write,
            4 => Self::Read,
            _ => Self::Standby,
        }
    }
}

/// A serial EEPROM's state, without its memory.
#[derive(Clone, Debug)]
pub struct Eeprom {
    chip: Chip,
    /// The lines' last levels.
    scl: bool,
    sda: bool,
    /// What the chip drives on SDA: false pulls it low, true leaves it to the pull-up.
    out: bool,
    phase: Phase,
    /// Bits taken or sent in this byte. In [`Phase::Read`], 9 is the master's acknowledge clock.
    bits: u8,
    /// The byte coming in or going out.
    shift: u8,
    /// The chip acknowledges on the clock after a byte, and then goes to `next`.
    acking: bool,
    next: Phase,
    /// The address counter.
    address: u8,
    /// The page buffer: bytes waiting for the stop condition, with a bit for each one that is
    /// there, and the page that they are in.
    page: [u8; 8],
    page_mask: u8,
    page_base: u8,
}

impl Eeprom {
    /// A chip at power-on, waiting for a start condition with both lines high.
    #[must_use]
    pub fn new(chip: Chip) -> Self {
        Self {
            chip,
            scl: true,
            sda: true,
            out: true,
            phase: Phase::Standby,
            bits: 0,
            shift: 0,
            acking: false,
            next: Phase::Standby,
            address: 0,
            page: [0; 8],
            page_mask: 0,
            page_base: 0,
        }
    }

    /// Which chip it is.
    #[must_use]
    pub fn chip(&self) -> Chip {
        self.chip
    }

    /// What the chip drives on SDA now: false when it pulls the line low.
    #[must_use]
    pub fn output(&self) -> bool {
        self.out
    }

    /// The lines are now at `scl` and `sda` (SDA as the bus has it: low when anything pulls it
    /// low). `memory` is the chip's memory, [`Chip::size`] bytes.
    ///
    /// When both change in one call, SDA is taken to change first while SCL is low, or last
    /// after SCL fell: data is set up before a rise and held after a fall, as a master must.
    pub fn update(&mut self, scl: bool, sda: bool, memory: &mut [u8]) {
        let (old_scl, old_sda) = (self.scl, self.sda);
        self.scl = scl;
        self.sda = sda;
        if old_scl && scl {
            // "Start Condition": SDA falls while SCL is high; "Stop Condition": SDA rises.
            if old_sda && !sda {
                self.start();
            } else if !old_sda && sda {
                self.stop(memory);
            }
        } else if !old_scl && scl {
            self.rise(sda, memory);
        } else if old_scl && !scl {
            self.fall(memory);
        }
    }

    /// A start condition: whatever was going on ends, without writing ("Page Write": the write
    /// cycle starts at the stop condition).
    fn start(&mut self) {
        self.phase = Phase::First;
        self.bits = 0;
        self.shift = 0;
        self.acking = false;
        self.out = true;
        self.page_mask = 0;
    }

    /// A stop condition: the page buffer is written, and the chip waits for a start.
    fn stop(&mut self, memory: &mut [u8]) {
        for i in 0..self.chip.page() {
            if self.page_mask & (1 << i) != 0 {
                memory[usize::from(self.page_base + i)] = self.page[usize::from(i)];
            }
        }
        self.page_mask = 0;
        self.phase = Phase::Standby;
        self.acking = false;
        self.out = true;
    }

    /// SCL rises: the receiver takes a bit.
    fn rise(&mut self, sda: bool, memory: &[u8]) {
        match self.phase {
            Phase::Standby => {}
            Phase::Read => {
                // "Sequential Read": an acknowledge from the master asks for the next byte, from
                // the next address, rolling over at the end; without one the chip stops. The
                // counter keeps "the last address accessed ... incremented by one" either way
                // (AT24C02D, "Current Address Read").
                if self.bits == 9 {
                    self.address = self.wrap(usize::from(self.address) + 1);
                    if sda {
                        self.phase = Phase::Standby;
                    } else {
                        self.shift = memory[usize::from(self.address)];
                        self.bits = 0;
                    }
                }
            }
            _ if self.acking => {}
            _ => {
                if self.bits < 8 {
                    self.shift = self.shift << 1 | u8::from(sda);
                    self.bits += 1;
                }
            }
        }
    }

    /// SCL falls: the transmitter puts out its next bit.
    fn fall(&mut self, memory: &mut [u8]) {
        if self.acking {
            self.acking = false;
            self.out = true;
            self.phase = self.next;
            self.bits = 0;
            self.shift = 0;
            if self.phase == Phase::Read {
                self.shift = memory[usize::from(self.address)];
                self.send();
            }
            return;
        }
        match self.phase {
            Phase::Read => self.send(),
            Phase::First | Phase::Word | Phase::Write if self.bits == 8 => self.byte(),
            _ => {}
        }
    }

    /// Puts out the next bit of a byte that is read, most significant first, then lets SDA go
    /// for the master's acknowledge.
    fn send(&mut self) {
        if self.bits < 8 {
            self.out = self.shift >> (7 - self.bits) & 1 != 0;
            self.bits += 1;
        } else if self.bits == 8 {
            self.out = true;
            self.bits = 9;
        }
    }

    /// The address in the chip's memory.
    fn wrap(&self, address: usize) -> u8 {
        (address % self.chip.size()) as u8
    }

    /// A whole byte came in.
    fn byte(&mut self) {
        let got = self.shift;
        match (self.phase, self.chip) {
            // AT24C02D, "Device Addressing": %1010, then the A2-A0 pins, then R/W. A device byte
            // that is not the chip's is not acknowledged, and the chip waits for the next start.
            (Phase::First, Chip::C24C02 { device }) => {
                if got & 0xF0 == 0xA0 && got >> 1 & 7 == device {
                    self.ack(if got & 1 != 0 { Phase::Read } else { Phase::Word });
                } else {
                    self.phase = Phase::Standby;
                }
            }
            // X24C01: "a seven bit word address and a R/W bit".
            (Phase::First, Chip::X24C01) => {
                self.address = got >> 1;
                self.ack(if got & 1 != 0 { Phase::Read } else { Phase::Write });
            }
            (Phase::Word, _) => {
                self.address = self.wrap(usize::from(got));
                self.ack(Phase::Write);
            }
            // "Page Write": the low bits of the address go up after each byte, and roll over
            // within the page.
            _ => {
                let page = self.chip.page();
                let offset = self.address & (page - 1);
                self.page_base = self.address - offset;
                self.page[usize::from(offset)] = got;
                self.page_mask |= 1 << offset;
                self.address = self.page_base | (offset + 1) & (page - 1);
                self.ack(Phase::Write);
            }
        }
    }

    /// The chip pulls SDA low for the next clock, then goes to `next`.
    fn ack(&mut self, next: Phase) {
        self.out = false;
        self.acking = true;
        self.next = next;
    }
}

impl Stateful for Eeprom {
    fn state(&mut self, io: &mut StateIo) {
        self.scl.state(io);
        self.sda.state(io);
        self.out.state(io);
        let mut phase = self.phase as u8;
        phase.state(io);
        self.phase = Phase::from_u8(phase);
        self.bits.state(io);
        self.shift.state(io);
        self.acking.state(io);
        let mut next = self.next as u8;
        next.state(io);
        self.next = Phase::from_u8(next);
        self.address.state(io);
        self.page.state(io);
        self.page_mask.state(io);
        self.page_base.state(io);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A master on the bus, for tests: it drives SDA, and sees the AND of its line and the chip's.
    struct Master<'a> {
        chip: &'a mut Eeprom,
        memory: &'a mut [u8],
        scl: bool,
        sda: bool,
    }

    impl<'a> Master<'a> {
        fn new(chip: &'a mut Eeprom, memory: &'a mut [u8]) -> Self {
            Self { chip, memory, scl: true, sda: true }
        }

        fn set(&mut self, scl: bool, sda: bool) {
            self.scl = scl;
            self.sda = sda;
            let line = sda && self.chip.output();
            self.chip.update(scl, line, self.memory);
        }

        fn start(&mut self) {
            self.set(true, true);
            self.set(true, false);
            self.set(false, false);
        }

        fn stop(&mut self) {
            self.set(false, false);
            self.set(true, false);
            self.set(true, true);
        }

        /// Sends a byte, most significant bit first; true when the chip acknowledged it.
        fn send(&mut self, byte: u8) -> bool {
            for i in (0..8).rev() {
                let bit = byte >> i & 1 != 0;
                self.set(false, bit);
                self.set(true, bit);
                self.set(false, bit);
            }
            self.set(false, true);
            self.set(true, true);
            let ack = !self.chip.output();
            self.set(false, true);
            ack
        }

        /// Takes a byte, and acknowledges it when `more`.
        fn take(&mut self, more: bool) -> u8 {
            let mut byte = 0;
            for _ in 0..8 {
                self.set(false, true);
                self.set(true, true);
                byte = byte << 1 | u8::from(self.chip.output());
            }
            self.set(false, !more);
            self.set(true, !more);
            self.set(false, !more);
            byte
        }
    }

    fn c02() -> (Eeprom, Vec<u8>) {
        (Eeprom::new(Chip::C24C02 { device: 0 }), vec![0xFF; 256])
    }

    #[test]
    fn a_24c02_writes_a_byte_at_the_stop_and_reads_it_back() {
        let (mut chip, mut memory) = c02();
        let mut m = Master::new(&mut chip, &mut memory);
        m.start();
        assert!(m.send(0xA0));
        assert!(m.send(0x42));
        assert!(m.send(0x5A));
        assert_eq!(m.memory[0x42], 0xFF, "not before the stop");
        m.stop();
        assert_eq!(m.memory[0x42], 0x5A);
        m.start();
        assert!(m.send(0xA0));
        assert!(m.send(0x42));
        m.start();
        assert!(m.send(0xA1));
        assert_eq!(m.take(false), 0x5A);
        m.stop();
    }

    #[test]
    fn a_24c02_does_not_answer_another_device_address() {
        let (mut chip, mut memory) = c02();
        let mut m = Master::new(&mut chip, &mut memory);
        m.start();
        assert!(!m.send(0xA2));
        assert!(!m.send(0x00));
        m.stop();
        m.start();
        assert!(!m.send(0x50));
    }

    #[test]
    fn a_24c02_page_write_rolls_over_within_8_bytes() {
        let (mut chip, mut memory) = c02();
        let mut m = Master::new(&mut chip, &mut memory);
        m.start();
        m.send(0xA0);
        m.send(0x16);
        for v in 1..=4 {
            assert!(m.send(v));
        }
        m.stop();
        assert_eq!(&m.memory[0x10..0x18], [3, 4, 0xFF, 0xFF, 0xFF, 0xFF, 1, 2]);
    }

    #[test]
    fn a_24c02_sequential_read_goes_on_while_acknowledged_and_rolls_over() {
        let (mut chip, mut memory) = c02();
        memory[0xFF] = 7;
        memory[0x00] = 8;
        let mut m = Master::new(&mut chip, &mut memory);
        m.start();
        m.send(0xA0);
        m.send(0xFF);
        m.start();
        m.send(0xA1);
        assert_eq!([m.take(true), m.take(false)], [7, 8]);
        m.stop();
        // Current address read: the address after the last byte read.
        m.start();
        m.send(0xA1);
        assert_eq!(m.take(false), 0xFF);
    }

    #[test]
    fn a_start_without_a_stop_writes_nothing() {
        let (mut chip, mut memory) = c02();
        let mut m = Master::new(&mut chip, &mut memory);
        m.start();
        m.send(0xA0);
        m.send(0x00);
        m.send(0x12);
        m.start();
        m.stop();
        assert_eq!(m.memory[0], 0xFF);
    }

    #[test]
    fn an_x24c01_takes_the_word_address_in_its_first_byte() {
        let mut chip = Eeprom::new(Chip::X24C01);
        let mut memory = vec![0; 128];
        let mut m = Master::new(&mut chip, &mut memory);
        m.start();
        assert!(m.send(0x05 << 1));
        assert!(m.send(0x99));
        m.stop();
        assert_eq!(m.memory[5], 0x99);
        m.start();
        assert!(m.send(0x05 << 1 | 1));
        assert_eq!(m.take(false), 0x99);
        m.stop();
    }

    #[test]
    fn an_x24c01_page_write_rolls_over_within_4_bytes() {
        let mut chip = Eeprom::new(Chip::X24C01);
        let mut memory = vec![0; 128];
        let mut m = Master::new(&mut chip, &mut memory);
        m.start();
        m.send(0x0E << 1);
        for v in 1..=3 {
            m.send(v);
        }
        m.stop();
        assert_eq!(&m.memory[0x0C..0x10], [3, 0, 1, 2]);
    }

    #[test]
    fn a_read_that_is_not_acknowledged_ends_the_transfer() {
        let mut chip = Eeprom::new(Chip::X24C01);
        let mut memory = vec![0x55; 128];
        let mut m = Master::new(&mut chip, &mut memory);
        m.start();
        m.send(1);
        m.take(false);
        assert_eq!(m.take(false), 0xFF, "the chip lets SDA go");
    }
}
