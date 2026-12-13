//! CD Subchannel Q frames, ECMA-130 CRC-16 validation, interleaved P-W subcode extraction, and
//! `.sbi` subchannel patch parsing.
//!
//! Facts here follow ECMA-130 (ISO/IEC 10149, Section 22.3.3) for 96-bit Subchannel Q frames and
//! CRC-16 (`G(x) = x^16 + x^12 + x^5 + 1`, initial `0x0000`, inverted parity), and the standard
//! `.sbi` binary patch format (`SBI\0` header followed by BCD MSF records of type 1, 2, or 3).

use crate::{LEAD_IN, SECTORS_PER_SECOND, Track, TrackKind, time};

/// Bytes in a single Subchannel Q frame (10 data bytes + 2 big-endian inverted CRC-16 bytes).
pub const SUBQ: usize = 12;

/// Bytes in a full raw P-W subcode block for one CD sector (96 frames x 8 channels).
pub const SUBCODE: usize = 96;

/// Maximum `.sbi` file size accepted when loading sidecars (1 MiB, far above any real disc).
pub(crate) const MAX_SBI_BYTES: u64 = 1 << 20;

/// Compute the ECMA-130 16-bit CRC over the first 10 bytes of a Subchannel Q frame.
///
/// Uses polynomial `0x1021` (`x^16 + x^12 + x^5 + 1`), initial value `0x0000`, MSB-first, and
/// inverts all 16 parity bits (`^ 0xFFFF`) as stored on disc.
#[must_use]
pub fn subq_crc(data: &[u8; 10]) -> u16 {
    let mut crc = 0u16;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc ^ 0xFFFF
}

/// Returns `true` when `subq[10..12]` matches the ECMA-130 CRC-16 of `subq[0..10]`.
#[must_use]
pub fn subq_crc_valid(subq: &[u8; SUBQ]) -> bool {
    let data: [u8; 10] =
        [subq[0], subq[1], subq[2], subq[3], subq[4], subq[5], subq[6], subq[7], subq[8], subq[9]];
    u16::from_be_bytes([subq[10], subq[11]]) == subq_crc(&data)
}

/// Extract the 12-byte Subchannel Q frame from 96 bytes of interleaved P-W subcode data.
///
/// In interleaved P-W subcode (ECMA-130 / MAME CHD `SUBTYPE:RW` and `SUBTYPE:RW_RAW`), each of
/// the 96 bytes holds one bit per channel (`bit 7 = P`, `bit 6 = Q`, `bits 5..0 = R..W`),
/// transmitted MSB-first.
#[must_use]
pub fn extract_subq_interleaved(subcode: &[u8; SUBCODE]) -> [u8; SUBQ] {
    let mut q = [0u8; SUBQ];
    for (i, &byte) in subcode.iter().enumerate() {
        if (byte & 0x40) != 0 {
            q[i / 8] |= 1 << (7 - (i % 8));
        }
    }
    q
}

/// Encode a 12-byte Subchannel Q frame into bit 6 (`0x40`) of a 96-byte interleaved P-W subcode
/// block (all other channel bits left zero).
#[must_use]
pub fn encode_subq_interleaved(subq: &[u8; SUBQ]) -> [u8; SUBCODE] {
    let mut subcode = [0u8; SUBCODE];
    for (i, out) in subcode.iter_mut().enumerate() {
        let bit = (subq[i / 8] >> (7 - (i % 8))) & 1;
        if bit != 0 {
            *out = 0x40;
        }
    }
    subcode
}

/// A single sector entry from an `.sbi` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SbiEntry {
    /// Type 1: complete 10-byte Subchannel Q payload (`Q[0..10]`).
    Full([u8; 10]),
    /// Type 2: modified relative MSF (`Q[3..6]`).
    RelativeMsf([u8; 3]),
    /// Type 3: modified absolute MSF (`Q[7..10]`).
    AbsoluteMsf([u8; 3]),
}

/// Parsed `.sbi` subchannel patch table, sorted by LBA for binary search.
#[derive(Debug, Clone)]
pub(crate) struct Sbi {
    entries: Vec<(u32, SbiEntry)>,
}

fn from_bcd(byte: u8) -> Option<u32> {
    let hi = byte >> 4;
    let lo = byte & 0x0F;
    (hi <= 9 && lo <= 9).then_some(u32::from(hi) * 10 + u32::from(lo))
}

fn to_bcd(value: u32) -> u8 {
    (((value / 10 % 10) << 4) | (value % 10)) as u8
}

fn sectors_to_bcd_msf(sectors: u32) -> [u8; 3] {
    let seconds = sectors / SECTORS_PER_SECOND;
    [to_bcd(seconds / 60), to_bcd(seconds % 60), to_bcd(sectors % SECTORS_PER_SECOND)]
}

impl Sbi {
    /// Parse an `.sbi` binary patch (`SBI\0` header followed by MSF records of type 1, 2, or 3).
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 4 || &bytes[..4] != b"SBI\0" {
            return Err("the .sbi file does not start with SBI\\0".into());
        }
        let mut entries = Vec::new();
        let mut pos = 4;
        while pos < bytes.len() {
            if bytes.len() - pos < 4 {
                return Err("the .sbi file has a cut-off record header".into());
            }
            let (m, s, f, kind) = (bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]);
            pos += 4;
            let (Some(mm), Some(ss), Some(ff)) = (from_bcd(m), from_bcd(s), from_bcd(f)) else {
                return Err("the .sbi file has an invalid BCD sector time".into());
            };
            if ss >= 60 || ff >= SECTORS_PER_SECOND {
                return Err("the .sbi file has an out-of-range sector time".into());
            }
            let total_frames = (mm * 60 + ss) * SECTORS_PER_SECOND + ff;
            let Some(lba) = total_frames.checked_sub(LEAD_IN) else {
                return Err("the .sbi file names a sector in the two-second lead-in".into());
            };
            let entry = match kind {
                1 => {
                    if bytes.len() - pos < 10 {
                        return Err("the .sbi file has a cut-off type 1 record".into());
                    }
                    let mut payload = [0u8; 10];
                    payload.copy_from_slice(&bytes[pos..pos + 10]);
                    pos += 10;
                    SbiEntry::Full(payload)
                }
                2 => {
                    if bytes.len() - pos < 3 {
                        return Err("the .sbi file has a cut-off type 2 record".into());
                    }
                    let payload = [bytes[pos], bytes[pos + 1], bytes[pos + 2]];
                    pos += 3;
                    SbiEntry::RelativeMsf(payload)
                }
                3 => {
                    if bytes.len() - pos < 3 {
                        return Err("the .sbi file has a cut-off type 3 record".into());
                    }
                    let payload = [bytes[pos], bytes[pos + 1], bytes[pos + 2]];
                    pos += 3;
                    SbiEntry::AbsoluteMsf(payload)
                }
                _ => return Err(format!("the .sbi file has unknown record type {kind}")),
            };
            entries.push((lba, entry));
        }
        entries.sort_by_key(|&(lba, _)| lba);
        // Keep the last record when duplicate LBAs appear.
        let mut deduped: Vec<(u32, SbiEntry)> = Vec::with_capacity(entries.len());
        for item in entries {
            if let Some(last) = deduped.last_mut()
                && last.0 == item.0
            {
                *last = item;
            } else {
                deduped.push(item);
            }
        }
        Ok(Self { entries: deduped })
    }

    /// Look up `lba` and return a 12-byte Subchannel Q frame with a guaranteed-invalid CRC.
    ///
    /// Every sector listed in an `.sbi` file had intentionally corrupted Subchannel Q (or CRC)
    /// on the physical disc; `.sbi` omits the two CRC bytes, so the returned CRC is inverted
    /// relative to `subq_crc(&q[0..10])` to preserve the bad-CRC hardware behavior.
    pub(crate) fn apply(&self, lba: u32, mut base: [u8; 10]) -> Option<[u8; SUBQ]> {
        let idx = self.entries.binary_search_by_key(&lba, |&(sector, _)| sector).ok()?;
        match self.entries[idx].1 {
            SbiEntry::Full(full) => base = full,
            SbiEntry::RelativeMsf(rel) => base[3..6].copy_from_slice(&rel),
            SbiEntry::AbsoluteMsf(abs) => base[7..10].copy_from_slice(&abs),
        }
        let bad_crc = (subq_crc(&base) ^ 0xFFFF).to_be_bytes();
        Some([
            base[0], base[1], base[2], base[3], base[4], base[5], base[6], base[7], base[8],
            base[9], bad_crc[0], bad_crc[1],
        ])
    }
}

/// Synthesize the 10-byte Mode-1 position Subchannel Q payload for `sector` from the disc TOC.
pub(crate) fn synthesize_payload(tracks: &[Track], total_sectors: u32, sector: u32) -> [u8; 10] {
    let [am, asec, af] = time(sector);
    if sector >= total_sectors {
        let rel = sectors_to_bcd_msf(sector.saturating_sub(total_sectors));
        let control_adr = match tracks.last().map(|t| t.kind) {
            Some(TrackKind::Data) => 0x41,
            _ => 0x01,
        };
        return [control_adr, 0xAA, 0x01, rel[0], rel[1], rel[2], 0x00, am, asec, af];
    }
    if let Some(track) = tracks.iter().find(|t| (t.pause..t.end).contains(&sector)) {
        let control_adr = match track.kind {
            TrackKind::Data => 0x41,
            TrackKind::Audio => 0x01,
        };
        let (index, rel_sectors) = if sector < track.start {
            (0x00, track.start - sector)
        } else {
            (0x01, sector - track.start)
        };
        let rel = sectors_to_bcd_msf(rel_sectors);
        [
            control_adr,
            to_bcd(u32::from(track.number)),
            index,
            rel[0],
            rel[1],
            rel[2],
            0x00,
            am,
            asec,
            af,
        ]
    } else {
        let rel = sectors_to_bcd_msf(sector);
        [0x41, 0x01, 0x01, rel[0], rel[1], rel[2], 0x00, am, asec, af]
    }
}

/// Synthesize a complete 12-byte Subchannel Q frame with a valid ECMA-130 CRC-16.
pub(crate) fn synthesize(tracks: &[Track], total_sectors: u32, sector: u32) -> [u8; SUBQ] {
    let base = synthesize_payload(tracks, total_sectors, sector);
    let crc = subq_crc(&base).to_be_bytes();
    [
        base[0], base[1], base[2], base[3], base[4], base[5], base[6], base[7], base[8], base[9],
        crc[0], crc[1],
    ]
}
