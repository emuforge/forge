//! Cue sheets, as disc images have them.

use crate::{
    Disc, DiscKind, Format, GD_HD_START_LBA, Layout, Place, SECTORS_PER_SECOND, Session, Source,
    Subchannel, Track, TrackKind,
};
use std::io::{self, SeekFrom};

/// A track as the sheet says it. Its times are from the start of its file.
struct Entry {
    number: u8,
    kind: TrackKind,
    format: Format,
    size: u64,
    file: usize,
    pregap: u32,
    index_0: Option<u32>,
    index_1: Option<u32>,
    postgap: u32,
    high_density: bool,
}

impl Entry {
    /// Where it starts in its file.
    fn first(&self) -> u32 {
        self.index_0.or(self.index_1).unwrap_or(0)
    }
}

/// A line's first word, and the rest of it.
fn word(line: &str) -> (&str, &str) {
    let line = line.trim();
    line.split_once(char::is_whitespace).map_or((line, ""), |(word, rest)| (word, rest.trim()))
}

/// Minutes, seconds and sectors.
fn sectors(time: &str) -> Option<u32> {
    let mut parts = time.split(':').map(|part| part.parse::<u32>().ok());
    let (minutes, seconds, sectors) = (parts.next()??, parts.next()??, parts.next()??);
    let fits = minutes < 100 && seconds < 60 && sectors < SECTORS_PER_SECOND;
    (fits && parts.next().is_none())
        .then_some((minutes * 60 + seconds) * SECTORS_PER_SECOND + sectors)
}

/// A file's name and its kind. A name can have a folder, from the machine that made the sheet.
/// Only what is after it is used, so that a sheet cannot name a file in another place.
fn file(rest: &str) -> Option<(&str, &str)> {
    let (name, kind) = match rest.strip_prefix('"') {
        Some(rest) => rest.split_once('"')?,
        None => rest.rsplit_once(char::is_whitespace)?,
    };
    let name = name.rsplit(['/', '\\']).next()?.trim();
    (!name.is_empty() && name != "." && name != "..").then_some((name, kind.trim()))
}

pub fn read(
    sheet: &str,
    mut open: impl FnMut(&str) -> io::Result<Box<dyn Source>>,
) -> Result<Disc, String> {
    let mut files: Vec<Box<dyn Source>> = Vec::new();
    let mut entries: Vec<Entry> = Vec::new();
    let mut in_high_density = false;

    for (i, line) in sheet.trim_start_matches('\u{FEFF}').lines().enumerate() {
        let wrong = |what: &str| format!("line {} of the cue sheet: {what}", i + 1);
        let (command, rest) = word(line);
        let time = || sectors(rest).ok_or_else(|| wrong("that is not a time"));
        match command.to_ascii_uppercase().as_str() {
            "REM" => {
                let remark = rest.to_ascii_uppercase();
                if remark.starts_with("HIGH-DENSITY AREA") {
                    in_high_density = true;
                } else if remark.starts_with("SINGLE-DENSITY AREA") {
                    in_high_density = false;
                }
            }
            "FILE" => {
                let (name, kind) = file(rest).ok_or_else(|| wrong("that is not a file"))?;
                if !kind.eq_ignore_ascii_case("BINARY") {
                    return Err(wrong(&format!("files of the kind {kind} cannot be read")));
                }
                files.push(open(name).map_err(|e| wrong(&format!("{name}: {e}")))?);
            }
            "TRACK" => {
                let (number, kind) = word(rest);
                let number = number.parse().map_err(|_| wrong("that is not a track"))?;
                let (kind, format, size) = match kind.to_ascii_uppercase().as_str() {
                    "AUDIO" => (TrackKind::Audio, Format::Raw, 2352),
                    "MODE1/2352" | "MODE2/2352" => (TrackKind::Data, Format::Raw, 2352),
                    "MODE1/2048" => (TrackKind::Data, Format::Data, 2048),
                    _ => return Err(wrong(&format!("tracks of {kind} cannot be read"))),
                };
                let file = files.len().checked_sub(1).ok_or_else(|| wrong("it has no file"))?;
                entries.push(Entry {
                    number,
                    kind,
                    format,
                    size,
                    file,
                    pregap: 0,
                    index_0: None,
                    index_1: None,
                    postgap: 0,
                    high_density: in_high_density,
                });
            }
            command @ ("INDEX" | "PREGAP" | "POSTGAP") => {
                let entry = entries.last_mut().ok_or_else(|| wrong("it has no track"))?;
                match command {
                    "PREGAP" => entry.pregap = time()?,
                    "POSTGAP" => entry.postgap = time()?,
                    _ => {
                        let (index, at) = word(rest);
                        let at = sectors(at).ok_or_else(|| wrong("that is not a time"))?;
                        match index.parse::<u8>() {
                            Ok(0) => entry.index_0 = Some(at),
                            Ok(1) => entry.index_1 = Some(at),
                            // The others are places in a track, which are not used
                            Ok(2..=99) => {}
                            _ => return Err(wrong("that is not an index")),
                        }
                    }
                }
            }
            // What is there for people, and what no emulator uses yet
            _ => {}
        }
    }

    let is_gdrom = entries.iter().any(|entry| entry.high_density);
    let mut layout = Layout::for_kind(if is_gdrom { DiscKind::GdRom } else { DiscKind::Cd });
    let mut offset = 0;
    let mut entered_hd = false;
    for (i, entry) in entries.iter().enumerate() {
        let wrong = |what: &str| format!("track {} of the cue sheet {what}", entry.number);
        let index_1 = entry.index_1.ok_or_else(|| wrong("has no index 1"))?;
        let first = entry.first();
        let starts_file = i == 0 || entries[i - 1].file != entry.file;
        if starts_file {
            if first != 0 && i != 0 {
                return Err(wrong("does not start where its file does"));
            }
            offset = 0;
        }
        // What is in a file before its first track is a part of that track's pause
        let first = if starts_file { 0 } else { first };

        // It goes on to the next track in its file, or to the file's end
        let next = entries.get(i + 1).filter(|next| next.file == entry.file);
        let length = match next {
            Some(next) => next.first().checked_sub(first),
            None => {
                let end = files[entry.file].seek(SeekFrom::End(0));
                let end =
                    end.map_err(|e| wrong(&format!("has a file that cannot be read: {e}")))?;
                end.checked_sub(offset).and_then(|bytes| u32::try_from(bytes / entry.size).ok())
            }
        };
        let length = length.filter(|_| index_1 >= first).ok_or_else(|| wrong("has wrong times"))?;

        if is_gdrom && entry.high_density && !entered_hd {
            if let (Some(first_sd), Some(last_sd)) = (layout.tracks.first(), layout.tracks.last()) {
                layout.sessions.push(Session {
                    number: 1,
                    first_track: first_sd.number,
                    last_track: last_sd.number,
                    start: first_sd.pause,
                    end: last_sd.end,
                });
            }
            layout.advance_to(GD_HD_START_LBA)?;
            entered_hd = true;
        }

        let pause = layout.next;
        layout.add(entry.pregap, Place::Silence)?;
        let start = layout.next.saturating_add(index_1 - first);
        let place = Place::File {
            file: entry.file,
            offset,
            stride: entry.size,
            format: entry.format,
            subchannel: Subchannel::None,
        };
        layout.add(length, place)?;
        layout.add(entry.postgap, Place::Silence)?;
        layout.tracks.push(Track {
            number: entry.number,
            kind: entry.kind,
            pause,
            start,
            end: layout.next,
        });
        offset += u64::from(length) * entry.size;
    }
    if is_gdrom
        && entered_hd
        && let Some(first_hd) = layout.tracks.iter().find(|t| t.start >= GD_HD_START_LBA)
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
    Ok(layout.disc(Box::new(files)))
}
