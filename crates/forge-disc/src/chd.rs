//! Discs and hard disks in MAME's CHD format, which the `chd` crate reads.
//!
//! CD CHDs store 2,352-byte sectors with 96 bytes of subcode after each (2,448-byte units), with
//! each track padded to a multiple of four sectors and audio stored big-endian. DVD CHDs store
//! 2,048-byte user sectors directly (`unit_bytes == 2048`), or as a single `MODE1` data track in
//! 2,448-byte units (`chdman createcd` on a DVD image) when the track exceeds the CD sector limit.
//! Hard-disk CHDs store their sectors in order, a unit each, with their geometry in `GDDD` metadata
//! ([`crate::hdd`]).

use crate::dvd;
use crate::{
    DVD_SECTOR, Disc, DiscKind, Files, Format, GD_HD_START_LBA, Layout, MAX_DVD_DUAL_LAYER_SECTORS,
    MAX_SECTORS, Place, SECTOR, Session, Source, Subchannel, Track, TrackKind,
};
use ::chd::Chd;
use ::chd::metadata::{KnownMetadata, Metadata};
use std::io::{self, Read, Seek, SeekFrom};

/// MAME CHD GD-ROM track metadata tag (`CHGD`).
const GDROM_TRACK_TAG: u32 = u32::from_be_bytes(*b"CHGD");
/// Legacy MAME CHD GD-ROM track metadata tag (`CHGT`).
const GDROM_OLD_TAG: u32 = u32::from_be_bytes(*b"CHGT");

/// A CD sector with its subcode.
const STRIDE: u64 = SECTOR as u64 + 96;
/// A DVD sector unit in a DVD CHD.
const DVD_STRIDE: u64 = DVD_SECTOR as u64;
/// How many sectors a CD track is filled up to a multiple of.
const FILL: u32 = 4;
/// More than any that are made. It is kept in memory.
const MAX_HUNK: u64 = 16 * 1024 * 1024;
/// More bytes than a dual-layer DVD or 99-track CD has in 2,448-byte CD CHD units, including
/// track padding and pauses.
const MAX_BYTES: u64 = (MAX_DVD_DUAL_LAYER_SECTORS as u64 + 99 * (FILL as u64 + 150)) * STRIDE;
/// More bytes than a dual-layer DVD has.
const MAX_DVD_BYTES: u64 = MAX_DVD_DUAL_LAYER_SECTORS as u64 * DVD_STRIDE;
/// More bytes than a hard disk that 28-bit sector numbers reach (ATA-1 to ATA-5).
pub(crate) const MAX_HDD_BYTES: u64 = (1 << 28) * 512;
/// More than any disc has: a few for each track.
const MAX_METADATA: usize = 1000;
/// The bytes of a version 5 header.
const HEADER: usize = 124;

/// What a CHD holds, as its header's unit size says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChdKind {
    /// A CD: 2,352-byte sectors with 96 bytes of subcode each.
    Cd,
    /// A DVD: 2,048-byte sectors.
    Dvd,
    /// A hard disk (or another medium of fixed-size sectors): its sectors are its units.
    HardDisk,
}

/// The header of a version 5 CHD, as MAME's `chd.h` lays it out. It is read without the rest of
/// the file, so it is quick: it is how a disk is told from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChdHeader {
    /// The bytes of what is stored, unpacked.
    pub logical_bytes: u64,
    /// The bytes of a hunk, the piece that is packed on its own.
    pub hunk_bytes: u32,
    /// The bytes of a unit: a CD sector with its subcode, a DVD sector, or a hard disk's sector.
    pub unit_bytes: u32,
    /// The SHA-1 of the data alone.
    pub raw_sha1: [u8; 20],
    /// The SHA-1 of the data and its metadata: what MAME's sets list for a disk.
    pub sha1: [u8; 20],
    /// The SHA-1 of the CHD this one holds only the differences from, if any.
    pub parent_sha1: Option<[u8; 20]>,
    /// Whether its hunks are packed (else stored as they are).
    pub packed: bool,
}

impl ChdHeader {
    /// Reads the header at the start of `file`, and leaves `file` just after it.
    ///
    /// # Errors
    ///
    /// When it cannot be read, is not a CHD, or is not version 5, in words for the player.
    pub fn read<R: Read + Seek + ?Sized>(file: &mut R) -> Result<Self, String> {
        let wrong = |e: &dyn std::fmt::Display| format!("the CHD cannot be read: {e}");
        let mut header = [0; HEADER];
        file.seek(SeekFrom::Start(0)).map_err(|e| wrong(&e))?;
        file.read_exact(&mut header).map_err(|_| wrong(&"it is too short"))?;
        Self::parse(&header).map_err(|e| wrong(&e))
    }

    /// Reads a header from its first 124 bytes.
    ///
    /// # Errors
    ///
    /// When they are not those of a version 5 CHD.
    pub fn parse(header: &[u8]) -> Result<Self, &'static str> {
        if header.len() < HEADER {
            return Err("it is too short");
        }
        if &header[..8] != b"MComprHD" {
            return Err("it is not one");
        }
        let number = |at: usize, bytes: usize| {
            header[at..at + bytes].iter().fold(0, |n, &byte| (n << 8) | u64::from(byte))
        };
        if number(12, 4) != 5 {
            return Err("only version 5 can be read, which chdman has made since 2012");
        }
        let sha = |at: usize| -> [u8; 20] { header[at..at + 20].try_into().expect("20 bytes") };
        let parent = sha(104);
        Ok(Self {
            logical_bytes: number(32, 8),
            hunk_bytes: number(56, 4) as u32,
            unit_bytes: number(60, 4) as u32,
            raw_sha1: sha(64),
            sha1: sha(84),
            parent_sha1: (parent != [0; 20]).then_some(parent),
            packed: number(16, 4) != 0,
        })
    }

    /// What it holds.
    #[must_use]
    pub const fn kind(&self) -> ChdKind {
        match self.unit_bytes as u64 {
            STRIDE => ChdKind::Cd,
            DVD_STRIDE => ChdKind::Dvd,
            _ => ChdKind::HardDisk,
        }
    }

    /// [`ChdHeader::sha1`] in lowercase hex, as MAME's sets write it.
    #[must_use]
    pub fn sha1_hex(&self) -> String {
        self.sha1.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// The file's bytes, which are packed in hunks. The last one that was read is kept.
pub(crate) struct Hunks {
    chd: Chd<Box<dyn Source>>,
    hunk: Vec<u8>,
    packed: Vec<u8>,
    number: Option<u32>,
}

impl Hunks {
    pub(crate) fn new(chd: Chd<Box<dyn Source>>) -> Self {
        let size = chd.header().hunk_size() as usize;
        Self { chd, hunk: vec![0; size], packed: Vec::new(), number: None }
    }

    /// The CHD's metadata, each entry's tag and bytes, at most `max` of them.
    pub(crate) fn metadata(&mut self, max: usize) -> Result<Vec<Metadata>, String> {
        read_metadata(&mut self.chd, max)
    }
}

fn read_metadata(chd: &mut Chd<Box<dyn Source>>, max: usize) -> Result<Vec<Metadata>, String> {
    let wrong = |e: &dyn std::fmt::Display| format!("the CHD cannot be read: {e}");
    let refs: Result<Vec<_>, _> = chd.metadata_refs().take(max).collect();
    let refs = refs.map_err(|e| wrong(&e))?;
    let all: Result<Vec<Metadata>, _> = refs.iter().map(|entry| entry.read(chd.inner())).collect();
    all.map_err(|e| wrong(&e))
}

impl Files for Hunks {
    fn read(&mut self, _file: usize, mut offset: u64, mut bytes: &mut [u8]) -> io::Result<()> {
        let size = self.hunk.len() as u64;
        while !bytes.is_empty() {
            let number = u32::try_from(offset / size).map_err(io::Error::other)?;
            if self.number != Some(number) {
                self.number = None;
                let mut hunk = self.chd.hunk(number).map_err(io::Error::other)?;
                hunk.read_hunk_in(&mut self.packed, &mut self.hunk).map_err(io::Error::other)?;
                self.number = Some(number);
            }
            let from = &self.hunk[(offset % size) as usize..];
            let length = from.len().min(bytes.len());
            let (now, later) = bytes.split_at_mut(length);
            now.copy_from_slice(&from[..length]);
            bytes = later;
            offset += length as u64;
        }
        Ok(())
    }
}

/// Looks at the header before the `chd` crate does. That makes room for as many hunks as the header
/// says, and for as long a map, so a damaged file could take all memory and never end. `limit`
/// says how many bytes a CHD of each kind may hold, `None` for a kind that is not wanted.
pub(crate) fn check(
    file: &mut dyn Source,
    limit: impl Fn(ChdKind) -> Option<u64>,
) -> Result<ChdHeader, String> {
    let wrong = |e: &dyn std::fmt::Display| format!("the CHD cannot be read: {e}");
    let length = file.seek(SeekFrom::End(0)).map_err(|e| wrong(&e))?;
    let header = ChdHeader::read(file)?;
    let unit = u64::from(header.unit_bytes);
    let hunk = u64::from(header.hunk_bytes);
    let Some(max_bytes) = limit(header.kind()) else {
        return Err(wrong(&match header.kind() {
            ChdKind::HardDisk => "it is of a hard disk, not of a CD or DVD",
            ChdKind::Cd | ChdKind::Dvd => "it is of a CD or DVD, not of a hard disk",
        }));
    };
    if unit == 0 || hunk == 0 || hunk > MAX_HUNK || !hunk.is_multiple_of(unit) {
        return Err(wrong(&"its hunks are not of a CD, a DVD or a hard disk"));
    }
    if header.logical_bytes > max_bytes {
        return Err(wrong(&"it is longer than a disc"));
    }
    if header.parent_sha1.is_some() {
        return Err(wrong(&"it holds only the differences from another CHD"));
    }
    // A map that is packed starts with its length. Without a way to pack hunks, it is not
    if header.packed {
        let map = u64::from_be_bytes({
            let mut at = [0; 8];
            file.seek(SeekFrom::Start(40)).map_err(|e| wrong(&e))?;
            file.read_exact(&mut at).map_err(|e| wrong(&e))?;
            at
        });
        if map > length.saturating_sub(4) {
            return Err(wrong(&"its map is not in it"));
        }
        let mut packed = [0; 4];
        file.seek(SeekFrom::Start(map)).map_err(|e| wrong(&e))?;
        file.read_exact(&mut packed).map_err(|e| wrong(&e))?;
        if u64::from(u32::from_be_bytes(packed)) > length - map {
            return Err(wrong(&"its map is not all in it"));
        }
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| wrong(&e))?;
    Ok(header)
}

pub fn read(mut file: Box<dyn Source>) -> Result<Disc, String> {
    let wrong = |e: &dyn std::fmt::Display| format!("the CHD cannot be read: {e}");
    let header = check(&mut file, |kind| match kind {
        ChdKind::Cd => Some(MAX_BYTES),
        ChdKind::Dvd => Some(MAX_DVD_BYTES),
        ChdKind::HardDisk => None,
    })?;
    let unit = u64::from(header.unit_bytes);
    let mut chd = Chd::open(file, None).map_err(|e| wrong(&e))?;
    let bytes = chd.header().logical_bytes();

    if unit == DVD_STRIDE {
        if bytes == 0 || !bytes.is_multiple_of(DVD_STRIDE) {
            return Err("the DVD CHD has an invalid length".into());
        }
        let sectors = u32::try_from(bytes / DVD_STRIDE)
            .ok()
            .filter(|&n| n <= MAX_DVD_DUAL_LAYER_SECTORS)
            .ok_or("it is longer than a disc")?;
        let mut hunks = Hunks::new(chd);
        let kind = dvd::detect_dvd_kind(sectors, |lba, buf| {
            hunks.read(0, u64::from(lba) * DVD_STRIDE, buf)
        })
        .map_err(|e| wrong(&e))?;
        let mut layout = Layout::for_kind(kind);
        let place = Place::File {
            file: 0,
            offset: 0,
            stride: DVD_STRIDE,
            format: Format::Dvd,
            subchannel: Subchannel::None,
        };
        layout.add(sectors, place)?;
        layout.tracks.push(Track {
            number: 1,
            kind: TrackKind::Data,
            pause: 0,
            start: 0,
            end: sectors,
        });
        return Ok(layout.disc(Box::new(hunks)));
    }

    let all = read_metadata(&mut chd, MAX_METADATA)?;

    let gd_entries: Vec<_> = all
        .iter()
        .filter(|entry| entry.metatag == GDROM_TRACK_TAG || entry.metatag == GDROM_OLD_TAG)
        .collect();
    let mut is_gdrom = !gd_entries.is_empty();

    let mut tracks: Vec<_> = if is_gdrom {
        gd_entries
            .into_iter()
            .map(|entry| Entry::new(&String::from_utf8_lossy(&entry.value)))
            .collect::<Option<_>>()
            .ok_or("the CHD has a GD-ROM track that cannot be read")?
    } else {
        all.iter()
            .filter(|entry| {
                entry.metatag == KnownMetadata::CdRomTrack as u32
                    || entry.metatag == KnownMetadata::CdRomTrack2 as u32
            })
            .map(|entry| Entry::new(&String::from_utf8_lossy(&entry.value)))
            .collect::<Option<_>>()
            .ok_or("the CHD has a track that cannot be read")?
    };
    if tracks.is_empty() {
        return Err("the CHD is not of a CD".into());
    }
    tracks.sort_by_key(|track| track.number);

    let mut hunks = Hunks::new(chd);

    // A Redump Dreamcast .cue packed with `chdman createcd` emits CHT2 instead of CHGD, which
    // exceeds CD capacity (> MAX_SECTORS) and has `SEGA SEGAKATANA` at Track 3 Index 1.
    if !is_gdrom && looks_like_redump_gdrom_cht(&tracks, bytes, &mut hunks) {
        is_gdrom = true;
    }

    if is_gdrom {
        let mut layout = Layout::for_kind(DiscKind::GdRom);
        let mut sector = 0u64;
        let mut entered_hd = false;
        let mut sd_first_adjusted = false;
        for track in &tracks {
            let end = (sector + u64::from(track.frames)) * STRIDE;
            if end > bytes || (track.pregap_is_there && track.pregap > track.frames) {
                return Err(format!("track {} is not all in the CHD", track.number));
            }
            if track.number >= 3 && !entered_hd {
                if !sd_first_adjusted && !layout.tracks.is_empty() {
                    skip_first_pause(&mut layout, &tracks[0]);
                    sd_first_adjusted = true;
                }
                if let (Some(first_sd), Some(last_sd)) =
                    (layout.tracks.first(), layout.tracks.last())
                {
                    layout.sessions.push(Session {
                        number: 1,
                        first_track: first_sd.number,
                        last_track: last_sd.number,
                        start: first_sd.pause,
                        end: last_sd.end,
                    });
                }
                // High-Density Track 3 Index 1 is anchored at LBA 45,000 (FAD 45,150).
                // CHD hunk offset continues seamlessly without storing the SD-to-HD gap.
                let anchor = if track.pregap_is_there {
                    GD_HD_START_LBA.saturating_sub(track.pregap)
                } else {
                    GD_HD_START_LBA
                };
                layout.advance_to(anchor)?;
                entered_hd = true;
            }
            let pause = layout.next;
            let pregap = if track.number == 3 && !track.pregap_is_there {
                // Lead-in pregap before Track 3 is outside the High-Density data start.
                0
            } else {
                track.pregap
            };
            if !track.pregap_is_there {
                layout.add(pregap, Place::Silence)?;
            }
            let start =
                pause.saturating_add(if track.pregap_is_there { track.pregap } else { pregap });
            let place = Place::File {
                file: 0,
                offset: sector * STRIDE,
                stride: STRIDE,
                format: track.format,
                subchannel: track.subchannel,
            };
            layout.add(track.frames, place)?;
            layout.add(track.postgap, Place::Silence)?;
            layout.tracks.push(Track {
                number: track.number,
                kind: track.kind,
                pause,
                start,
                end: layout.next,
            });
            sector += u64::from(track.frames).next_multiple_of(FILL.into());
        }
        if !sd_first_adjusted && !tracks.is_empty() {
            skip_first_pause(&mut layout, &tracks[0]);
        }
        if entered_hd
            && let Some(first_hd) = layout.tracks.iter().find(|t| t.number >= 3)
            && let Some(last_hd) = layout.tracks.last()
        {
            layout.sessions.push(Session {
                number: (layout.sessions.len() + 1) as u8,
                first_track: first_hd.number,
                last_track: last_hd.number,
                start: first_hd.pause,
                end: last_hd.end,
            });
        }
        return Ok(layout.disc(Box::new(hunks)));
    }

    let mut layout = Layout::default();
    let mut sector = 0;

    if let [track] = tracks.as_slice()
        && is_cd_stride_dvd_track(track)
    {
        let end = u64::from(track.frames) * STRIDE;
        if end > bytes {
            return Err(format!("track {} is not all in the CHD", track.number));
        }
        let kind = dvd::detect_dvd_kind(track.frames, |lba, buf| {
            hunks.read(0, u64::from(lba) * STRIDE, buf)
        })
        .map_err(|e| wrong(&e))?;
        let mut layout = Layout::for_kind(kind);
        let place = Place::File {
            file: 0,
            offset: 0,
            stride: STRIDE,
            format: Format::Dvd,
            subchannel: Subchannel::None,
        };
        layout.add(track.frames, place)?;
        layout.tracks.push(Track {
            number: track.number,
            kind: TrackKind::Data,
            pause: 0,
            start: 0,
            end: track.frames,
        });
        return Ok(layout.disc(Box::new(hunks)));
    }

    for track in &tracks {
        let end = (sector + u64::from(track.frames)) * STRIDE;
        if end > bytes || (track.pregap_is_there && track.pregap > track.frames) {
            return Err(format!("track {} is not all in the CHD", track.number));
        }
        let pause = layout.next;
        if !track.pregap_is_there {
            layout.add(track.pregap, Place::Silence)?;
        }
        let start = pause.saturating_add(track.pregap);
        let place = Place::File {
            file: 0,
            offset: sector * STRIDE,
            stride: STRIDE,
            format: track.format,
            subchannel: track.subchannel,
        };
        layout.add(track.frames, place)?;
        layout.add(track.postgap, Place::Silence)?;
        layout.tracks.push(Track {
            number: track.number,
            kind: track.kind,
            pause,
            start,
            end: layout.next,
        });
        sector += u64::from(track.frames).next_multiple_of(FILL.into());
    }
    // A pause before the first track is in the two seconds that are not counted
    skip_first_pause(&mut layout, &tracks[0]);

    Ok(layout.disc(Box::new(hunks)))
}

/// Detects a Redump Dreamcast `.cue` packed into `CHT2` metadata (`tracks.len() >= 3`, total
/// sectors beyond CD capacity, and Track 3 Index 1 starting with `SEGA SEGAKATANA`).
fn looks_like_redump_gdrom_cht(tracks: &[Entry], bytes: u64, hunks: &mut Hunks) -> bool {
    if tracks.len() < 3 {
        return false;
    }
    let total_frames: u64 = tracks.iter().map(|t| u64::from(t.frames)).sum();
    if total_frames <= u64::from(MAX_SECTORS) {
        return false;
    }
    let mut sector = 0u64;
    let mut t3 = None;
    for track in tracks {
        if track.number == 3 {
            t3 = Some((track, sector));
            break;
        }
        sector += u64::from(track.frames).next_multiple_of(FILL.into());
    }
    let Some((track, t3_sector)) = t3 else {
        return false;
    };
    if track.kind != TrackKind::Data {
        return false;
    }
    let index1 = t3_sector + if track.pregap_is_there { u64::from(track.pregap) } else { 0 };
    if (index1 + 1) * STRIDE > bytes {
        return false;
    }
    let mut raw = [0u8; 64];
    if hunks.read(0, index1 * STRIDE, &mut raw).is_err() {
        return false;
    }
    let user_off = match track.format {
        Format::Data | Format::Dvd => 0,
        Format::Mode2_2336 => 8,
        Format::Raw | Format::Swapped => {
            if raw[15] == 2 {
                24
            } else {
                16
            }
        }
    };
    raw.get(user_off..user_off + 15) == Some(b"SEGA SEGAKATANA")
}

/// Returns whether a single CD-stride CHD track represents a DVD image packed by `chdman createcd`
/// (one `MODE1` / `MODE1/2048` data track longer than a CD and within dual-layer DVD capacity,
/// without an embedded pregap or a postgap).
fn is_cd_stride_dvd_track(track: &Entry) -> bool {
    track.number == 1
        && track.kind == TrackKind::Data
        && track.format == Format::Data
        && track.frames > MAX_SECTORS
        && track.frames <= MAX_DVD_DUAL_LAYER_SECTORS
        && track.postgap == 0
        && (!track.pregap_is_there || track.pregap == 0)
}

/// When the first track's pause is the disc's first two seconds and is not in the file, it is
/// before the first sector that is counted.
fn skip_first_pause(layout: &mut Layout, first: &Entry) {
    if first.pregap_is_there || first.pregap == 0 {
        return;
    }
    let pause = first.pregap;
    layout.parts.remove(0);
    for part in &mut layout.parts {
        part.first -= pause;
    }
    for track in &mut layout.tracks {
        track.pause = track.pause.saturating_sub(pause);
        track.start -= pause;
        track.end -= pause;
    }
    layout.next -= pause;
}

/// A track as the CHD's text says it: `TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:130215` and,
/// in newer ones, `PREGAP:0 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0`.
struct Entry {
    number: u8,
    kind: TrackKind,
    format: Format,
    subchannel: Subchannel,
    frames: u32,
    pregap: u32,
    /// Whether the pause is among the frames.
    pregap_is_there: bool,
    postgap: u32,
}

impl Entry {
    fn new(text: &str) -> Option<Self> {
        let value = |name: &str| {
            text.trim_end_matches('\0').split_whitespace().find_map(|part| {
                part.split_once(':').filter(|(key, _)| *key == name).map(|(_, value)| value)
            })
        };
        let number = |name| value(name).map_or(Some(0), |value| value.parse().ok());
        let (kind, format) = match value("TYPE")? {
            "AUDIO" => (TrackKind::Audio, Format::Swapped),
            "MODE1_RAW" | "MODE1/2352" | "MODE2_RAW" | "MODE2/2352" => {
                (TrackKind::Data, Format::Raw)
            }
            "MODE1" | "MODE1/2048" | "MODE2_FORM1" => (TrackKind::Data, Format::Data),
            "MODE2" | "MODE2_FORM_MIX" | "MODE2/2336" => (TrackKind::Data, Format::Mode2_2336),
            _ => return None,
        };
        let subchannel = match value("SUBTYPE").unwrap_or("NONE") {
            "RW_RAW" => Subchannel::Pw { raw: true },
            "RW" => Subchannel::Pw { raw: false },
            _ => Subchannel::None,
        };
        Some(Self {
            number: value("TRACK")?.parse().ok()?,
            kind,
            format,
            subchannel,
            frames: value("FRAMES")?.parse().ok()?,
            pregap: number("PREGAP")?,
            pregap_is_there: value("PGTYPE").is_some_and(|kind| kind.starts_with('V')),
            postgap: number("POSTGAP")?,
        })
    }
}
