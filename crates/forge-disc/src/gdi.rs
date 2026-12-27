//! Sega Dreamcast `.gdi` (GD-ROM Image) descriptor sheet parser.
//!
//! A `.gdi` file lists the number of tracks on its first non-empty line, followed by one line per
//! track:
//!
//! `<track_number> <start_lba> <control> <sector_size> <filename> <byte_offset>`
//!
//! Control bit 2 (`0x04`) marks a data track; `0x00` marks a CD-DA audio track. Sector sizes of
//! `2048` (Mode 1 user data), `2336` (Mode 2), and `2352` (raw) are supported. When any track
//! starts at or after [`GD_HD_START_LBA`] (`45_000`), the image is classified as
//! [`DiscKind::GdRom`] with Single-Density (Session 1) and High-Density (Session 2) boundaries.

use crate::{
    Disc, DiscKind, Format, GD_HD_START_LBA, Layout, MODE2_2336, Place, SECTOR, Session, Source,
    Subchannel, Track, TrackKind,
};
use std::io::{self, SeekFrom};

/// One parsed line of a `.gdi` sheet.
struct Entry {
    number: u8,
    start_lba: u32,
    kind: TrackKind,
    format: Format,
    stride: u64,
    file_name: String,
    byte_offset: u64,
}

/// Parses a single `.gdi` track line into its fields.
fn parse_line(line: &str) -> Result<Entry, String> {
    let mut parts = line.split_whitespace();
    let number: u8 =
        parts.next().ok_or("missing track number")?.parse().map_err(|_| "invalid track number")?;
    let start_lba: u32 =
        parts.next().ok_or("missing start LBA")?.parse().map_err(|_| "invalid start LBA")?;
    let control: u32 = parts
        .next()
        .ok_or("missing control flags")?
        .parse()
        .map_err(|_| "invalid control flags")?;
    let sector_size: u64 =
        parts.next().ok_or("missing sector size")?.parse().map_err(|_| "invalid sector size")?;

    // Find the remaining slice starting at the filename (which may be quoted if it has spaces).
    let mut rest = line.trim();
    for _ in 0..4 {
        let (_, after) = rest.split_once(char::is_whitespace).ok_or("missing track filename")?;
        rest = after.trim_start();
    }
    let (raw_name, tail) = if let Some(after_quote) = rest.strip_prefix('"') {
        let (quoted, tail) = after_quote.split_once('"').ok_or("unterminated quoted filename")?;
        (quoted, tail.trim())
    } else {
        match rest.split_once(char::is_whitespace) {
            Some((name, tail)) => (name, tail.trim()),
            None => (rest, ""),
        }
    };

    let clean_name = raw_name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    if clean_name.is_empty() || clean_name == "." || clean_name == ".." {
        return Err("invalid track filename".into());
    }

    let byte_offset: u64 = if tail.is_empty() {
        0
    } else {
        tail.split_whitespace().next().unwrap_or("0").parse().map_err(|_| "invalid byte offset")?
    };

    let kind = if (control & 0x04) != 0 { TrackKind::Data } else { TrackKind::Audio };
    let format = match (kind, sector_size) {
        (TrackKind::Audio, 2352) => Format::Raw,
        (TrackKind::Data, 2352) => Format::Raw,
        (TrackKind::Data, 2048) => Format::Data,
        (TrackKind::Data, 2336) => Format::Mode2_2336,
        _ => return Err(format!("unsupported sector size {sector_size} for {kind:?} track")),
    };

    Ok(Entry {
        number,
        start_lba,
        kind,
        format,
        stride: sector_size,
        file_name: clean_name.to_owned(),
        byte_offset,
    })
}

pub fn read(
    sheet: &str,
    mut open: impl FnMut(&str) -> io::Result<Box<dyn Source>>,
) -> Result<Disc, String> {
    let mut non_empty = sheet
        .trim_start_matches('\u{FEFF}')
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim()))
        .filter(|(_, l)| !l.is_empty());

    let Some((first_line_no, count_text)) = non_empty.next() else {
        return Err("the .gdi sheet is empty".into());
    };
    let expected_tracks: usize = count_text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .parse()
        .map_err(|_| format!("line {first_line_no} of the .gdi sheet: invalid track count"))?;
    if expected_tracks == 0 || expected_tracks > 99 {
        return Err("a disc has from 1 to 99 tracks".into());
    }

    let mut entries = Vec::with_capacity(expected_tracks);
    for (line_no, line) in non_empty {
        let entry =
            parse_line(line).map_err(|why| format!("line {line_no} of the .gdi sheet: {why}"))?;
        entries.push(entry);
    }
    if entries.len() != expected_tracks {
        return Err(format!(
            "the .gdi sheet declares {expected_tracks} tracks but has {}",
            entries.len()
        ));
    }

    let is_gdrom = entries.iter().any(|e| e.start_lba >= GD_HD_START_LBA);
    let kind = if is_gdrom { DiscKind::GdRom } else { DiscKind::Cd };
    let mut layout = Layout::for_kind(kind);
    let mut files: Vec<Box<dyn Source>> = Vec::with_capacity(entries.len());

    let mut in_hd = false;
    let mut session_first_track: Option<u8> = None;
    let mut session_start: u32 = 0;

    for (idx, entry) in entries.iter().enumerate() {
        let wrong = |what: &str| format!("track {} of the .gdi sheet {what}", entry.number);
        let mut source =
            open(&entry.file_name).map_err(|e| wrong(&format!("{}: {e}", entry.file_name)))?;
        let file_len = source
            .seek(SeekFrom::End(0))
            .map_err(|e| wrong(&format!("has a file that cannot be read: {e}")))?;
        let data_bytes = file_len
            .checked_sub(entry.byte_offset)
            .ok_or_else(|| wrong("has an offset past EOF"))?;
        let sectors = u32::try_from(data_bytes / entry.stride)
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| wrong("has no sectors"))?;
        let file_index = files.len();
        files.push(source);

        // Transition from Single-Density to High-Density session.
        if is_gdrom && !in_hd && entry.start_lba >= GD_HD_START_LBA {
            if let (Some(first_track), Some(last)) = (session_first_track, layout.tracks.last()) {
                layout.sessions.push(Session {
                    number: (layout.sessions.len() + 1) as u8,
                    first_track,
                    last_track: last.number,
                    start: session_start,
                    end: last.end,
                });
            }
            layout.advance_to(entry.start_lba)?;
            in_hd = true;
            session_first_track = Some(entry.number);
            session_start = entry.start_lba;
        }

        if idx == 0 {
            if entry.start_lba > 0 {
                layout.advance_to(entry.start_lba)?;
            }
            session_first_track = Some(entry.number);
            session_start = entry.start_lba;
        }

        if entry.start_lba < layout.next {
            return Err(wrong("overlaps the previous track"));
        }

        let pause = if entry.start_lba > layout.next {
            let gap = entry.start_lba - layout.next;
            let p = layout.next;
            layout.add(gap, Place::Silence)?;
            p
        } else {
            layout.next
        };

        let start = layout.next;
        debug_assert_eq!(start, entry.start_lba);

        let place = Place::File {
            file: file_index,
            offset: entry.byte_offset,
            stride: entry.stride,
            format: entry.format,
            subchannel: Subchannel::None,
        };
        layout.add(sectors, place)?;
        layout.tracks.push(Track {
            number: entry.number,
            kind: entry.kind,
            pause,
            start,
            end: layout.next,
        });
    }

    if let (Some(first_track), Some(last)) = (session_first_track, layout.tracks.last()) {
        layout.sessions.push(Session {
            number: (layout.sessions.len() + 1) as u8,
            first_track,
            last_track: last.number,
            start: session_start,
            end: last.end,
        });
    }

    // Touch constants so clippy knows they are aligned with GDI expectations.
    let _ = (SECTOR, MODE2_2336);
    Ok(layout.disc(Box::new(files)))
}
