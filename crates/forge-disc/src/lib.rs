//! CD and DVD images for any console, read a sector at a time, whatever kind of file they are in:
//! a cue sheet with its files, an `.iso`, or a CHD. Any of them can be in a ZIP, which is not
//! unpacked as a whole. Hard disks in CHDs are read too ([`HardDisk`]), and any CHD's header
//! ([`ChdHeader`]) says which disk it is without reading the rest.
//!
//! A [`Disc`] has tracks and sectors: raw CD sectors of [`SECTOR`] bytes (ECMA-130) or DVD user
//! sectors of [`DVD_SECTOR`] bytes and Data Frames of [`DVD_DATA_FRAME`] bytes (ECMA-267), plus an
//! ECMA-167 / OSTA UDF file system reader ([`udf`]). It knows no console. An emulator's core asks
//! for sectors, and reads no files itself: its front end opens the disc and gives it to the core.
//!
//! CD sectors are counted from the first one after the disc's first two seconds (LBA). What a CD
//! image leaves out is made again: silence where there is a pause, and the header of a data sector
//! when only its 2,048 bytes are there. Their error correction is not, and is zeros.
#![forbid(unsafe_code)]

mod cdi;
mod chd;
mod cue;
mod dvd;
mod gdi;
pub mod hdd;
pub mod opened;
mod subq;
pub mod udf;
mod zip;

#[cfg(test)]
mod tests;

pub use chd::{ChdHeader, ChdKind};
pub use dvd::{
    DVD_DATA_FRAME, DVD_DATA_START_PSN, DVD_SECTOR, DiscKind, MAX_DVD_DUAL_LAYER_SECTORS,
    MAX_DVD_SINGLE_LAYER_SECTORS,
};
pub use hdd::{Geometry, HardDisk};
pub use subq::{
    SUBCODE, SUBQ, encode_subq_interleaved, extract_subq_interleaved, subq_crc, subq_crc_valid,
};

use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// The bytes of a raw sector.
pub const SECTOR: usize = 2352;

/// The bytes of a Mode 2 sector without its 16-byte sync and header (used by `.cdi` and Mode 2
/// Form-Mix CHD tracks).
pub const MODE2_2336: usize = 2336;

/// How many sectors a second has.
pub const SECTORS_PER_SECOND: u32 = 75;

/// No standard CD has more: the time of a sector has two digits for its minutes.
const MAX_SECTORS: u32 = 100 * 60 * SECTORS_PER_SECOND - LEAD_IN;

/// First logical sector (LBA) of a Sega GD-ROM High-Density Area (`FAD 45,150`).
pub const GD_HD_START_LBA: u32 = 45_000;

/// Maximum logical sectors on a Sega GD-ROM (lead-out at `FAD 549,300`, `LBA 549,150`).
pub const MAX_GDROM_SECTORS: u32 = 549_300;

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

/// A session on an optical disc (such as GD-ROM Single-Density vs High-Density or multi-session
/// MIL-CD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    /// 1-based session number.
    pub number: u8,
    /// First track number belonging to this session.
    pub first_track: u8,
    /// Last track number belonging to this session.
    pub last_track: u8,
    /// First logical sector (LBA) of this session.
    pub start: u32,
    /// First logical sector (LBA) after this session (its lead-out).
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
    /// 2,336-byte Mode 2 sector (8-byte subheader + 2,048-byte user data + 280-byte EDC/ECC).
    Mode2_2336,
    /// 2,048 bytes of DVD-ROM main user data per sector (ECMA-267).
    Dvd,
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
    kind: DiscKind,
    tracks: Vec<Track>,
    sessions: Vec<Session>,
    parts: Vec<Part>,
    files: Box<dyn Files>,
    sbi: Option<subq::Sbi>,
}

impl std::fmt::Debug for Disc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disc")
            .field("kind", &self.kind)
            .field("tracks", &self.tracks)
            .finish_non_exhaustive()
    }
}

/// **The discs of a playlist** (`.m3u`), in their order: a line each, by its path from the
/// playlist's folder, which they are in. There is at least one.
///
/// # Errors
///
/// It cannot be read, it names nothing or a file in another place, in words for the player.
pub fn playlist(path: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let says = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut text = Vec::new();
    opened::open_source(path)
        .and_then(|file| file.take(1 << 20).read_to_end(&mut text))
        .map_err(|e| says(&e))?;
    let folder = path.parent().unwrap_or(Path::new(""));
    let text = String::from_utf8_lossy(&text);
    let lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
    let discs: Vec<_> = lines
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        // Written on Windows or not, a folder is a folder.
        .map(|line| folder.join(if cfg!(windows) { line.into() } else { line.replace('\\', "/") }))
        .collect();
    let inside = |disc: &std::path::PathBuf| {
        use std::path::Component;
        disc.strip_prefix(folder).is_ok_and(|at| {
            at.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        })
    };
    if let Some(other) = discs.iter().find(|disc| !inside(disc)) {
        return Err(says(&format!("{} is not in its folder", other.display())));
    }
    if discs.is_empty() { Err(says(&"it names no disc")) } else { Ok(discs) }
}

impl Disc {
    /// Opens a `.cue` with its files, an `.iso`, a `.chd`, a `.zip` with one of them, or the first
    /// disc of an `.m3u` ([`playlist`]). A zip is
    /// read through once, to check it and so that any place in it can be read quickly after that.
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
        if extension == "m3u" {
            let first = playlist(path)?.swap_remove(0);
            if first.extension().is_some_and(|end| end.eq_ignore_ascii_case("m3u")) {
                return Err(says(&"it names another playlist"));
            }
            return Self::open_with(&first, whole);
        }
        let disc = if extension == "chd" {
            let file = opened::open_source(path).map_err(|e| says(&e))?;
            Self::from_chd(Box::new(BufReader::new(file)))
        } else if extension == "iso" {
            let file = opened::open_source(path).map_err(|e| says(&e))?;
            Self::from_iso(Box::new(BufReader::new(file)))
        } else if extension == "cue" {
            let mut sheet = Vec::new();
            opened::open_source(path)
                .and_then(|mut file| file.read_to_end(&mut sheet))
                .map_err(|e| says(&e))?;
            let folder = path.parent().unwrap_or(Path::new(""));
            Self::from_cue(&String::from_utf8_lossy(&sheet), |name| {
                let file = BufReader::new(opened::open_source(&opened::beside(folder, name))?);
                Ok(Box::new(file) as Box<dyn Source>)
            })
        } else if extension == "gdi" {
            let mut sheet = Vec::new();
            opened::open_source(path)
                .and_then(|mut file| file.read_to_end(&mut sheet))
                .map_err(|e| says(&e))?;
            let folder = path.parent().unwrap_or(Path::new(""));
            Self::from_gdi(&String::from_utf8_lossy(&sheet), |name| {
                let file = BufReader::new(opened::open_source(&opened::beside(folder, name))?);
                Ok(Box::new(file) as Box<dyn Source>)
            })
        } else if extension == "cdi" {
            let file = opened::open_source(path).map_err(|e| says(&e))?;
            Self::from_cdi(Box::new(BufReader::new(file)))
        } else if extension == "zip" {
            zip::read(path, whole)
        } else {
            Err("it is not a .cue, a .gdi, a .cdi, an .iso, a .chd, a .zip or an .m3u".into())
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
        path.extension().is_some_and(|end| end.eq_ignore_ascii_case("zip")) && zip::has_disc(path)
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

    /// Reads a Sega Dreamcast `.gdi` descriptor sheet. `open` is given the name of each track file
    /// without any folder prefix.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_gdi(
        sheet: &str,
        open: impl FnMut(&str) -> io::Result<Box<dyn Source>>,
    ) -> Result<Self, String> {
        gdi::read(sheet, open)?.checked()
    }

    /// Reads a Padus DiscJuggler `.cdi` (v2.0, v3.0, or v3.5) image.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_cdi(file: Box<dyn Source>) -> Result<Self, String> {
        cdi::read(file)?.checked()
    }

    /// Reads a Padus DiscJuggler `.cdi` image from an owned byte buffer in memory.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_cdi_bytes(bytes: impl AsRef<[u8]> + Send + 'static) -> Result<Self, String> {
        Self::from_cdi(Box::new(io::Cursor::new(bytes)))
    }

    /// Returns `true` when `bytes` starts with the MAME CHD magic header (`MComprHD`).
    #[must_use]
    pub fn is_chd_bytes(bytes: &[u8]) -> bool {
        bytes.len() >= 8 && &bytes[..8] == b"MComprHD"
    }

    /// Reads a CHD of a CD or DVD from an owned byte buffer in memory (such as on WebAssembly).
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_chd_bytes(bytes: impl AsRef<[u8]> + Send + 'static) -> Result<Self, String> {
        Self::from_chd(Box::new(io::Cursor::new(bytes)))
    }

    /// Reads a CHD of a CD or DVD.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_chd(file: Box<dyn Source>) -> Result<Self, String> {
        chd::read(file)?.checked()
    }

    /// Reads a plain 2,048-byte-per-sector DVD `.iso` image.
    ///
    /// Detects single-layer vs dual-layer automatically from the ECMA-119 Primary Volume
    /// Descriptor(s) and total sector count.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_iso(file: Box<dyn Source>) -> Result<Self, String> {
        dvd::read_iso(file, None)?.checked()
    }

    /// Reads a plain 2,048-byte-per-sector DVD `.iso` image with an explicit layer 1 starting
    /// sector (`layer1_start`) for dual-layer images.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_iso_with_layer_break(
        file: Box<dyn Source>,
        layer1_start: Option<u32>,
    ) -> Result<Self, String> {
        dvd::read_iso(file, layer1_start)?.checked()
    }

    /// Reads a plain 2,048-byte-per-sector DVD `.iso` image from an owned byte buffer in memory.
    ///
    /// # Errors
    ///
    /// Why it cannot be read, in words for the player.
    pub fn from_iso_bytes(bytes: impl AsRef<[u8]> + Send + 'static) -> Result<Self, String> {
        Self::from_iso(Box::new(io::Cursor::new(bytes)))
    }

    /// What kind of optical medium this disc holds.
    #[must_use]
    pub const fn kind(&self) -> DiscKind {
        self.kind
    }

    /// Whether this disc is a DVD (single-layer or dual-layer).
    #[must_use]
    pub const fn is_dvd(&self) -> bool {
        self.kind.is_dvd()
    }

    /// Whether this disc is a Sega GD-ROM.
    #[must_use]
    pub const fn is_gdrom(&self) -> bool {
        self.kind.is_gdrom()
    }

    /// Its sessions, in order (at least one).
    #[must_use]
    pub fn sessions(&self) -> &[Session] {
        &self.sessions
    }

    /// First logical sector of layer 1 for a dual-layer DVD, if any.
    #[must_use]
    pub const fn layer_break(&self) -> Option<u32> {
        self.kind.layer_break()
    }

    /// What every disc has to have, so that nothing after this has to check it.
    fn checked(mut self) -> Result<Self, String> {
        if self.tracks.is_empty() || self.tracks.len() > 99 {
            return Err("a disc has from 1 to 99 tracks".into());
        }
        let allow_gaps = self.kind.is_gdrom() || self.sessions.len() > 1;
        let mut end = 0;
        for (i, track) in self.tracks.iter().enumerate() {
            if usize::from(track.number) != usize::from(self.tracks[0].number) + i
                || !(1..=99).contains(&track.number)
            {
                return Err("its tracks are not in order".into());
            }
            let follows = if allow_gaps {
                if i == 0 { true } else { track.pause >= end }
            } else if i == 0 {
                track.pause == 0
            } else {
                track.pause == end
            };
            if !follows || track.start < track.pause || track.end <= track.start {
                return Err(format!("track {} is not where it can be", track.number));
            }
            end = track.end;
        }
        let max_sectors = max_sectors_for_kind(self.kind);
        if end > max_sectors {
            return Err("it is longer than a disc".into());
        }
        if self.sessions.is_empty() {
            let first = self.tracks[0];
            let last = *self.tracks.last().expect("non-empty tracks");
            self.sessions.push(Session {
                number: 1,
                first_track: first.number,
                last_track: last.number,
                start: first.pause,
                end: last.end,
            });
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
            Format::Data | Format::Dvd => {
                bytes.fill(0);
                bytes[1..11].fill(0xFF);
                bytes[12..15].copy_from_slice(&time(sector));
                bytes[15] = 1;
                self.files.read(file, offset, &mut bytes[16..16 + DVD_SECTOR])
            }
            Format::Mode2_2336 => {
                bytes[0] = 0;
                bytes[1..11].fill(0xFF);
                bytes[11] = 0;
                bytes[12..15].copy_from_slice(&time(sector));
                bytes[15] = 2;
                self.files.read(file, offset, &mut bytes[16..16 + MODE2_2336])
            }
        }
    }

    /// Reads the 2,048 bytes of user data from `sector`, for both CD data sectors (ECMA-130 Mode 1
    /// at offset 16, Mode 2 Form 1 at offset 24) and DVD sectors (ECMA-267).
    ///
    /// # Errors
    ///
    /// When the sector is not on the disc, or its file cannot be read.
    pub fn read_user_sector(
        &mut self,
        sector: u32,
        bytes: &mut [u8; DVD_SECTOR],
    ) -> io::Result<()> {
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
            Format::Data | Format::Dvd => self.files.read(file, offset, bytes),
            Format::Mode2_2336 => self.files.read(file, offset + 8, bytes),
            Format::Raw | Format::Swapped => {
                let mut raw = [0u8; SECTOR];
                self.files.read(file, offset, &mut raw)?;
                if format == Format::Swapped {
                    for sample in raw.as_chunks_mut::<2>().0 {
                        sample.swap(0, 1);
                    }
                }
                // ECMA-130: Mode 1 user data begins at byte 16; Mode 2 Form 1 begins at byte 24
                // (after the 8-byte subheader).
                let start = if raw[15] == 2 { 24 } else { 16 };
                bytes.copy_from_slice(&raw[start..start + DVD_SECTOR]);
                Ok(())
            }
        }
    }

    /// Reads a DVD sector formatted as a 2,064-byte ECMA-267 Data Frame.
    ///
    /// # Errors
    ///
    /// When the sector is not on the disc, or its file cannot be read.
    pub fn read_dvd_frame(
        &mut self,
        sector: u32,
        bytes: &mut [u8; DVD_DATA_FRAME],
    ) -> io::Result<()> {
        let mut user = [0u8; DVD_SECTOR];
        self.read_user_sector(sector, &mut user)?;
        dvd::format_data_frame(self.kind, sector, &user, bytes);
        Ok(())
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

const fn max_sectors_for_kind(kind: DiscKind) -> u32 {
    match kind {
        DiscKind::DvdSingleLayer | DiscKind::DvdDualLayer { .. } => MAX_DVD_DUAL_LAYER_SECTORS,
        DiscKind::GdRom => MAX_GDROM_SECTORS,
        DiscKind::Cd => MAX_SECTORS,
    }
}

/// Puts tracks one after another, for every kind of image.
struct Layout {
    kind: DiscKind,
    tracks: Vec<Track>,
    sessions: Vec<Session>,
    parts: Vec<Part>,
    next: u32,
}

impl Default for Layout {
    fn default() -> Self {
        Self::for_kind(DiscKind::Cd)
    }
}

impl Layout {
    fn for_kind(kind: DiscKind) -> Self {
        Self { kind, tracks: Vec::new(), sessions: Vec::new(), parts: Vec::new(), next: 0 }
    }

    fn advance_to(&mut self, lba: u32) -> Result<(), String> {
        let max_sectors = max_sectors_for_kind(self.kind);
        if lba < self.next || lba > max_sectors {
            return Err("track is not where it can be".into());
        }
        self.next = lba;
        Ok(())
    }

    fn add(&mut self, sectors: u32, place: Place) -> Result<(), String> {
        let max_sectors = max_sectors_for_kind(self.kind);
        if sectors != 0 {
            self.parts.push(Part { first: self.next, sectors, place });
        }
        self.next = self
            .next
            .checked_add(sectors)
            .filter(|&next| next <= max_sectors)
            .ok_or("it is longer than a disc")?;
        Ok(())
    }

    fn disc(self, files: Box<dyn Files>) -> Disc {
        Disc {
            kind: self.kind,
            tracks: self.tracks,
            sessions: self.sessions,
            parts: self.parts,
            files,
            sbi: None,
        }
    }
}

/// Look for an optional `.sbi` sidecar matching `path`'s stem (`.sbi` or `.SBI`).
fn read_sidecar_sbi(path: &Path) -> Result<Option<Vec<u8>>, String> {
    for ext in ["sbi", "SBI"] {
        let candidate = path.with_extension(ext);
        if candidate == path {
            continue;
        }
        match opened::open_source(&candidate) {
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
