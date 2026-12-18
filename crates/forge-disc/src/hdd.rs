//! **Hard disks** in MAME's CHD format (version 5): their sectors in order, read a sector at a
//! time, and their geometry, which `GDDD` metadata gives as `CYLS:419,HEADS:13,SECS:47,BPS:512`.
//!
//! A [`HardDisk`] is only read. What a game writes to its disk is kept by whoever emulates the
//! drive (`forge-ata` keeps it in memory, in its savestate), so the player's file never changes.

use crate::chd::{ChdHeader, ChdKind, Hunks, MAX_HDD_BYTES, check};
use crate::{Files, Source};
use ::chd::Chd;
use ::chd::metadata::KnownMetadata;
use std::io;

/// More than a hard disk's CHD has.
const MAX_METADATA: usize = 64;

/// How a hard disk's sectors are laid out, as its maker gave it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    /// Cylinders.
    pub cylinders: u32,
    /// Heads, one for each side of each platter.
    pub heads: u32,
    /// Sectors on each track.
    pub sectors: u32,
    /// Bytes in each sector.
    pub sector_bytes: u32,
}

impl Geometry {
    /// Reads the text of `GDDD` metadata: `CYLS:%d,HEADS:%d,SECS:%d,BPS:%d`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let value = |name: &str| {
            text.trim_end_matches('\0').split(',').find_map(|part| {
                let (key, value) = part.trim().split_once(':')?;
                (key == name).then(|| value.trim().parse::<u32>().ok()).flatten()
            })
        };
        let geometry = Self {
            cylinders: value("CYLS")?,
            heads: value("HEADS")?,
            sectors: value("SECS")?,
            sector_bytes: value("BPS")?,
        };
        let usable = geometry.cylinders > 0
            && geometry.heads > 0
            && geometry.sectors > 0
            && geometry.sector_bytes > 0;
        usable.then_some(geometry)
    }

    /// How many sectors the disk has.
    #[must_use]
    pub const fn total_sectors(&self) -> u64 {
        self.cylinders as u64 * self.heads as u64 * self.sectors as u64
    }
}

/// A hard disk's image, read a sector at a time.
pub struct HardDisk {
    hunks: Hunks,
    geometry: Geometry,
    header: ChdHeader,
    ident: Option<Vec<u8>>,
}

impl std::fmt::Debug for HardDisk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HardDisk")
            .field("geometry", &self.geometry)
            .field("sha1", &self.header.sha1_hex())
            .finish_non_exhaustive()
    }
}

impl HardDisk {
    /// Reads a hard disk's CHD.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_chd(mut file: Box<dyn Source>) -> Result<Self, String> {
        let wrong = |e: &dyn std::fmt::Display| format!("the CHD cannot be read: {e}");
        let header = check(&mut file, |kind| (kind == ChdKind::HardDisk).then_some(MAX_HDD_BYTES))?;
        let chd = Chd::open(file, None).map_err(|e| wrong(&e))?;
        let mut hunks = Hunks::new(chd);
        let metadata = hunks.metadata(MAX_METADATA)?;
        let text = metadata
            .iter()
            .find(|entry| entry.metatag == KnownMetadata::HardDisk as u32)
            .map(|entry| String::from_utf8_lossy(&entry.value).into_owned())
            .ok_or("the CHD is not of a hard disk: it has no geometry")?;
        let geometry = Geometry::parse(&text)
            .ok_or_else(|| format!("the hard disk's geometry cannot be read: {text}"))?;
        if geometry.sector_bytes != header.unit_bytes {
            return Err("the hard disk's sectors are not the CHD's units".into());
        }
        let bytes = geometry.total_sectors() * u64::from(geometry.sector_bytes);
        if bytes > header.logical_bytes {
            return Err("the hard disk is not all in the CHD".into());
        }
        let ident = metadata
            .iter()
            .find(|entry| entry.metatag == KnownMetadata::HardDiskIdent as u32)
            .map(|entry| entry.value.clone());
        Ok(Self { hunks, geometry, header, ident })
    }

    /// Reads a hard disk's CHD from bytes in memory (such as on WebAssembly).
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_chd_bytes(bytes: impl AsRef<[u8]> + Send + 'static) -> Result<Self, String> {
        Self::from_chd(Box::new(io::Cursor::new(bytes)))
    }

    /// Opens a hard disk's `.chd` by its path ([`crate::opened::open`]).
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn open(path: &std::path::Path) -> Result<Self, String> {
        let file = crate::opened::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_chd(Box::new(io::BufReader::new(file)))
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// How its sectors are laid out.
    #[must_use]
    pub const fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// How many sectors it has.
    #[must_use]
    pub const fn sectors(&self) -> u64 {
        self.geometry.total_sectors()
    }

    /// The bytes in each sector.
    #[must_use]
    pub const fn sector_bytes(&self) -> usize {
        self.geometry.sector_bytes as usize
    }

    /// Its CHD's header, with the SHA-1 that MAME's sets list.
    #[must_use]
    pub const fn header(&self) -> &ChdHeader {
        &self.header
    }

    /// The drive's own IDENTIFY DEVICE data, when the CHD has it (`IDNT` metadata).
    #[must_use]
    pub fn ident(&self) -> Option<&[u8]> {
        self.ident.as_deref()
    }

    /// Reads sectors from `lba` on, as many as `bytes` has room for.
    ///
    /// # Errors
    ///
    /// When `bytes` is not whole sectors, a sector is not on the disk, or the file cannot be read.
    pub fn read(&mut self, lba: u64, bytes: &mut [u8]) -> io::Result<()> {
        let size = self.sector_bytes();
        if !bytes.len().is_multiple_of(size) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not whole sectors"));
        }
        let count = (bytes.len() / size) as u64;
        if lba.checked_add(count).is_none_or(|end| end > self.sectors()) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the disk has no such sector"));
        }
        self.hunks.read(0, lba * size as u64, bytes)
    }
}
