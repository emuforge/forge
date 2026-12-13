//! CD images for any console, read a sector at a time, whatever kind of file they are in: a cue
//! sheet with its files, or a CHD. Either can be in a ZIP, which is not unpacked as a whole.
//!
//! A [`Disc`] has tracks and raw sectors of [`SECTOR`] bytes. It knows no console. An emulator's
//! core asks for sectors, and reads no files itself: its front end opens the disc and gives it to
//! the core.
//!
//! Sectors are counted from the first one after the disc's first two seconds (LBA). What an image
//! leaves out is made again: silence where there is a pause, and the header of a data sector when
//! only its 2,048 bytes are there. Their error correction is not, and is zeros.
#![forbid(unsafe_code)]

mod chd;
mod cue;
pub mod opened;
mod subq;
#[cfg(not(target_family = "wasm"))]
mod zip;

#[cfg(test)]
mod tests;

pub use subq::{
    SUBCODE, SUBQ, encode_subq_interleaved, extract_subq_interleaved, subq_crc, subq_crc_valid,
};

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// The bytes of a raw sector.
pub const SECTOR: usize = 2352;

/// How many sectors a second has.
pub const SECTORS_PER_SECOND: u32 = 75;

/// No disc has more: the time of a sector has two digits for its minutes.
const MAX_SECTORS: u32 = 100 * 60 * SECTORS_PER_SECOND - LEAD_IN;

/// The sectors before the first one that is counted.
const LEAD_IN: u32 = 2 * SECTORS_PER_SECOND;

/// Where an image's bytes come from.
pub trait Source: Read + Seek + Send {}

impl<T: Read + Seek + Send> Source for T {}

/// What a track has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    /// Sound: 16 bits with the lowest byte first, left and right in turn, at 44,100 Hz.
    Audio,
    /// Data, with its headers.
    Data,
}

/// A track of a disc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Track {
    /// From 1 to 99.
    pub number: u8,
    /// What it has.
    pub kind: TrackKind,
    /// The first sector of the pause before it (index 0). It is [`Track::start`] without one.
    pub pause: u32,
    /// Its first sector (index 1).
    pub start: u32,
    /// The first sector after it.
    pub end: u32,
}

/// How a file has its sectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// All of a sector.
    Raw,
    /// All of it, as sound with the highest byte first.
    Swapped,
    /// Only the 2,048 bytes of data of mode 1.
    Data,
}

/// Sectors that follow each other, and where they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Part {
    first: u32,
    sectors: u32,
    place: Place,
}

/// How a file stores per-sector P-W subcode data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subchannel {
    /// No subcode data stored for these sectors.
    None,
    /// 96 bytes of interleaved P-W subcode immediately following each 2,352-byte sector.
    ///
    /// When `raw` is `true` (CHD `SUBTYPE:RW_RAW`), every sector's Q channel is used directly;
    /// when `false` (CHD `SUBTYPE:RW`), an all-zero Q frame falls back to synthesized Q so
    /// R-W-only rips without Q data remain valid.
    Pw { raw: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// In no file: a pause.
    Silence,
    /// In a file, with this many bytes from one sector to the next.
    File { file: usize, offset: u64, stride: u64, format: Format, subchannel: Subchannel },
}

/// What has the bytes of all files.
trait Files: Send {
    fn read(&mut self, file: usize, offset: u64, bytes: &mut [u8]) -> io::Result<()>;
}

impl Files for Vec<Box<dyn Source>> {
    fn read(&mut self, file: usize, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        let file = &mut self[file];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(bytes)
    }
}

/// A disc's image.
pub struct Disc {
    tracks: Vec<Track>,
    parts: Vec<Part>,
    files: Box<dyn Files>,
    sbi: Option<subq::Sbi>,
}

impl std::fmt::Debug for Disc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disc").field("tracks", &self.tracks).finish_non_exhaustive()
    }
}

impl Disc {
    /// Opens a `.cue` with its files, a `.chd`, or a `.zip` with one of them. A zip is read
    /// through once, to check it and so that any place in it can be read quickly after that.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_with(path, true)
    }

    /// Opens a disc only to look at its tracks and its first sectors, such as to find out which
    /// one it is. A cue sheet's files in a zip are not read through, so this is quick and does **not**
    /// find damage. Use [`Self::open`] to run a disc.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn open_start(path: &Path) -> Result<Self, String> {
        Self::open_with(path, false)
    }

    fn open_with(path: &Path, whole: bool) -> Result<Self, String> {
        let says = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
        let disc = if extension == "chd" {
            let file = opened::open(path).map_err(|e| says(&e))?;
            Self::from_chd(Box::new(BufReader::new(file)))
        } else if extension == "cue" {
            let mut sheet = Vec::new();
            opened::open(path)
                .and_then(|mut file| file.read_to_end(&mut sheet))
                .map_err(|e| says(&e))?;
            let folder = path.parent().unwrap_or(Path::new(""));
            Self::from_cue(&String::from_utf8_lossy(&sheet), |name| {
                let file = BufReader::new(File::open(folder.join(name))?);
                Ok(Box::new(file) as Box<dyn Source>)
            })
        } else if extension == "zip" {
            #[cfg(not(target_family = "wasm"))]
            {
                zip::read(path, whole)
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = whole;
                Err("zip discs are not supported on WebAssembly".into())
            }
        } else {
            Err("it is not a .cue, a .chd or a .zip".into())
        };
        let mut disc = disc.map_err(|e| says(&e))?;
        if whole
            && disc.sbi.is_none()
            && let Some(sbi_bytes) = read_sidecar_sbi(path).map_err(|e| says(&e))?
        {
            disc = disc.with_sbi_bytes(&sbi_bytes).map_err(|e| says(&e))?;
        }
        Ok(disc)
    }

    /// Whether this is a zip with a disc. It only looks at the names in it.
    #[must_use]
    pub fn is_in_zip(path: &Path) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            path.extension().is_some_and(|end| end.eq_ignore_ascii_case("zip"))
                && zip::has_disc(path)
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = path;
            false
        }
    }

    /// Reads a cue sheet. `open` is given the name of each of its files, which never has a folder
    /// in it.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_cue(
        sheet: &str,
        open: impl FnMut(&str) -> io::Result<Box<dyn Source>>,
    ) -> Result<Self, String> {
        cue::read(sheet, open)?.checked()
    }

    /// Returns `true` when `bytes` starts with the MAME CHD magic header (`MComprHD`).
    #[must_use]
    pub fn is_chd_bytes(bytes: &[u8]) -> bool {
        bytes.len() >= 8 && &bytes[..8] == b"MComprHD"
    }

    /// Reads a CHD of a CD from an owned byte buffer in memory (such as on WebAssembly).
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_chd_bytes(bytes: impl AsRef<[u8]> + Send + 'static) -> Result<Self, String> {
        Self::from_chd(Box::new(io::Cursor::new(bytes)))
    }

    /// Reads a CHD of a CD.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_chd(file: Box<dyn Source>) -> Result<Self, String> {
        chd::read(file)?.checked()
    }

    /// What every disc has to have, so that nothing after this has to check it.
    fn checked(self) -> Result<Self, String> {
        if self.tracks.is_empty() || self.tracks.len() > 99 {
            return Err("a disc has from 1 to 99 tracks".into());
        }
        let mut end = 0;
        for (i, track) in self.tracks.iter().enumerate() {
            if usize::from(track.number) != usize::from(self.tracks[0].number) + i
                || !(1..=99).contains(&track.number)
            {
                return Err("its tracks are not in order".into());
            }
            let follows = if i == 0 { track.pause == 0 } else { track.pause == end };
            if !follows || track.start < track.pause || track.end <= track.start {
                return Err(format!("track {} is not where it can be", track.number));
            }
            end = track.end;
        }
        if end > MAX_SECTORS {
            return Err("it is longer than a disc".into());
        }
        Ok(self)
    }

    /// Its tracks, in order.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// How many sectors it has. This is also where its lead-out starts.
    #[must_use]
    pub fn sectors(&self) -> u32 {
        self.tracks.last().map_or(0, |track| track.end)
    }

    /// The track that a sector is in. Its pause belongs to it.
    #[must_use]
    pub fn track_at(&self, sector: u32) -> Option<&Track> {
        self.tracks.iter().find(|track| (track.pause..track.end).contains(&sector))
    }

    /// Attach `.sbi` subchannel patch bytes to this disc.
    ///
    /// # Errors
    ///
    /// When `bytes` is not a valid `.sbi` file.
    pub fn with_sbi_bytes(mut self, bytes: &[u8]) -> Result<Self, String> {
        self.sbi = Some(subq::Sbi::parse(bytes)?);
        Ok(self)
    }

    /// Whether this disc has embedded subchannel data (such as CHD `SUBTYPE:RW` / `RW_RAW`) or
    /// an attached `.sbi` subchannel patch.
    #[must_use]
    pub fn has_subchannel(&self) -> bool {
        self.sbi.is_some()
            || self.parts.iter().any(|part| {
                matches!(part.place, Place::File { subchannel: Subchannel::Pw { .. }, .. })
            })
    }

    /// Reads the 12-byte Subchannel Q frame for `sector`.
    ///
    /// Precedence:
    /// 1. Attached `.sbi` entry for `sector` (returns the patched payload with an invalid CRC).
    /// 2. Embedded 96-byte P-W subcode from the disc image (e.g. CHD `SUBTYPE:RW_RAW` / `RW`).
    /// 3. Synthesized Mode-1 position Subchannel Q from the disc TOC with a valid ECMA-130 CRC.
    ///
    /// # Errors
    ///
    /// When reading embedded subcode bytes from the underlying image fails.
    pub fn read_subq(&mut self, sector: u32) -> io::Result<[u8; SUBQ]> {
        let total = self.sectors();
        if let Some(sbi) = &self.sbi
            && let Some(q) =
                sbi.apply(sector, subq::synthesize_payload(&self.tracks, total, sector))
        {
            return Ok(q);
        }

        let after = self.parts.partition_point(|part| part.first <= sector);
        let part = after.checked_sub(1).map(|i| self.parts[i]);
        if let Some(part) = part.filter(|part| sector - part.first < part.sectors)
            && let Place::File { file, offset, stride, subchannel: Subchannel::Pw { raw }, .. } =
                part.place
            && stride >= (SECTOR + SUBCODE) as u64
        {
            let sub_offset = offset + u64::from(sector - part.first) * stride + SECTOR as u64;
            let mut subcode = [0u8; SUBCODE];
            self.files.read(file, sub_offset, &mut subcode)?;
            let q = subq::extract_subq_interleaved(&subcode);
            if raw || q != [0; SUBQ] {
                return Ok(q);
            }
        }

        Ok(subq::synthesize(&self.tracks, total, sector))
    }

    /// Reads a raw sector.
    ///
    /// # Errors
    ///
    /// When it is not on the disc, or its file cannot be read.
    pub fn read(&mut self, sector: u32, bytes: &mut [u8; SECTOR]) -> io::Result<()> {
        let after = self.parts.partition_point(|part| part.first <= sector);
        let part = after.checked_sub(1).map(|i| self.parts[i]);
        let Some(part) = part.filter(|part| sector - part.first < part.sectors) else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the disc has no such sector"));
        };
        let Place::File { file, offset, stride, format, .. } = part.place else {
            bytes.fill(0);
            return Ok(());
        };
        let offset = offset + u64::from(sector - part.first) * stride;
        match format {
            Format::Raw => self.files.read(file, offset, bytes),
            Format::Swapped => {
                self.files.read(file, offset, bytes)?;
                for sample in bytes.as_chunks_mut::<2>().0 {
                    sample.swap(0, 1);
                }
                Ok(())
            }
            Format::Data => {
                bytes.fill(0);
                bytes[1..11].fill(0xFF);
                bytes[12..15].copy_from_slice(&time(sector));
                bytes[15] = 1;
                self.files.read(file, offset, &mut bytes[16..16 + 2048])
            }
        }
    }
}

/// A sector's time on the disc as its header has it: minutes, seconds and sectors, with a decimal
/// digit in each four bits. It has the disc's first two seconds too.
#[must_use]
pub fn time(sector: u32) -> [u8; 3] {
    let sector = sector + LEAD_IN;
    let digits = |n: u32| (((n / 10 % 10) << 4) | (n % 10)) as u8;
    let seconds = sector / SECTORS_PER_SECOND;
    [digits(seconds / 60), digits(seconds % 60), digits(sector % SECTORS_PER_SECOND)]
}

/// Puts tracks one after another, for both kinds of image.
#[derive(Default)]
struct Layout {
    tracks: Vec<Track>,
    parts: Vec<Part>,
    next: u32,
}

impl Layout {
    fn add(&mut self, sectors: u32, place: Place) -> Result<(), String> {
        if sectors != 0 {
            self.parts.push(Part { first: self.next, sectors, place });
        }
        self.next = self
            .next
            .checked_add(sectors)
            .filter(|&next| next <= MAX_SECTORS)
            .ok_or("it is longer than a disc")?;
        Ok(())
    }

    fn disc(self, files: Box<dyn Files>) -> Disc {
        Disc { tracks: self.tracks, parts: self.parts, files, sbi: None }
    }
}

/// Look for an optional `.sbi` sidecar matching `path`'s stem (`.sbi` or `.SBI`).
fn read_sidecar_sbi(path: &Path) -> Result<Option<Vec<u8>>, String> {
    for ext in ["sbi", "SBI"] {
        let candidate = path.with_extension(ext);
        if candidate == path {
            continue;
        }
        match opened::open(&candidate) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(subq::MAX_SBI_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| format!("{}: {e}", candidate.display()))?;
                if bytes.len() as u64 > subq::MAX_SBI_BYTES {
                    return Err(format!("{}: the .sbi file is too long", candidate.display()));
                }
                return Ok(Some(bytes));
            }
            Err(_) => continue,
        }
    }
    Ok(None)
}
