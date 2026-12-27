//! Padus DiscJuggler `.cdi` (v2.0, v3.0, v3.5) multi-session optical disc parser.
//!
//! DiscJuggler images store raw track sectors sequentially from offset 0, followed by a session
//! and track descriptor table whose location is recorded in the final 8 bytes of the file:
//! - Bytes `[EOF - 8 .. EOF - 4]`: little-endian format version (`0x8000_0004` v2.0,
//!   `0x8000_0005` v3.0, `0x8000_0006` v3.5).
//! - Bytes `[EOF - 4 .. EOF]`: little-endian header offset (from start of file for v2.0/v3.0;
//!   from EOF for v3.5).
//!
//! Commonly used for Sega Dreamcast MIL-CD self-boot and homebrew images, including 2,048-byte,
//! 2,336-byte Mode 2, 2,352-byte raw, and 2,448-byte raw+subcode sector layouts.

use crate::{
    Disc, DiscKind, Format, GD_HD_START_LBA, Layout, MODE2_2336, Place, SECTOR, SUBCODE, Session,
    Source, Subchannel, Track, TrackKind,
};
use std::io::{Read, SeekFrom};

const CDI_V2: u32 = 0x8000_0004;
const CDI_V3: u32 = 0x8000_0005;
const CDI_V35: u32 = 0x8000_0006;

/// Expected 10-byte track start marker repeated twice before each track descriptor.
const TRACK_START_MARK: [u8; 10] = [0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF];

/// Cap on the metadata header size read into memory to prevent OOM on malformed files.
const MAX_HEADER_BYTES: u64 = 4 * 1024 * 1024;

/// Bounds-checked little-endian slice cursor for parsing the `.cdi` footer table.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or("the .cdi header is cut off")?;
        let slice = self.data.get(self.pos..end).ok_or("the .cdi header is cut off")?;
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, n: usize) -> Result<(), String> {
        self.take(n).map(|_| ())
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16_le(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32_le(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

struct ParsedTrack {
    session: u8,
    number: u8,
    kind: TrackKind,
    format: Format,
    subchannel: Subchannel,
    stride: u64,
    start_lba: u32,
    length: u32,
    data_file_offset: u64,
}

pub fn read(mut file: Box<dyn Source>) -> Result<Disc, String> {
    let wrong = |e: &dyn std::fmt::Display| format!("the .cdi image cannot be read: {e}");
    let file_len = file.seek(SeekFrom::End(0)).map_err(|e| wrong(&e))?;
    if file_len < 16 {
        return Err("the .cdi image is too short".into());
    }

    let mut footer = [0u8; 8];
    file.seek(SeekFrom::Start(file_len - 8)).map_err(|e| wrong(&e))?;
    file.read_exact(&mut footer).map_err(|e| wrong(&e))?;
    let version = u32::from_le_bytes([footer[0], footer[1], footer[2], footer[3]]);
    let header_offset = u64::from(u32::from_le_bytes([footer[4], footer[5], footer[6], footer[7]]));

    let header_start = match version {
        CDI_V2 | CDI_V3 => header_offset,
        CDI_V35 => file_len
            .checked_sub(header_offset)
            .ok_or("the .cdi v3.5 header offset is out of range")?,
        _ => return Err(format!("unsupported .cdi version 0x{version:08X}")),
    };

    if header_start >= file_len.saturating_sub(8) {
        return Err("the .cdi header offset is outside the file".into());
    }
    let header_len = (file_len - 8) - header_start;
    if header_len > MAX_HEADER_BYTES {
        return Err("the .cdi header is too large".into());
    }

    let mut header_bytes = vec![0u8; header_len as usize];
    file.seek(SeekFrom::Start(header_start)).map_err(|e| wrong(&e))?;
    file.read_exact(&mut header_bytes).map_err(|e| wrong(&e))?;

    let mut r = Reader::new(&header_bytes);
    let session_count = r.u16_le()?;
    if session_count == 0 || session_count > 99 {
        return Err("the .cdi image has an invalid session count".into());
    }

    let mut parsed_tracks: Vec<ParsedTrack> = Vec::new();
    let mut data_offset: u64 = 0;
    let mut next_track_num: u8 = 1;

    for sess_idx in 0..session_count {
        let track_count = r.u16_le()?;
        for _ in 0..track_count {
            if next_track_num > 99 {
                return Err("a disc has from 1 to 99 tracks".into());
            }

            let temp = r.u32_le()?;
            if temp != 0 {
                r.skip(8)?;
            }

            let mark1 = r.take(10)?;
            let mark2 = r.take(10)?;
            if mark1 != TRACK_START_MARK || mark2 != TRACK_START_MARK {
                return Err("the .cdi track descriptor marker is invalid".into());
            }

            r.skip(4)?;
            let filename_len = usize::from(r.u8()?);
            r.skip(filename_len)?;
            r.skip(11)?;
            r.skip(4)?;
            r.skip(4)?;

            let cd_text_flag = r.u32_le()?;
            if cd_text_flag == 0x8000_0000 {
                r.skip(8)?;
            }

            r.skip(2)?;
            let pregap_length = r.u32_le()?;
            let length = r.u32_le()?;
            r.skip(6)?;
            let mode = r.u32_le()?;
            r.skip(12)?;
            let start_lba = r.u32_le()?;
            let total_length = r.u32_le()?;
            r.skip(16)?;
            let sector_size_code = r.u32_le()?;
            r.skip(29)?;

            if version != CDI_V2 {
                r.skip(5)?;
                let ext = r.u32_le()?;
                if ext == 0xFFFF_FFFF {
                    r.skip(78)?;
                }
            }

            let kind = match mode {
                0 => TrackKind::Audio,
                1 | 2 => TrackKind::Data,
                _ => return Err(format!("unsupported .cdi track mode {mode}")),
            };
            let (stride, format, subchannel) = match (kind, sector_size_code) {
                (TrackKind::Data, 0) => (2048u64, Format::Data, Subchannel::None),
                (TrackKind::Data, 1) => (MODE2_2336 as u64, Format::Mode2_2336, Subchannel::None),
                (_, 2) => (SECTOR as u64, Format::Raw, Subchannel::None),
                (_, 3) => ((SECTOR + SUBCODE) as u64, Format::Raw, Subchannel::Pw { raw: false }),
                _ => {
                    return Err(format!(
                        "unsupported .cdi sector size code {sector_size_code} for {kind:?} track"
                    ));
                }
            };

            if length == 0 {
                return Err(format!("track {next_track_num} of the .cdi image has no sectors"));
            }

            let pregap_bytes =
                u64::from(pregap_length).checked_mul(stride).ok_or("the .cdi pregap overflows")?;
            let length_bytes =
                u64::from(length).checked_mul(stride).ok_or("the .cdi track length overflows")?;
            let stored_sectors = total_length.max(pregap_length.saturating_add(length));
            let stored_bytes = u64::from(stored_sectors)
                .checked_mul(stride)
                .ok_or("the .cdi track size overflows")?;

            let data_file_offset =
                data_offset.checked_add(pregap_bytes).ok_or("the .cdi track offset overflows")?;
            let data_end =
                data_file_offset.checked_add(length_bytes).ok_or("the .cdi track end overflows")?;
            if data_end > header_start {
                return Err(format!(
                    "track {next_track_num} of the .cdi image extends past the track data area"
                ));
            }

            parsed_tracks.push(ParsedTrack {
                session: (sess_idx + 1) as u8,
                number: next_track_num,
                kind,
                format,
                subchannel,
                stride,
                start_lba,
                length,
                data_file_offset,
            });
            next_track_num += 1;

            data_offset =
                data_offset.checked_add(stored_bytes).ok_or("the .cdi data offset overflows")?;
        }

        // Session trailer: 4 bytes + 8 bytes (+ 1 byte for v3.0 / v3.5).
        let trailer = if version == CDI_V2 { 12 } else { 13 };
        if r.pos + trailer <= header_bytes.len() {
            r.skip(trailer)?;
        }
    }

    if parsed_tracks.is_empty() {
        return Err("the .cdi image has no tracks".into());
    }

    let is_gdrom = parsed_tracks.last().is_some_and(|t| {
        t.start_lba >= GD_HD_START_LBA && t.start_lba.saturating_add(t.length) > crate::MAX_SECTORS
    });
    let kind = if is_gdrom { DiscKind::GdRom } else { DiscKind::Cd };
    let mut layout = Layout::for_kind(kind);

    let mut current_session: u8 = 0;
    let mut session_first_track: u8 = 0;
    let mut session_start: u32 = 0;

    for (idx, t) in parsed_tracks.iter().enumerate() {
        if t.session != current_session {
            if current_session != 0
                && let Some(last) = layout.tracks.last()
            {
                layout.sessions.push(Session {
                    number: current_session,
                    first_track: session_first_track,
                    last_track: last.number,
                    start: session_start,
                    end: last.end,
                });
            }
            if t.start_lba < layout.next {
                return Err(format!(
                    "track {} of the .cdi image overlaps previous session",
                    t.number
                ));
            }
            layout.advance_to(t.start_lba)?;
            current_session = t.session;
            session_first_track = t.number;
            session_start = t.start_lba;
        } else if idx > 0 {
            if t.start_lba < layout.next {
                return Err(format!(
                    "track {} of the .cdi image overlaps previous track",
                    t.number
                ));
            }
            if t.start_lba > layout.next {
                let gap = t.start_lba - layout.next;
                layout.add(gap, Place::Silence)?;
            }
        }

        let pause = t.start_lba;
        let start = t.start_lba;
        let place = Place::File {
            file: 0,
            offset: t.data_file_offset,
            stride: t.stride,
            format: t.format,
            subchannel: t.subchannel,
        };
        layout.add(t.length, place)?;
        layout.tracks.push(Track {
            number: t.number,
            kind: t.kind,
            pause,
            start,
            end: layout.next,
        });
    }

    if current_session != 0
        && let Some(last) = layout.tracks.last()
    {
        layout.sessions.push(Session {
            number: current_session,
            first_track: session_first_track,
            last_track: last.number,
            start: session_start,
            end: last.end,
        });
    }

    file.seek(SeekFrom::Start(0)).map_err(|e| wrong(&e))?;
    Ok(layout.disc(Box::new(vec![file])))
}
