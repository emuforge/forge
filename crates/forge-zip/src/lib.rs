//! **Pure-Rust ZIP reader** for emuforge cores and hosts.
//!
//! Reads stored (method 0) and deflate-compressed (method 8) entries from an in-memory ZIP slice,
//! verifies CRC-32 checksums, enforces caller-chosen output size limits, and supports ZIP64
//! archives. Unlike the `zip` crate, it pulls in no `getrandom` or `wasm-bindgen`, so
//! `wasm32-unknown-unknown` builds keep zero host imports.
#![forbid(unsafe_code)]

use std::io::{Read, Seek, SeekFrom};

use flate2::read::DeflateDecoder;

const SIG_LOCAL_FILE: u32 = 0x0403_4B50;
const SIG_CENTRAL_DIR: u32 = 0x0201_4B50;
const SIG_EOCD: u32 = 0x0605_4B50;
const SIG_ZIP64_EOCD: u32 = 0x0606_4B50;
const SIG_ZIP64_LOCATOR: u32 = 0x0706_4B50;

const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

const EOCD_MIN_LEN: usize = 22;
const EOCD_MAX_COMMENT: usize = 0xFFFF;
const CENTRAL_HEADER_MIN_LEN: usize = 46;
const LOCAL_HEADER_MIN_LEN: usize = 30;

/// Returns `true` when `bytes` begins with a ZIP local file header or empty-archive EOCD magic.
#[must_use]
pub fn is_zip(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && (&bytes[..4] == b"PK\x03\x04" || &bytes[..4] == b"PK\x05\x06")
}

/// Metadata for one entry in a ZIP archive's central directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    name: String,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
    encrypted: bool,
}

impl Entry {
    /// Entry path as stored in the archive.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this entry represents a directory.
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }

    /// Uncompressed size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.uncompressed_size
    }

    /// Compressed size in bytes.
    #[must_use]
    pub fn compressed_size(&self) -> u64 {
        self.compressed_size
    }

    /// Expected IEEE CRC-32 of the uncompressed bytes.
    #[must_use]
    pub fn crc32(&self) -> u32 {
        self.crc32
    }

    /// Compression method (`0` = stored, `8` = deflate).
    #[must_use]
    pub fn method(&self) -> u16 {
        self.method
    }

    /// Whether it has a password.
    #[must_use]
    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }
}

/// An in-memory ZIP archive parsed from its central directory.
#[derive(Clone, Debug)]
pub struct Archive<'a> {
    data: &'a [u8],
    entries: Vec<Entry>,
}

impl<'a> Archive<'a> {
    /// Parses the ZIP central directory from `data`.
    ///
    /// # Errors
    /// Returns an error message if `data` is not a valid ZIP archive or is truncated.
    pub fn open(data: &'a [u8]) -> Result<Self, String> {
        let eocd_pos = find_eocd(data).ok_or_else(|| "not a valid zip archive".to_owned())?;
        let mut entry_count = u64::from(read_u16(data, eocd_pos + 10)?);
        let mut cd_size = u64::from(read_u32(data, eocd_pos + 12)?);
        let mut cd_offset = u64::from(read_u32(data, eocd_pos + 16)?);

        if entry_count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
            let (count64, size64, offset64) = read_zip64_eocd(data, eocd_pos)?;
            if entry_count == 0xFFFF {
                entry_count = count64;
            }
            if cd_size == 0xFFFF_FFFF {
                cd_size = size64;
            }
            if cd_offset == 0xFFFF_FFFF {
                cd_offset = offset64;
            }
        }

        let cd_start =
            usize::try_from(cd_offset).map_err(|_| "zip central directory out of range")?;
        let cd_len = usize::try_from(cd_size).map_err(|_| "zip central directory out of range")?;
        let cd_end = cd_start
            .checked_add(cd_len)
            .filter(|&end| end <= data.len())
            .ok_or_else(|| "zip central directory is truncated".to_owned())?;
        let entries = parse_central_directory(data, cd_start, cd_end, entry_count)?;
        Ok(Self { data, entries })
    }

    /// Number of entries in the archive.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the archive contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All central directory entries in archive order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Decompresses entry `index`, verifying its CRC-32 and enforcing `max_bytes`.
    ///
    /// # Errors
    /// Returns an error if the index is invalid, the entry is encrypted or uses an unsupported
    /// compression method, the output exceeds `max_bytes`, or the data / CRC-32 is invalid.
    pub fn read_entry(&self, index: usize, max_bytes: u64) -> Result<Vec<u8>, String> {
        let entry = self
            .entries
            .get(index)
            .ok_or_else(|| format!("zip entry index {index} out of range"))?;
        if entry.encrypted {
            return Err(format!("zip entry '{}' is encrypted", entry.name));
        }
        if entry.uncompressed_size > max_bytes {
            return Err("it is too large for a game".into());
        }

        let local = usize::try_from(entry.local_header_offset)
            .map_err(|_| format!("zip entry '{}' offset out of range", entry.name))?;
        if local + LOCAL_HEADER_MIN_LEN > self.data.len() {
            return Err(format!("zip entry '{}' local header is truncated", entry.name));
        }
        if read_u32(self.data, local)? != SIG_LOCAL_FILE {
            return Err(format!("zip entry '{}' has an invalid local header", entry.name));
        }
        let local_name_len = usize::from(read_u16(self.data, local + 26)?);
        let local_extra_len = usize::from(read_u16(self.data, local + 28)?);
        let data_start = local
            .checked_add(LOCAL_HEADER_MIN_LEN)
            .and_then(|v| v.checked_add(local_name_len))
            .and_then(|v| v.checked_add(local_extra_len))
            .ok_or_else(|| format!("zip entry '{}' data offset overflow", entry.name))?;
        let comp_len = usize::try_from(entry.compressed_size)
            .map_err(|_| format!("zip entry '{}' compressed size out of range", entry.name))?;
        let data_end = data_start
            .checked_add(comp_len)
            .filter(|&end| end <= self.data.len())
            .ok_or_else(|| format!("zip entry '{}' data is truncated", entry.name))?;

        let compressed = &self.data[data_start..data_end];
        let out = match entry.method {
            METHOD_STORED => {
                if compressed.len() as u64 > max_bytes {
                    return Err("it is too large for a game".into());
                }
                compressed.to_vec()
            }
            METHOD_DEFLATE => {
                let cap = usize::try_from(entry.uncompressed_size.min(max_bytes)).unwrap_or(0);
                let mut out = Vec::with_capacity(cap.min(1 << 20));
                DeflateDecoder::new(compressed)
                    .take(max_bytes.saturating_add(1))
                    .read_to_end(&mut out)
                    .map_err(|e| format!("failed to decompress '{}': {e}", entry.name))?;
                if out.len() as u64 > max_bytes {
                    return Err("it is too large for a game".into());
                }
                out
            }
            other => {
                return Err(format!(
                    "zip entry '{}' uses unsupported compression method {other}",
                    entry.name
                ));
            }
        };

        if out.len() as u64 != entry.uncompressed_size {
            return Err(format!(
                "zip entry '{}' size mismatch: expected {}, got {}",
                entry.name,
                entry.uncompressed_size,
                out.len()
            ));
        }
        let actual_crc = crc32fast::hash(&out);
        if actual_crc != entry.crc32 {
            return Err(format!(
                "zip entry '{}' CRC-32 mismatch: expected {:08x}, got {:08x}",
                entry.name, entry.crc32, actual_crc
            ));
        }
        Ok(out)
    }

    /// Decompresses the first entry whose name matches `name`, enforcing `max_bytes`.
    ///
    /// # Errors
    /// Returns an error if no entry has that name or decompression / verification fails.
    pub fn read_by_name(&self, name: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
        let index = self
            .entries
            .iter()
            .position(|e| e.name == name)
            .ok_or_else(|| format!("zip entry '{name}' not found"))?;
        self.read_entry(index, max_bytes)
    }
}

/// Reads the central directory of a ZIP file through `file`, without reading its entries: the
/// end of the file, then the directory itself. Folder-wide indexes of many archives use it.
///
/// # Errors
/// Returns an error message if `file` cannot be read or is not a valid ZIP archive.
pub fn read_directory<R: Read + Seek>(file: &mut R) -> Result<Vec<Entry>, String> {
    let len = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let tail_len = len.min((EOCD_MIN_LEN + EOCD_MAX_COMMENT + 20) as u64);
    let tail = read_range(file, len - tail_len, tail_len)?;
    let eocd = find_eocd(&tail).ok_or_else(|| "not a valid zip archive".to_owned())?;
    let (count, cd_size, cd_offset) =
        if eocd >= 20 && read_u32(&tail, eocd - 20)? == SIG_ZIP64_LOCATOR {
            let eocd64_at = read_u64(&tail, eocd - 20 + 8)?;
            let eocd64 = read_range(file, eocd64_at, 56)?;
            if read_u32(&eocd64, 0)? != SIG_ZIP64_EOCD {
                return Err("invalid zip64 end-of-central-directory signature".into());
            }
            (read_u64(&eocd64, 32)?, read_u64(&eocd64, 40)?, read_u64(&eocd64, 48)?)
        } else {
            (
                u64::from(read_u16(&tail, eocd + 10)?),
                u64::from(read_u32(&tail, eocd + 12)?),
                u64::from(read_u32(&tail, eocd + 16)?),
            )
        };
    if cd_offset.checked_add(cd_size).is_none_or(|end| end > len) {
        return Err("zip central directory is truncated".into());
    }
    let cd = read_range(file, cd_offset, cd_size)?;
    parse_central_directory(&cd, 0, cd.len(), count)
}

/// Where the bytes of `entry`, which [`read_directory`] listed, start in `file`, for a reader that
/// unpacks them itself.
///
/// # Errors
/// Returns an error if the entry's own header cannot be read or is not valid.
pub fn data_start<R: Read + Seek>(file: &mut R, entry: &Entry) -> Result<u64, String> {
    let header = read_range(file, entry.local_header_offset, LOCAL_HEADER_MIN_LEN as u64)?;
    if read_u32(&header, 0)? != SIG_LOCAL_FILE {
        return Err(format!("zip entry '{}' has an invalid local header", entry.name));
    }
    let skip = u64::from(read_u16(&header, 26)?) + u64::from(read_u16(&header, 28)?);
    Ok(entry.local_header_offset + LOCAL_HEADER_MIN_LEN as u64 + skip)
}

/// Decompresses `entry`, which [`read_directory`] listed, reading only its own bytes through
/// `file`; verifies its CRC-32 and enforces `max_bytes` as [`Archive::read_entry`] does.
///
/// # Errors
/// Returns an error if the entry cannot be read, is too large, or its data or CRC-32 is invalid.
pub fn read_entry_from<R: Read + Seek>(
    file: &mut R,
    entry: &Entry,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    if entry.compressed_size > max_bytes.saturating_mul(2).max(1 << 20) {
        return Err("it is too large for a game".into());
    }
    let data_at = data_start(file, entry)?;
    let compressed = read_range(file, data_at, entry.compressed_size)?;
    let single = Entry { local_header_offset: 0, ..entry.clone() };
    let mut local = Vec::with_capacity(LOCAL_HEADER_MIN_LEN + compressed.len());
    local.extend_from_slice(&SIG_LOCAL_FILE.to_le_bytes());
    local.extend_from_slice(&[0; LOCAL_HEADER_MIN_LEN - 4]);
    local.extend_from_slice(&compressed);
    Archive { data: &local, entries: vec![single] }.read_entry(0, max_bytes)
}

fn parse_central_directory(
    data: &[u8],
    cd_start: usize,
    cd_end: usize,
    entry_count: u64,
) -> Result<Vec<Entry>, String> {
    let cd_len = cd_end - cd_start;

    let max_possible = cd_len / CENTRAL_HEADER_MIN_LEN;
    let expected = usize::try_from(entry_count).unwrap_or(usize::MAX);
    if expected > max_possible {
        return Err("zip central directory entry count exceeds directory size".into());
    }

    let mut entries = Vec::with_capacity(expected);
    let mut pos = cd_start;
    for _ in 0..expected {
        if pos + CENTRAL_HEADER_MIN_LEN > cd_end {
            return Err("zip central directory entry is truncated".into());
        }
        if read_u32(data, pos)? != SIG_CENTRAL_DIR {
            return Err("invalid zip central directory header".into());
        }
        let flags = read_u16(data, pos + 8)?;
        let method = read_u16(data, pos + 10)?;
        let crc32 = read_u32(data, pos + 16)?;
        let mut compressed_size = u64::from(read_u32(data, pos + 20)?);
        let mut uncompressed_size = u64::from(read_u32(data, pos + 24)?);
        let name_len = usize::from(read_u16(data, pos + 28)?);
        let extra_len = usize::from(read_u16(data, pos + 30)?);
        let comment_len = usize::from(read_u16(data, pos + 32)?);
        let mut local_header_offset = u64::from(read_u32(data, pos + 42)?);

        let name_start = pos + CENTRAL_HEADER_MIN_LEN;
        let extra_start = name_start + name_len;
        let comment_start = extra_start + extra_len;
        let next = comment_start + comment_len;
        if next > cd_end {
            return Err("zip central directory entry extends past directory".into());
        }

        if uncompressed_size == 0xFFFF_FFFF
            || compressed_size == 0xFFFF_FFFF
            || local_header_offset == 0xFFFF_FFFF
        {
            apply_zip64_extra(
                &data[extra_start..comment_start],
                &mut uncompressed_size,
                &mut compressed_size,
                &mut local_header_offset,
            )?;
        }

        let name = String::from_utf8_lossy(&data[name_start..extra_start]).into_owned();
        entries.push(Entry {
            name,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
            encrypted: flags & 1 != 0,
        });
        pos = next;
    }

    Ok(entries)
}

fn read_range<R: Read + Seek>(file: &mut R, at: u64, len: u64) -> Result<Vec<u8>, String> {
    let len = usize::try_from(len).map_err(|_| "zip range out of range".to_owned())?;
    file.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
    let mut out = vec![0; len];
    file.read_exact(&mut out).map_err(|_| "unexpected end of zip archive".to_owned())?;
    Ok(out)
}

fn find_eocd(data: &[u8]) -> Option<usize> {
    if data.len() < EOCD_MIN_LEN {
        return None;
    }
    let min_pos = data.len().saturating_sub(EOCD_MIN_LEN + EOCD_MAX_COMMENT);
    let mut pos = data.len() - EOCD_MIN_LEN;
    loop {
        if read_u32(data, pos).ok() == Some(SIG_EOCD) {
            let comment_len = usize::from(read_u16(data, pos + 20).ok()?);
            if pos + EOCD_MIN_LEN + comment_len == data.len() {
                return Some(pos);
            }
        }
        if pos == min_pos {
            return None;
        }
        pos -= 1;
    }
}

fn read_zip64_eocd(data: &[u8], eocd_pos: usize) -> Result<(u64, u64, u64), String> {
    if eocd_pos < 20 {
        return Err("missing zip64 end-of-central-directory locator".into());
    }
    let locator = eocd_pos - 20;
    if read_u32(data, locator)? != SIG_ZIP64_LOCATOR {
        return Err("invalid zip64 end-of-central-directory locator".into());
    }
    let eocd64_off = usize::try_from(read_u64(data, locator + 8)?)
        .map_err(|_| "zip64 central directory offset out of range")?;
    if eocd64_off + 56 > data.len() {
        return Err("zip64 end-of-central-directory record is truncated".into());
    }
    if read_u32(data, eocd64_off)? != SIG_ZIP64_EOCD {
        return Err("invalid zip64 end-of-central-directory signature".into());
    }
    let count = read_u64(data, eocd64_off + 32)?;
    let size = read_u64(data, eocd64_off + 40)?;
    let offset = read_u64(data, eocd64_off + 48)?;
    Ok((count, size, offset))
}

fn apply_zip64_extra(
    extra: &[u8],
    uncompressed_size: &mut u64,
    compressed_size: &mut u64,
    local_header_offset: &mut u64,
) -> Result<(), String> {
    let mut pos = 0;
    while pos + 4 <= extra.len() {
        let header_id = read_u16(extra, pos)?;
        let field_len = usize::from(read_u16(extra, pos + 2)?);
        pos += 4;
        if pos + field_len > extra.len() {
            return Err("zip64 extra field is truncated".into());
        }
        if header_id == 0x0001 {
            let mut cur = pos;
            let end = pos + field_len;
            if *uncompressed_size == 0xFFFF_FFFF {
                if cur + 8 > end {
                    return Err("zip64 extra field missing uncompressed size".into());
                }
                *uncompressed_size = read_u64(extra, cur)?;
                cur += 8;
            }
            if *compressed_size == 0xFFFF_FFFF {
                if cur + 8 > end {
                    return Err("zip64 extra field missing compressed size".into());
                }
                *compressed_size = read_u64(extra, cur)?;
                cur += 8;
            }
            if *local_header_offset == 0xFFFF_FFFF {
                if cur + 8 > end {
                    return Err("zip64 extra field missing local header offset".into());
                }
                *local_header_offset = read_u64(extra, cur)?;
            }
            return Ok(());
        }
        pos += field_len;
    }
    Err("missing zip64 extra field for 64-bit zip entry".into())
}

fn read_u16(data: &[u8], at: usize) -> Result<u16, String> {
    let bytes: [u8; 2] = data
        .get(at..at + 2)
        .ok_or_else(|| "unexpected end of zip archive".to_owned())?
        .try_into()
        .expect("2 bytes");
    Ok(u16::from_le_bytes(bytes))
}

fn read_u32(data: &[u8], at: usize) -> Result<u32, String> {
    let bytes: [u8; 4] = data
        .get(at..at + 4)
        .ok_or_else(|| "unexpected end of zip archive".to_owned())?
        .try_into()
        .expect("4 bytes");
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(data: &[u8], at: usize) -> Result<u64, String> {
    let bytes: [u8; 8] = data
        .get(at..at + 8)
        .ok_or_else(|| "unexpected end of zip archive".to_owned())?
        .try_into()
        .expect("8 bytes");
    Ok(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn make_zip(entries: &[(&str, &[u8], CompressionMethod)], comment: &str) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            if !comment.is_empty() {
                writer.set_comment(comment).unwrap();
            }
            for &(name, data, method) in entries {
                let opts = SimpleFileOptions::default().compression_method(method);
                if name.ends_with('/') {
                    writer.add_directory(name, opts).unwrap();
                } else {
                    writer.start_file(name, opts).unwrap();
                    writer.write_all(data).unwrap();
                }
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn reads_stored_and_deflated_entries_with_directories_and_comments() {
        let big: Vec<u8> = (0..4096).map(|i| ((i * 7) & 0xFF) as u8).collect();
        let bytes = make_zip(
            &[
                ("roms/", &[], CompressionMethod::Stored),
                ("roms/044-p1.rom", b"hello neo geo", CompressionMethod::Stored),
                ("roms/044-c1.rom", &big, CompressionMethod::Deflated),
            ],
            "archive comment with PK\x05\x06 decoy",
        );

        assert!(is_zip(&bytes));
        let archive = Archive::open(&bytes).unwrap();
        assert_eq!(archive.len(), 3);
        assert!(archive.entries()[0].is_dir());
        assert_eq!(archive.read_by_name("roms/044-p1.rom", 1024).unwrap(), b"hello neo geo");
        assert_eq!(archive.read_by_name("roms/044-c1.rom", 8192).unwrap(), big);
    }

    #[test]
    fn rejects_entries_exceeding_size_limit_and_corrupt_crc() {
        let payload = vec![0xA5u8; 4096];
        let mut bytes = make_zip(&[("game.rom", &payload, CompressionMethod::Deflated)], "");

        let archive = Archive::open(&bytes).unwrap();
        let err = archive.read_entry(0, 1024).unwrap_err();
        assert!(err.contains("too large"), "{err}");

        // Flip a byte in the central directory CRC-32 field (offset +16 inside CD header).
        let cd_pos = bytes.windows(4).position(|w| w == SIG_CENTRAL_DIR.to_le_bytes()).unwrap();
        bytes[cd_pos + 16] ^= 0xFF;

        let corrupt = Archive::open(&bytes).unwrap();
        let crc_err = corrupt.read_entry(0, 8192).unwrap_err();
        assert!(crc_err.contains("CRC-32"), "{crc_err}");
    }

    #[test]
    fn rejects_non_zip_and_truncated_archives() {
        assert!(!is_zip(b"NEO\x00"));
        assert!(Archive::open(b"not a zip").is_err());

        let bytes = make_zip(&[("a.bin", b"1234", CompressionMethod::Stored)], "");
        assert!(Archive::open(&bytes[..bytes.len() - 5]).is_err());
    }

    #[test]
    fn a_seekable_file_lists_its_directory_and_reads_one_entry_alone() {
        let big: Vec<u8> = (0..70_000).map(|i| ((i * 13) & 0xFF) as u8).collect();
        let bytes = make_zip(
            &[
                ("a.bin", b"1234", CompressionMethod::Stored),
                ("sub/b.bin", &big, CompressionMethod::Deflated),
            ],
            "comment",
        );
        let mut file = Cursor::new(bytes.clone());
        let entries = read_directory(&mut file).unwrap();
        assert_eq!(entries, Archive::open(&bytes).unwrap().entries());
        assert_eq!(read_entry_from(&mut file, &entries[1], 1 << 20).unwrap(), big);
        assert_eq!(read_entry_from(&mut file, &entries[0], 16).unwrap(), b"1234");
        assert!(read_entry_from(&mut file, &entries[1], 1024).is_err(), "over the limit");
        assert!(read_directory(&mut Cursor::new(b"not a zip".to_vec())).is_err());
    }
}
