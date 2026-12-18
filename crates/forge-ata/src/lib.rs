//! **An ATA (IDE) hard disk** as the board it is cabled to sees it: the task file registers, the
//! commands that a game's code gives a hard disk, PIO transfers through the data register, DMA
//! transfers for a board that has a DMA engine, and the interrupt line. It knows no console.
//!
//! The disk's sectors come from an [`Image`], such as `forge-disc`'s hard-disk CHD. **The image
//! is never written:** what the game writes is kept by the drive in memory, over the image, and in
//! its savestate ([`AtaDrive::written`]), so the player's file stays as it is.
//!
//! It is written from the public ATA standards: *AT Attachment Interface for Disk Drives* (ANSI
//! X3.221-1994, ATA-1), *AT Attachment Interface with Extensions* (ANSI X3.279-1996, ATA-2) and
//! *AT Attachment with Packet Interface Extension* (ANSI NCITS 317-1998, ATA/ATAPI-4). Each rule names
//! the command or the protocol of the standard that it rests on.
//!
//! # Time
//!
//! A drive takes time to seek and to read; a game waits for it by polling Status (BSY, DRQ) or by
//! its interrupt. The drive counts time in the board's own ticks ([`Timing`]); the board calls
//! [`AtaDrive::advance`] as its clock runs and can ask [`AtaDrive::busy_ticks`] when the drive
//! will next change. With [`Timing::INSTANT`] (the default) every step is done at once, and BSY is
//! never seen.
//!
//! # What a board does
//!
//! - Register reads and writes with [`AtaDrive::read`] and [`AtaDrive::write`] (Command Block,
//!   addresses 1 to 7 of CS0), [`AtaDrive::read_data`] and [`AtaDrive::write_data`] for the 16-bit
//!   data register (address 0), and [`AtaDrive::read_alt_status`] and
//!   [`AtaDrive::write_control`] for the Control Block (address 6 of CS1).
//! - Its interrupt input follows [`AtaDrive::irq`] (INTRQ, gated by nIEN).
//! - A board with DMA moves words while [`AtaDrive::dmarq`] is true, with [`AtaDrive::dma_read`]
//!   and [`AtaDrive::dma_write`], or many at once with [`AtaDrive::dma_read_bytes`].
//! - Two drives on one cable are both written to, and only the one whose device number the
//!   Device/Head register selects answers reads and runs commands ([`AtaDrive::new`]).
#![forbid(unsafe_code)]

mod identify;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use forge_state::{StateIo, Stateful};

pub use identify::{IDENTIFY_WORDS, MAX_MULTIPLE, put_text};

/// Bytes in a sector of an ATA disk.
pub const SECTOR: usize = 512;

/// Status register bits.
pub mod status {
    /// Busy: the drive owns the registers.
    pub const BSY: u8 = 0x80;
    /// Device ready.
    pub const DRDY: u8 = 0x40;
    /// Device fault.
    pub const DF: u8 = 0x20;
    /// Device seek complete.
    pub const DSC: u8 = 0x10;
    /// Data request: a word can be moved through the data register.
    pub const DRQ: u8 = 0x08;
    /// The command ended with an error, which the Error register says.
    pub const ERR: u8 = 0x01;
}

/// Error register bits.
pub mod error {
    /// A sector's address mark was not found.
    pub const AMNF: u8 = 0x01;
    /// The command was aborted: not supported, or not allowed now.
    pub const ABRT: u8 = 0x04;
    /// The sector asked for is not on the disk.
    pub const IDNF: u8 = 0x10;
    /// A sector could not be read.
    pub const UNC: u8 = 0x40;
}

/// Command Block register addresses.
pub mod reg {
    /// Data (16 bits).
    pub const DATA: u8 = 0;
    /// Error when read, Features when written.
    pub const ERROR_FEATURES: u8 = 1;
    /// Sector Count.
    pub const SECTOR_COUNT: u8 = 2;
    /// Sector Number, or LBA bits 0 to 7.
    pub const SECTOR_NUMBER: u8 = 3;
    /// Cylinder Low, or LBA bits 8 to 15.
    pub const CYLINDER_LOW: u8 = 4;
    /// Cylinder High, or LBA bits 16 to 23.
    pub const CYLINDER_HIGH: u8 = 5;
    /// Device/Head: LBA mode (bit 6), device number (bit 4), head or LBA bits 24 to 27.
    pub const DEVICE_HEAD: u8 = 6;
    /// Status when read, Command when written.
    pub const STATUS_COMMAND: u8 = 7;
}

/// Device Control register bits.
pub mod control {
    /// Software reset, held while set.
    pub const SRST: u8 = 0x04;
    /// Interrupts disabled: INTRQ is not driven.
    pub const NIEN: u8 = 0x02;
}

/// Where a drive's sectors come from.
pub trait Image: Send {
    /// How many sectors there are.
    fn sectors(&self) -> u64;
    /// Cylinders, heads and sectors per track, as the drive reports them by default.
    fn geometry(&self) -> (u32, u32, u32);
    /// Reads one sector.
    ///
    /// # Errors
    ///
    /// When the sector cannot be read.
    fn read(&mut self, lba: u64, bytes: &mut [u8; SECTOR]) -> std::io::Result<()>;
    /// The drive's own IDENTIFY DEVICE data, when the image keeps it.
    fn identify(&self) -> Option<[u16; IDENTIFY_WORDS]> {
        None
    }
}

impl Image for forge_disc::HardDisk {
    fn sectors(&self) -> u64 {
        Self::sectors(self)
    }

    fn geometry(&self) -> (u32, u32, u32) {
        let g = Self::geometry(self);
        (g.cylinders, g.heads, g.sectors)
    }

    fn read(&mut self, lba: u64, bytes: &mut [u8; SECTOR]) -> std::io::Result<()> {
        Self::read(self, lba, bytes)
    }

    fn identify(&self) -> Option<[u16; IDENTIFY_WORDS]> {
        let bytes = self.ident()?;
        let mut words = [0u16; IDENTIFY_WORDS];
        for (word, pair) in words.iter_mut().zip(bytes.as_chunks::<2>().0) {
            *word = u16::from_le_bytes(*pair);
        }
        (bytes.len() >= SECTOR).then_some(words)
    }
}

/// A disk image held in memory, every sector in order (for tests, or a disk a board makes).
#[derive(Clone, Debug)]
pub struct MemoryImage {
    bytes: Vec<u8>,
    geometry: (u32, u32, u32),
}

impl MemoryImage {
    /// A disk of `cylinders * heads * sectors` sectors, from `bytes` and zeros after them.
    #[must_use]
    pub fn new(mut bytes: Vec<u8>, cylinders: u32, heads: u32, sectors: u32) -> Self {
        let total = cylinders as usize * heads as usize * sectors as usize;
        bytes.resize(total * SECTOR, 0);
        Self { bytes, geometry: (cylinders, heads, sectors) }
    }
}

impl Image for MemoryImage {
    fn sectors(&self) -> u64 {
        (self.bytes.len() / SECTOR) as u64
    }

    fn geometry(&self) -> (u32, u32, u32) {
        self.geometry
    }

    fn read(&mut self, lba: u64, bytes: &mut [u8; SECTOR]) -> std::io::Result<()> {
        let at = usize::try_from(lba).ok().and_then(|lba| lba.checked_mul(SECTOR));
        let from = at.and_then(|at| self.bytes.get(at..at + SECTOR)).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "no such sector")
        })?;
        bytes.copy_from_slice(from);
        Ok(())
    }
}

/// How long the drive takes, in the board's ticks. A board with a drive that games time picks
/// these from the drive's data sheet or from what its games wait for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    /// From a command to its first data or its end (seek and command overhead).
    pub command: u64,
    /// For each sector read or written.
    pub sector: u64,
    /// From the end of a software or hardware reset until the drive is ready.
    pub reset: u64,
}

impl Timing {
    /// Every step done at once.
    pub const INSTANT: Self = Self { command: 0, sector: 0, reset: 0 };
}

/// What the drive is doing with the data register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// Nothing: no data moves.
    #[default]
    Idle,
    /// Busy until [`AtaDrive::busy`] runs out, then [`AtaDrive::then`] is done.
    Busy,
    /// The host reads a block from the buffer (PIO).
    PioIn,
    /// The host writes a block into the buffer (PIO).
    PioOut,
    /// A DMA engine reads a block from the buffer.
    DmaIn,
    /// A DMA engine writes a block into the buffer.
    DmaOut,
}

forge_state::state_enum!(Phase { Idle, Busy, PioIn, PioOut, DmaIn, DmaOut });

/// What is done when the drive stops being busy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Then {
    /// The command ends well, with an interrupt.
    #[default]
    Complete,
    /// The next block is read into the buffer and offered to the host.
    ReadBlock,
    /// The block in the buffer is written, and the next one asked for or the command ended.
    WriteBlock,
    /// A reset ends: the drive is ready, with its signature in the registers.
    ResetDone,
    /// The buffer is offered to the host as one block (IDENTIFY DEVICE, READ BUFFER).
    OfferBuffer,
    /// The host is asked for the first block of a write.
    AskFirstBlock,
}

forge_state::state_enum!(Then {
    Complete,
    ReadBlock,
    WriteBlock,
    ResetDone,
    OfferBuffer,
    AskFirstBlock
});

/// One ATA hard disk.
pub struct AtaDrive {
    image: Option<Box<dyn Image>>,
    /// Sectors the game wrote, over the image's.
    written: BTreeMap<u32, Box<[u8; SECTOR]>>,
    /// IDENTIFY DEVICE's words that do not change.
    identify: [u16; IDENTIFY_WORDS],
    /// 0 or 1: the device number that the Device/Head register's bit 4 selects.
    device: u8,
    timing: Timing,
    /// Default cylinders, heads and sectors per track.
    native: (u32, u32, u32),
    sectors: u64,

    error: u8,
    features: u8,
    count: u8,
    sector: u8,
    cyl_low: u8,
    cyl_high: u8,
    device_head: u8,
    status: u8,
    control: u8,
    /// Heads and sectors per track that INITIALIZE DEVICE PARAMETERS set.
    logical_heads: u8,
    logical_sectors: u8,
    /// Sectors per block of READ/WRITE MULTIPLE (0: not enabled).
    multiple: u8,
    /// The transfer mode SET FEATURES last chose (its Sector Count value).
    transfer_mode: u8,
    /// Whether write caching is on (SET FEATURES 02h and 82h): it changes nothing here.
    write_cache: bool,

    phase: Phase,
    then: Then,
    /// Ticks left until the drive stops being busy.
    busy: u64,
    command: u8,
    /// The next sector the command moves.
    lba: u32,
    /// Sectors the command still has to move, this block's included.
    remaining: u32,
    /// Sectors in a block of this command.
    block_sectors: u32,
    /// The bytes of the current block, and how far the host is in them.
    buffer: Vec<u8>,
    pos: usize,
    /// INTRQ, before nIEN gates it.
    intrq: bool,
}

impl std::fmt::Debug for AtaDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AtaDrive")
            .field("device", &self.device)
            .field("sectors", &self.sectors)
            .field("status", &self.status)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

impl AtaDrive {
    /// A drive as device `device` (0 or 1) on its cable, with `image`'s sectors, powered on.
    /// With no image there is no disk, and every command that moves sectors fails with IDNF.
    #[must_use]
    pub fn new(image: Option<Box<dyn Image>>, device: u8) -> Self {
        let native = image.as_ref().map_or((0, 0, 0), |image| image.geometry());
        let sectors = image.as_ref().map_or(0, |image| image.sectors()).min(u64::from(u32::MAX));
        let identify = image
            .as_ref()
            .and_then(|image| image.identify())
            .unwrap_or_else(|| identify::words(native, sectors));
        let mut drive = Self {
            image,
            written: BTreeMap::new(),
            identify,
            device: device & 1,
            timing: Timing::INSTANT,
            native,
            sectors,
            error: 0,
            features: 0,
            count: 0,
            sector: 0,
            cyl_low: 0,
            cyl_high: 0,
            device_head: 0,
            status: 0,
            control: 0,
            logical_heads: 0,
            logical_sectors: 0,
            multiple: 0,
            transfer_mode: 0,
            write_cache: true,
            phase: Phase::Idle,
            then: Then::Complete,
            busy: 0,
            command: 0,
            lba: 0,
            remaining: 0,
            block_sectors: 0,
            buffer: Vec::with_capacity(SECTOR * usize::from(MAX_MULTIPLE)),
            pos: 0,
            intrq: false,
        };
        drive.power_on();
        drive
    }

    /// Sets how long the drive takes ([`Timing`]).
    #[must_use]
    pub const fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// Replaces the IDENTIFY DEVICE words that a board's games expect (such as a model name that
    /// a game checks). Words 54 to 59, 63 and 88, which commands change, are still the drive's.
    pub fn set_identify(&mut self, words: [u16; IDENTIFY_WORDS]) {
        self.identify = words;
    }

    /// The IDENTIFY DEVICE data as the drive would send it now.
    #[must_use]
    pub fn identify(&self) -> [u16; IDENTIFY_WORDS] {
        let (cylinders, heads, sectors) = self.logical_geometry();
        identify::with_current(
            self.identify,
            (cylinders, heads, sectors),
            self.multiple,
            self.transfer_mode,
        )
    }

    /// How many sectors the disk has.
    #[must_use]
    pub const fn sectors(&self) -> u64 {
        self.sectors
    }

    /// The hardware reset (RESET- asserted and released): power-on defaults.
    pub fn reset(&mut self) {
        self.power_on();
    }

    fn power_on(&mut self) {
        self.multiple = 0;
        self.transfer_mode = 0;
        self.write_cache = true;
        self.logical_heads = self.native.1.min(16) as u8;
        self.logical_sectors = self.native.2.min(255) as u8;
        self.control = 0;
        self.features = 0;
        self.device_head = 0;
        self.start_reset();
    }

    /// The drive goes busy and ends with its signature.
    fn start_reset(&mut self) {
        self.command = 0;
        self.phase = Phase::Busy;
        self.then = Then::ResetDone;
        self.status = status::BSY;
        self.intrq = false;
        self.busy = self.timing.reset;
        if self.busy == 0 {
            self.finish();
        }
    }

    fn signature(&mut self) {
        // Diagnostic code 01h: device 0 passed (and device 1, if any, said nothing else), as EXECUTE DEVICE DIAGNOSTIC defines it.
        self.error = 0x01;
        self.count = 1;
        self.sector = 1;
        self.cyl_low = 0;
        self.cyl_high = 0;
        self.device_head &= 0x10;
    }

    /// Whether the Device/Head register selects this drive.
    const fn selected(&self) -> bool {
        (self.device_head >> 4) & 1 == self.device
    }

    /// Reads a Command Block register (1 to 7). Reading Status clears a pending interrupt
    ///. A drive that is not selected reads as 0.
    pub fn read(&mut self, address: u8) -> u8 {
        if !self.selected() {
            return 0;
        }
        match address & 7 {
            reg::DATA => self.read_data() as u8,
            reg::ERROR_FEATURES => self.error,
            reg::SECTOR_COUNT => self.count,
            reg::SECTOR_NUMBER => self.sector,
            reg::CYLINDER_LOW => self.cyl_low,
            reg::CYLINDER_HIGH => self.cyl_high,
            reg::DEVICE_HEAD => self.device_head | 0xA0,
            _ => {
                self.intrq = false;
                self.status
            }
        }
    }

    /// Reads Alternate Status: Status without clearing the interrupt.
    #[must_use]
    pub const fn read_alt_status(&self) -> u8 {
        if self.selected() { self.status } else { 0 }
    }

    /// Writes a Command Block register (1 to 7). Every drive on the cable takes the writes, and
    /// only the selected one runs a command. Writes while BSY is set are not taken.
    pub fn write(&mut self, address: u8, value: u8) {
        let address = address & 7;
        if address == reg::DATA {
            self.write_data(u16::from(value));
            return;
        }
        if self.status & status::BSY != 0 {
            return;
        }
        match address {
            reg::ERROR_FEATURES => self.features = value,
            reg::SECTOR_COUNT => self.count = value,
            reg::SECTOR_NUMBER => self.sector = value,
            reg::CYLINDER_LOW => self.cyl_low = value,
            reg::CYLINDER_HIGH => self.cyl_high = value,
            reg::DEVICE_HEAD => self.device_head = value & 0x5F,
            _ => {
                if self.selected() {
                    self.run(value);
                }
            }
        }
    }

    /// Writes Device Control. Setting SRST holds the drive in reset; clearing it starts it again
    /// with its signature, keeping its multiple mode and geometry.
    pub fn write_control(&mut self, value: u8) {
        let was_reset = self.control & control::SRST != 0;
        self.control = value & (control::SRST | control::NIEN);
        let reset = self.control & control::SRST != 0;
        if reset && !was_reset {
            self.phase = Phase::Busy;
            self.then = Then::ResetDone;
            self.status = status::BSY;
            self.intrq = false;
            self.busy = u64::MAX;
        } else if was_reset && !reset {
            self.start_reset();
        }
    }

    /// The interrupt line (INTRQ), unless nIEN keeps the drive from driving it.
    #[inline]
    #[must_use]
    pub const fn irq(&self) -> bool {
        self.intrq && self.control & control::NIEN == 0 && self.selected()
    }

    /// Whether the drive asks a DMA engine to move a word (DMARQ).
    #[inline]
    #[must_use]
    pub const fn dmarq(&self) -> bool {
        matches!(self.phase, Phase::DmaIn | Phase::DmaOut)
    }

    /// Ticks until the drive next changes by itself, or 0 when it is waiting for nothing.
    #[must_use]
    pub const fn busy_ticks(&self) -> u64 {
        match self.phase {
            Phase::Busy if self.control & control::SRST == 0 => self.busy,
            _ => 0,
        }
    }

    /// Lets `ticks` of the board's time pass.
    #[inline]
    pub fn advance(&mut self, ticks: u64) {
        if self.phase == Phase::Busy && self.control & control::SRST == 0 {
            self.advance_busy(ticks);
        }
    }

    #[cold]
    #[inline(never)]
    fn advance_busy(&mut self, ticks: u64) {
        if ticks >= self.busy {
            self.busy = 0;
            self.finish();
        } else {
            self.busy -= ticks;
        }
    }

    /// Reads a word from the data register (PIO), lowest byte first in the sector.
    #[inline]
    pub fn read_data(&mut self) -> u16 {
        if self.phase != Phase::PioIn || !self.selected() {
            return 0;
        }
        self.take_word()
    }

    /// Reads two words from the data register, the first in the low half: a 32-bit host read.
    #[inline]
    pub fn read_data_u32(&mut self) -> u32 {
        let low = self.read_data();
        u32::from(low) | (u32::from(self.read_data()) << 16)
    }

    /// Writes a word to the data register (PIO), lowest byte first in the sector.
    #[inline]
    pub fn write_data(&mut self, value: u16) {
        if self.phase != Phase::PioOut || !self.selected() {
            return;
        }
        self.put_word(value);
    }

    /// Writes two words to the data register, the low half first: a 32-bit host write.
    #[inline]
    pub fn write_data_u32(&mut self, value: u32) {
        self.write_data(value as u16);
        self.write_data((value >> 16) as u16);
    }

    /// Moves one word to a DMA engine while [`AtaDrive::dmarq`] is set for a read.
    #[inline]
    pub fn dma_read(&mut self) -> u16 {
        if self.phase != Phase::DmaIn {
            return 0;
        }
        self.take_word()
    }

    /// Takes one word from a DMA engine while [`AtaDrive::dmarq`] is set for a write.
    #[inline]
    pub fn dma_write(&mut self, value: u16) {
        if self.phase == Phase::DmaOut {
            self.put_word(value);
        }
    }

    /// Moves as many bytes as the drive has ready and `out` has room for, in sector order, to a
    /// DMA engine. Returns how many were moved (an even number).
    pub fn dma_read_bytes(&mut self, out: &mut [u8]) -> usize {
        let mut moved = 0;
        while self.phase == Phase::DmaIn && out.len() - moved >= 2 {
            let ready = (self.buffer.len() - self.pos).min((out.len() - moved) & !1);
            out[moved..moved + ready].copy_from_slice(&self.buffer[self.pos..self.pos + ready]);
            moved += ready;
            self.pos += ready;
            if self.pos >= self.buffer.len() {
                self.block_done();
            }
        }
        moved
    }

    #[inline]
    fn take_word(&mut self) -> u16 {
        let at = self.pos;
        let word = match self.buffer.get(at..at + 2) {
            Some(pair) => u16::from_le_bytes([pair[0], pair[1]]),
            None => 0,
        };
        self.pos += 2;
        if self.pos >= self.buffer.len() {
            self.block_done();
        }
        word
    }

    #[inline]
    fn put_word(&mut self, value: u16) {
        let at = self.pos;
        if let Some(pair) = self.buffer.get_mut(at..at + 2) {
            pair.copy_from_slice(&value.to_le_bytes());
        }
        self.pos += 2;
        if self.pos >= self.buffer.len() {
            self.block_done();
        }
    }

    /// The sectors the game wrote, by their numbers, over the image's.
    pub fn written(&self) -> impl Iterator<Item = (u32, &[u8; SECTOR])> {
        self.written.iter().map(|(&lba, bytes)| (lba, &**bytes))
    }

    /// Puts back sectors that were written before (such as from a board's saved data).
    pub fn restore_written(&mut self, sectors: impl IntoIterator<Item = (u32, [u8; SECTOR])>) {
        for (lba, bytes) in sectors {
            if u64::from(lba) < self.sectors {
                self.written.insert(lba, Box::new(bytes));
            }
        }
    }

    /// Reads a sector as the game sees it: what it wrote, else the image's.
    ///
    /// # Errors
    ///
    /// When the sector is not on the disk or the image cannot be read.
    pub fn read_sector(&mut self, lba: u32, bytes: &mut [u8; SECTOR]) -> std::io::Result<()> {
        if let Some(written) = self.written.get(&lba) {
            bytes.copy_from_slice(&**written);
            return Ok(());
        }
        match &mut self.image {
            Some(image) if u64::from(lba) < self.sectors => image.read(u64::from(lba), bytes),
            _ => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "no such sector")),
        }
    }

    /// Cylinders, heads and sectors per track that CHS addresses use now.
    fn logical_geometry(&self) -> (u32, u32, u32) {
        let heads = u32::from(self.logical_heads);
        let sectors = u32::from(self.logical_sectors);
        let per_cylinder = u64::from(heads * sectors);
        let cylinders = self
            .sectors
            .min(16_514_064)
            .checked_div(per_cylinder)
            .map_or(0, |cylinders| cylinders.min(65_535) as u32);
        (cylinders, heads, sectors)
    }

    /// The sector that the address registers name, if it is on the disk.
    fn address(&self) -> Option<u32> {
        let lba = if self.device_head & 0x40 != 0 {
            (u32::from(self.device_head & 0x0F) << 24)
                | (u32::from(self.cyl_high) << 16)
                | (u32::from(self.cyl_low) << 8)
                | u32::from(self.sector)
        } else {
            let (cylinders, heads, sectors) = self.logical_geometry();
            let cylinder = u32::from(self.cyl_high) << 8 | u32::from(self.cyl_low);
            let head = u32::from(self.device_head & 0x0F);
            let sector = u32::from(self.sector);
            if sector == 0 || sector > sectors || head >= heads || cylinder >= cylinders {
                return None;
            }
            (cylinder * heads + head) * sectors + sector - 1
        };
        (u64::from(lba) < self.sectors).then_some(lba)
    }

    /// Puts `lba` into the address registers, as LBA or CHS as the command used.
    fn set_address(&mut self, lba: u32) {
        if self.device_head & 0x40 != 0 {
            self.sector = lba as u8;
            self.cyl_low = (lba >> 8) as u8;
            self.cyl_high = (lba >> 16) as u8;
            self.device_head = (self.device_head & 0xF0) | ((lba >> 24) as u8 & 0x0F);
        } else {
            let (_, heads, sectors) = self.logical_geometry();
            if heads == 0 || sectors == 0 {
                return;
            }
            let cylinder = lba / (heads * sectors);
            let head = lba / sectors % heads;
            self.sector = (lba % sectors + 1) as u8;
            self.cyl_low = cylinder as u8;
            self.cyl_high = (cylinder >> 8) as u8;
            self.device_head = (self.device_head & 0xF0) | head as u8;
        }
    }

    /// Sectors that the Sector Count register asks for: 0 is 256.
    fn requested(&self) -> u32 {
        if self.count == 0 { 256 } else { u32::from(self.count) }
    }

    #[cold]
    #[inline(never)]
    fn run(&mut self, command: u8) {
        self.command = command;
        self.error = 0;
        self.intrq = false;
        self.pos = 0;
        if command != 0xE4 {
            self.buffer.clear();
        }
        match command {
            // READ SECTORS, READ MULTIPLE, READ DMA, with and without retries
            0x20 | 0x21 => self.start_read(1, false),
            0xC4 if self.multiple != 0 => self.start_read(u32::from(self.multiple), false),
            0xC8 | 0xC9 => self.start_read(1, true),
            // WRITE SECTORS, WRITE MULTIPLE, WRITE DMA
            0x30 | 0x31 => self.start_write(1, false),
            0xC5 if self.multiple != 0 => self.start_write(u32::from(self.multiple), false),
            0xCA | 0xCB => self.start_write(1, true),
            // READ VERIFY SECTORS: the sectors are read, and none is sent.
            0x40 | 0x41 => match self.address() {
                Some(lba) if u64::from(lba) + u64::from(self.requested()) <= self.sectors => {
                    let last = lba + self.requested() - 1;
                    self.set_address(last);
                    self.count = 0;
                    let ticks =
                        self.timing.command + self.timing.sector * u64::from(self.requested());
                    self.go_busy(ticks, Then::Complete);
                }
                _ => self.fail(error::IDNF),
            },
            // IDENTIFY DEVICE
            0xEC => {
                let words = self.identify();
                self.buffer.extend(words.iter().flat_map(|word| word.to_le_bytes()));
                self.go_busy(self.timing.command, Then::OfferBuffer);
            }
            // READ BUFFER and WRITE BUFFER: the drive's sector buffer, kept.
            0xE4 => {
                self.buffer.resize(SECTOR, 0);
                self.go_busy(self.timing.command, Then::OfferBuffer);
            }
            0xE8 => {
                self.remaining = 1;
                self.block_sectors = 1;
                self.lba = u32::MAX;
                self.go_busy(0, Then::AskFirstBlock);
            }
            // SET FEATURES
            0xEF => match self.features {
                0x03 => {
                    self.transfer_mode = self.count;
                    self.go_busy(self.timing.command, Then::Complete);
                }
                0x02 | 0x82 => {
                    self.write_cache = self.features == 0x02;
                    self.go_busy(self.timing.command, Then::Complete);
                }
                // Read look-ahead, power-on defaults, retries, ECC bytes for READ/WRITE LONG
                0x55 | 0xAA | 0x66 | 0xCC | 0x33 | 0x99 | 0x44 | 0xBB => {
                    self.go_busy(self.timing.command, Then::Complete);
                }
                _ => self.fail(error::ABRT),
            },
            // SET MULTIPLE MODE: a power of two up to the drive's most, or 0 for off.
            0xC6 => {
                let count = self.count;
                if count == 0 || (count.is_power_of_two() && count <= MAX_MULTIPLE) {
                    self.multiple = count;
                    self.go_busy(self.timing.command, Then::Complete);
                } else {
                    self.fail(error::ABRT);
                }
            }
            // INITIALIZE DEVICE PARAMETERS
            0x91 => {
                self.logical_heads = (self.device_head & 0x0F) + 1;
                self.logical_sectors = self.count;
                self.go_busy(self.timing.command, Then::Complete);
            }
            // RECALIBRATE, SEEK
            0x10..=0x1F => self.go_busy(self.timing.command, Then::Complete),
            0x70..=0x7F => match self.address() {
                Some(_) => self.go_busy(self.timing.command, Then::Complete),
                None => self.fail(error::IDNF),
            },
            // EXECUTE DEVICE DIAGNOSTIC
            0x90 => self.go_busy(self.timing.command, Then::ResetDone),
            // CHECK POWER MODE: active or idle.
            0xE5 | 0x98 => {
                self.count = 0xFF;
                self.go_busy(0, Then::Complete);
            }
            // IDLE, STANDBY, SLEEP and their IMMEDIATE forms,
            // FLUSH CACHE
            0xE0..=0xE3 | 0xE6 | 0xE7 | 0x94..=0x97 | 0x99 => {
                self.go_busy(self.timing.command, Then::Complete);
            }
            _ => self.fail(error::ABRT),
        }
    }

    /// The command ends at once with this error.
    fn fail(&mut self, error: u8) {
        self.error = error;
        self.phase = Phase::Idle;
        self.status = status::DRDY | status::DSC | status::ERR;
        self.intrq = true;
    }

    fn go_busy(&mut self, ticks: u64, then: Then) {
        self.then = then;
        self.phase = Phase::Busy;
        self.status = status::BSY | (self.status & status::DSC);
        self.busy = ticks;
        if ticks == 0 {
            self.finish();
        }
    }

    fn start_read(&mut self, block: u32, dma: bool) {
        let count = self.requested();
        match self.address() {
            Some(lba) if u64::from(lba) + u64::from(count) <= self.sectors => {
                self.lba = lba;
                self.remaining = count;
                self.block_sectors = block;
                self.command = if dma { 0xC8 } else { self.command };
                let sectors = u64::from(block.min(count));
                self.go_busy(self.timing.command + self.timing.sector * sectors, Then::ReadBlock);
            }
            _ => self.fail(error::IDNF),
        }
    }

    fn start_write(&mut self, block: u32, dma: bool) {
        let count = self.requested();
        match self.address() {
            Some(lba) if u64::from(lba) + u64::from(count) <= self.sectors => {
                self.lba = lba;
                self.remaining = count;
                self.block_sectors = block;
                self.command = if dma { 0xCA } else { self.command };
                self.go_busy(0, Then::AskFirstBlock);
            }
            _ => self.fail(error::IDNF),
        }
    }

    /// The drive stops being busy and does what was waiting.
    fn finish(&mut self) {
        match self.then {
            Then::Complete => self.complete(),
            Then::ResetDone => {
                self.signature();
                self.phase = Phase::Idle;
                self.status = status::DRDY | status::DSC;
                // A diagnostic's end interrupts; a reset's does not.
                self.intrq = self.command == 0x90;
                self.command = 0;
            }
            Then::OfferBuffer => {
                self.pos = 0;
                self.remaining = 0;
                self.offer_in(false);
            }
            Then::AskFirstBlock => {
                self.buffer.clear();
                self.buffer.resize(SECTOR * self.block_len() as usize, 0);
                self.pos = 0;
                let dma = self.command == 0xCA;
                self.phase = if dma { Phase::DmaOut } else { Phase::PioOut };
                self.status = status::DRDY | status::DSC | status::DRQ;
            }
            Then::ReadBlock => self.read_block(),
            Then::WriteBlock => self.write_block(),
        }
    }

    fn complete(&mut self) {
        self.phase = Phase::Idle;
        self.status = status::DRDY | status::DSC;
        self.intrq = true;
    }

    /// Sectors in the block now moving.
    fn block_len(&self) -> u32 {
        self.block_sectors.min(self.remaining).max(1)
    }

    /// The buffer is ready for the host to read: DRQ, and an interrupt for PIO.
    fn offer_in(&mut self, dma: bool) {
        self.phase = if dma { Phase::DmaIn } else { Phase::PioIn };
        self.status = status::DRDY | status::DSC | status::DRQ;
        self.intrq = !dma;
    }

    fn read_block(&mut self) {
        let sectors = self.block_len();
        self.buffer.clear();
        self.buffer.resize(SECTOR * sectors as usize, 0);
        let mut one = [0u8; SECTOR];
        for i in 0..sectors {
            if self.read_sector(self.lba + i, &mut one).is_err() {
                self.set_address(self.lba + i);
                self.fail(error::UNC);
                return;
            }
            let at = i as usize * SECTOR;
            self.buffer[at..at + SECTOR].copy_from_slice(&one);
        }
        self.pos = 0;
        self.offer_in(self.command == 0xC8);
    }

    fn write_block(&mut self) {
        if self.lba == u32::MAX {
            // WRITE BUFFER: the bytes stay in the buffer for READ BUFFER.
            self.remaining = 0;
            self.complete();
            return;
        }
        let sectors = self.block_len();
        for i in 0..sectors {
            let at = i as usize * SECTOR;
            let mut bytes = Box::new([0u8; SECTOR]);
            bytes.copy_from_slice(&self.buffer[at..at + SECTOR]);
            self.written.insert(self.lba + i, bytes);
        }
        self.set_address(self.lba + sectors - 1);
        self.lba += sectors;
        self.remaining -= sectors;
        self.count = self.remaining as u8;
        if self.remaining == 0 {
            self.complete();
        } else {
            self.buffer.resize(SECTOR * self.block_len() as usize, 0);
            self.pos = 0;
            let dma = self.command == 0xCA;
            self.phase = if dma { Phase::DmaOut } else { Phase::PioOut };
            self.status = status::DRDY | status::DSC | status::DRQ;
            // PIO writes interrupt for each block after the first; DMA only at the end.
            self.intrq = !dma;
        }
    }

    /// The host has moved the whole block.
    #[cold]
    #[inline(never)]
    fn block_done(&mut self) {
        match self.phase {
            Phase::PioIn | Phase::DmaIn => {
                if self.remaining == 0 {
                    // IDENTIFY DEVICE or READ BUFFER: one block, no interrupt after it.
                    self.phase = Phase::Idle;
                    self.status = status::DRDY | status::DSC;
                    if self.command == 0xE4 {
                        self.buffer.resize(SECTOR, 0);
                    }
                    return;
                }
                let sectors = self.block_len();
                self.set_address(self.lba + sectors - 1);
                self.lba += sectors;
                self.remaining -= sectors;
                self.count = self.remaining as u8;
                if self.remaining == 0 {
                    // DMA ends with an interrupt; PIO reads end without one.
                    self.intrq = self.phase == Phase::DmaIn;
                    self.phase = Phase::Idle;
                    self.status = status::DRDY | status::DSC;
                } else {
                    let next = u64::from(self.block_len());
                    self.status = status::DSC;
                    self.go_busy(self.timing.sector * next, Then::ReadBlock);
                }
            }
            Phase::PioOut | Phase::DmaOut => {
                let sectors = u64::from(self.block_len());
                self.status = status::DSC;
                self.go_busy(self.timing.sector * sectors, Then::WriteBlock);
            }
            Phase::Idle | Phase::Busy => {}
        }
    }
}

impl Stateful for AtaDrive {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"ATA ", 1, |io, _| {
            self.error.state(io);
            self.features.state(io);
            self.count.state(io);
            self.sector.state(io);
            self.cyl_low.state(io);
            self.cyl_high.state(io);
            self.device_head.state(io);
            self.status.state(io);
            self.control.state(io);
            self.logical_heads.state(io);
            self.logical_sectors.state(io);
            self.multiple.state(io);
            self.transfer_mode.state(io);
            self.write_cache.state(io);
            self.phase.state(io);
            self.then.state(io);
            self.busy.state(io);
            self.command.state(io);
            self.lba.state(io);
            self.remaining.state(io);
            self.block_sectors.state(io);
            io.blob(&mut self.buffer);
            self.pos.state(io);
            self.intrq.state(io);
            let mut count = self.written.len() as u32;
            count.state(io);
            if io.loading() {
                self.written.clear();
                for _ in 0..count {
                    let mut lba = 0u32;
                    let mut bytes = Box::new([0u8; SECTOR]);
                    lba.state(io);
                    io.bytes(&mut *bytes);
                    if io.failed().is_some() {
                        break;
                    }
                    self.written.insert(lba, bytes);
                }
                if self.pos > self.buffer.len() {
                    io.fail("the ATA drive's buffer position is past its buffer");
                }
            } else {
                for (lba, bytes) in &mut self.written {
                    let mut lba = *lba;
                    lba.state(io);
                    io.bytes(&mut **bytes);
                }
            }
        });
    }
}
