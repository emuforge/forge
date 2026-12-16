//! CDs and DVDs in MAME's CHD format, which the `chd` crate reads.
//!
//! CD CHDs store 2,352-byte sectors with 96 bytes of subcode after each (2,448-byte units), with
//! each track padded to a multiple of four sectors and audio stored big-endian. DVD CHDs store
//! 2,048-byte user sectors directly (`unit_bytes == 2048`).

use crate::dvd;
use crate::{
    DVD_SECTOR, Disc, Files, Format, Layout, MAX_DVD_DUAL_LAYER_SECTORS, MAX_SECTORS, Place,
    SECTOR, Source, Subchannel, Track, TrackKind,
};
use ::chd::Chd;
use ::chd::metadata::{KnownMetadata, Metadata};
use std::io::{self, SeekFrom};

/// A CD sector with its subcode.
const STRIDE: u64 = SECTOR as u64 + 96;
/// A DVD sector unit in a DVD CHD.
const DVD_STRIDE: u64 = DVD_SECTOR as u64;
/// How many sectors a CD track is filled up to a multiple of.
const FILL: u32 = 4;
/// More than any that are made. It is kept in memory.
const MAX_HUNK: u64 = 16 * 1024 * 1024;
/// More bytes than the sectors of 99 CD tracks have, with what they are filled up with.
const MAX_BYTES: u64 = (MAX_SECTORS as u64 + 99 * (FILL as u64 + 150)) * STRIDE;
/// More bytes than a dual-layer DVD has.
const MAX_DVD_BYTES: u64 = MAX_DVD_DUAL_LAYER_SECTORS as u64 * DVD_STRIDE;
/// More than any disc has: a few for each track.
const MAX_METADATA: usize = 1000;

/// The file's bytes, which are packed in hunks. The last one that was read is kept.
struct Hunks {
    chd: Chd<Box<dyn Source>>,
    hunk: Vec<u8>,
    packed: Vec<u8>,
    number: Option<u32>,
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
/// says, and for as long a map, so a damaged file could take all memory and never end.
///
/// It is as in MAME's `chd.h`, for version 5.
fn check(file: &mut dyn Source) -> io::Result<Result<u64, &'static str>> {
    let length = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    let mut header = [0; 124];
    if length < header.len() as u64 {
        return Ok(Err("it is too short"));
    }
    file.read_exact(&mut header)?;
    let number = |at: usize, bytes: usize| {
        header[at..at + bytes].iter().fold(0, |n, &byte| (n << 8) | u64::from(byte))
    };
    if &header[..8] != b"MComprHD" {
        return Ok(Err("it is not one"));
    }
    if number(12, 4) != 5 {
        return Ok(Err("only version 5 can be read, which chdman has made since 2012"));
    }
    let (bytes, map, hunk, unit) = (number(32, 8), number(40, 8), number(56, 4), number(60, 4));
    let max_bytes = match unit {
        STRIDE => MAX_BYTES,
        DVD_STRIDE => MAX_DVD_BYTES,
        _ => return Ok(Err("it is not of a CD or DVD")),
    };
    if hunk == 0 || hunk > MAX_HUNK || !hunk.is_multiple_of(unit) {
        return Ok(Err("it is not of a CD or DVD"));
    }
    if bytes > max_bytes {
        return Ok(Err("it is longer than a disc"));
    }
    // A map that is packed starts with its length. Without a way to pack hunks, it is not
    if number(16, 4) != 0 {
        if map > length - 4 {
            return Ok(Err("its map is not in it"));
        }
        let mut packed = [0; 4];
        file.seek(SeekFrom::Start(map))?;
        file.read_exact(&mut packed)?;
        if u64::from(u32::from_be_bytes(packed)) > length - map {
            return Ok(Err("its map is not all in it"));
        }
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(Ok(unit))
}

pub fn read(mut file: Box<dyn Source>) -> Result<Disc, String> {
    let wrong = |e: &dyn std::fmt::Display| format!("the CHD cannot be read: {e}");
    let unit = check(&mut file).map_err(|e| wrong(&e))?.map_err(|e| wrong(&e))?;
    let mut chd = Chd::open(file, None).map_err(|e| wrong(&e))?;
    let size = chd.header().hunk_size() as usize;
    let bytes = chd.header().logical_bytes();

    if unit == DVD_STRIDE {
        if bytes == 0 || !bytes.is_multiple_of(DVD_STRIDE) {
            return Err("the DVD CHD has an invalid length".into());
        }
        let sectors = u32::try_from(bytes / DVD_STRIDE)
            .ok()
            .filter(|&n| n <= MAX_DVD_DUAL_LAYER_SECTORS)
            .ok_or("it is longer than a disc")?;
        let mut hunks = Hunks { chd, hunk: vec![0; size], packed: Vec::new(), number: None };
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

    let refs: Result<Vec<_>, _> = chd.metadata_refs().take(MAX_METADATA).collect();
    let refs = refs.map_err(|e| wrong(&e))?;
    let all: Result<Vec<Metadata>, _> = refs.iter().map(|entry| entry.read(chd.inner())).collect();
    let all = all.map_err(|e| wrong(&e))?;

    let mut layout = Layout::default();
    let mut sector = 0;
    let mut tracks: Vec<_> = all
        .iter()
        .filter(|entry| {
            entry.metatag == KnownMetadata::CdRomTrack as u32
                || entry.metatag == KnownMetadata::CdRomTrack2 as u32
        })
        .map(|entry| Entry::new(&String::from_utf8_lossy(&entry.value)))
        .collect::<Option<_>>()
        .ok_or("the CHD has a track that cannot be read")?;
    if tracks.is_empty() {
        return Err("the CHD is not of a CD".into());
    }
    tracks.sort_by_key(|track| track.number);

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

    let hunks = Hunks { chd, hunk: vec![0; size], packed: Vec::new(), number: None };
    Ok(layout.disc(Box::new(hunks)))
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
            "MODE1" | "MODE1/2048" => (TrackKind::Data, Format::Data),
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
