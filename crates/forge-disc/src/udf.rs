//! Read-only ECMA-167 / OSTA UDF file system reader for optical discs.
//!
//! Implements the volume recognition sequence (ECMA-167 Part 2, clauses 8 and 9), descriptor tags
//! and CRC-ITU-T checks (Part 3, clause 7.2), Anchor Volume Descriptor Pointer and Volume
//! Descriptor Sequence parsing (Part 3, clause 10), File Set Descriptor, File Identifier
//! Descriptor, File Entry and Extended File Entry traversal (Part 4, clause 14), and OSTA UDF
//! CS0 compressed Unicode string decoding.

use crate::{DVD_SECTOR, Disc};
use std::collections::BTreeMap;

/// Descriptor tag identifier: Primary Volume Descriptor (ECMA-167, 3/10.1).
pub const TAG_PRIMARY_VOLUME: u16 = 1;
/// Descriptor tag identifier: Anchor Volume Descriptor Pointer (ECMA-167, 3/10.2).
pub const TAG_ANCHOR_VOLUME_DESCRIPTOR_POINTER: u16 = 2;
/// Descriptor tag identifier: Volume Descriptor Pointer (ECMA-167, 3/10.3).
pub const TAG_VOLUME_DESCRIPTOR_POINTER: u16 = 3;
/// Descriptor tag identifier: Partition Descriptor (ECMA-167, 3/10.5).
pub const TAG_PARTITION: u16 = 5;
/// Descriptor tag identifier: Logical Volume Descriptor (ECMA-167, 3/10.6).
pub const TAG_LOGICAL_VOLUME: u16 = 6;
/// Descriptor tag identifier: Terminating Descriptor (ECMA-167, 3/10.9).
pub const TAG_TERMINATING: u16 = 8;
/// Descriptor tag identifier: File Set Descriptor (ECMA-167, 4/14.1).
pub const TAG_FILE_SET: u16 = 256;
/// Descriptor tag identifier: File Identifier Descriptor (ECMA-167, 4/14.4).
pub const TAG_FILE_IDENTIFIER: u16 = 257;
/// Descriptor tag identifier: Allocation Extent Descriptor (ECMA-167, 4/14.5).
pub const TAG_ALLOCATION_EXTENT: u16 = 258;
/// Descriptor tag identifier: File Entry (ECMA-167, 4/14.9).
pub const TAG_FILE_ENTRY: u16 = 261;
/// Descriptor tag identifier: Extended File Entry (ECMA-167, 4/14.17).
pub const TAG_EXTENDED_FILE_ENTRY: u16 = 266;

/// First sector of the Volume Recognition Sequence (byte offset 32,768, ECMA-167 2/8.3.1).
const VRS_START_SECTOR: u32 = 16;
/// Maximum sectors scanned in the Volume Recognition Sequence.
const VRS_MAX_SECTORS: u32 = 64;
/// Standard Anchor Volume Descriptor Pointer sector (ECMA-167 3/8.4.2.1).
const AVDP_SECTOR: u32 = 256;
/// Safety cap on Volume Descriptor Sequence extents followed.
const MAX_VDS_SECTORS: u32 = 256;
/// Safety cap on chained Allocation Extent Descriptors followed.
const MAX_ALLOC_CHAINS: usize = 64;
/// Safety cap on directory listing size read into memory (16 MiB).
const MAX_DIR_BYTES: usize = 16 << 20;

/// ECMA-167 Part 3 clause 7.2.6 Descriptor CRC: 16-bit CRC-ITU-T (`x^16 + x^12 + x^5 + 1`,
/// polynomial `0x1021`, initial value `0x0000`, MSB-first).
///
/// ECMA-167 3/7.2.6 Note 4 example: `crc_itu_t(&[0x70, 0x6A, 0x77]) == 0x3299`.
#[must_use]
pub fn crc_itu_t(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// ECMA-167 Part 3 clause 7.2.3 Tag Checksum: sum modulo 256 of bytes 0..4 and 5..16.
#[must_use]
pub fn tag_checksum(tag: &[u8; 16]) -> u8 {
    let mut sum = 0u8;
    for (i, &b) in tag.iter().enumerate() {
        if i != 4 {
            sum = sum.wrapping_add(b);
        }
    }
    sum
}

/// Decodes an OSTA UDF CS0 compressed Unicode byte sequence (OSTA UDF, clause 2.1.1).
///
/// - Empty input decodes to an empty string.
/// - Compression ID `8` (`0x08`): 8-bit ISO-8859-1 characters (`U+0000`..`U+00FF`).
/// - Compression ID `16` (`0x10`): 16-bit big-endian BMP Unicode characters.
///
/// # Errors
///
/// Returns an error if the compression ID is unsupported or a 16-bit sequence has an odd byte
/// length or invalid UTF-16 surrogate.
pub fn decode_cs0(bytes: &[u8]) -> Result<String, String> {
    let Some((&compression_id, rest)) = bytes.split_first() else {
        return Ok(String::new());
    };
    match compression_id {
        8 => Ok(rest.iter().map(|&b| char::from(b)).collect()),
        16 => {
            if !rest.len().is_multiple_of(2) {
                return Err("odd byte count in 16-bit CS0 string".into());
            }
            let units: Vec<u16> =
                rest.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
            String::from_utf16(&units).map_err(|_| "invalid UTF-16 in CS0 string".into())
        }
        other => Err(format!("unsupported OSTA CS0 compression id {other}")),
    }
}

/// Decodes a fixed-length ECMA-167 `dstring` field using OSTA CS0 (ECMA-167 1/7.2.12).
///
/// The last byte holds the encoded length (including the compression ID byte). An all-zero field
/// decodes to the empty string.
///
/// # Errors
///
/// Returns an error if the length byte exceeds the field capacity or CS0 decoding fails.
pub fn decode_dstring(field: &[u8]) -> Result<String, String> {
    let Some(&len_byte) = field.last() else {
        return Ok(String::new());
    };
    let len = usize::from(len_byte);
    if len == 0 {
        return Ok(String::new());
    }
    if len > field.len() - 1 {
        return Err("dstring length exceeds field size".into());
    }
    decode_cs0(&field[..len])
}

/// A parsed 16-byte ECMA-167 Descriptor Tag (Part 3 / Part 4, clause 7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorTag {
    /// Tag Identifier (RBP 0).
    pub id: u16,
    /// Descriptor Version (RBP 2).
    pub version: u16,
    /// Tag Serial Number (RBP 6).
    pub serial: u16,
    /// Descriptor CRC (RBP 8).
    pub crc: u16,
    /// Descriptor CRC Length in bytes following the tag (RBP 10).
    pub crc_len: u16,
    /// Tag Location: logical sector or logical block number (RBP 12).
    pub location: u32,
}

impl DescriptorTag {
    /// Parses and validates a 16-byte Descriptor Tag at the start of `buf`.
    ///
    /// Checks the tag checksum (3/7.2.3), checks `crc` against `crc_itu_t` when `crc_len > 0`
    /// and the payload fits in `buf`, and verifies `location` if `expected_location` is given.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error if the tag is truncated or fails validation.
    pub fn parse(buf: &[u8], expected_location: Option<u32>) -> Result<Self, String> {
        if buf.len() < 16 {
            return Err("descriptor tag is truncated".into());
        }
        let mut raw = [0u8; 16];
        raw.copy_from_slice(&buf[..16]);
        if raw[4] != tag_checksum(&raw) {
            return Err("descriptor tag checksum mismatch".into());
        }
        let tag = Self {
            id: u16::from_le_bytes([raw[0], raw[1]]),
            version: u16::from_le_bytes([raw[2], raw[3]]),
            serial: u16::from_le_bytes([raw[6], raw[7]]),
            crc: u16::from_le_bytes([raw[8], raw[9]]),
            crc_len: u16::from_le_bytes([raw[10], raw[11]]),
            location: u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]),
        };
        if let Some(expected) = expected_location
            && tag.location != expected
        {
            return Err(format!(
                "descriptor tag location {} does not match expected {}",
                tag.location, expected
            ));
        }
        let crc_len = usize::from(tag.crc_len);
        if crc_len > 0 {
            let end = 16usize.checked_add(crc_len).ok_or("descriptor CRC length overflow")?;
            if end > buf.len() {
                return Err("descriptor CRC length exceeds buffer".into());
            }
            if crc_itu_t(&buf[16..end]) != tag.crc {
                return Err("descriptor CRC mismatch".into());
            }
        }
        Ok(tag)
    }
}

/// An ECMA-167 `extent_ad` (Part 3, clause 7.1): byte length and starting logical sector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExtentAd {
    length: u32,
    location: u32,
}

impl ExtentAd {
    fn parse(bytes: &[u8]) -> Self {
        Self {
            length: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            location: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }
}

/// An ECMA-167 `long_ad` (Part 4, clause 14.14.2): extent length (with top 2 type bits),
/// logical block number, and partition reference number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LongAd {
    raw_length: u32,
    block: u32,
    partition_ref: u16,
}

impl LongAd {
    fn parse(bytes: &[u8]) -> Self {
        Self {
            raw_length: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            block: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            partition_ref: u16::from_le_bytes([bytes[8], bytes[9]]),
        }
    }

    fn length(self) -> u32 {
        self.raw_length & 0x3FFF_FFFF
    }
}

/// A parsed Partition Descriptor record (ECMA-167, 3/10.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Partition {
    start_sector: u32,
    length_sectors: u32,
}

/// Whether a directory entry is a regular file or a subdirectory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file (ECMA-167 4/14.6.6 File Type 5).
    File,
    /// A directory (ECMA-167 4/14.6.6 File Type 4).
    Directory,
}

/// One directory entry in a UDF volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Decoded file or directory name.
    pub name: String,
    /// File or directory.
    pub kind: EntryKind,
    /// File byte size (`Information Length` from its File Entry / Extended File Entry).
    pub size: u64,
    /// Logical block number of the entry's ICB within its partition.
    pub icb_block: u32,
    /// Partition reference number of the entry's ICB.
    pub icb_partition: u16,
    /// Whether the Hidden characteristic bit (bit 0) is set in its File Identifier Descriptor.
    pub hidden: bool,
}

/// Parsed allocation descriptor extracted from a File Entry or Extended File Entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AllocExtent {
    /// Extent type from bits 30..31 (ECMA-167 4/14.14.1.1):
    /// 0 = recorded & allocated, 1 = allocated not recorded, 2 = not recorded/allocated, 3 = next AD.
    extent_type: u8,
    /// Byte length of the extent (bits 0..30).
    length: u32,
    /// Logical block number within `partition_ref`.
    block: u32,
    /// Partition reference number.
    partition_ref: u16,
}

/// Parsed File Entry (tag 261) or Extended File Entry (tag 266).
struct ParsedFileEntry {
    file_type: u8,
    ad_type: u8,
    info_length: u64,
    inline_data: Vec<u8>,
    extents: Vec<AllocExtent>,
}

/// Returns `true` if `disc` carries an ECMA-167 / OSTA UDF Volume Recognition Sequence
/// (`BEA01` followed by `NSR02` or `NSR03`) starting at sector 16.
#[must_use]
pub fn has_udf(disc: &mut Disc) -> bool {
    let mut saw_bea = false;
    let mut saw_nsr = false;
    let mut sector = [0u8; DVD_SECTOR];
    let limit = disc.sectors().min(VRS_START_SECTOR + VRS_MAX_SECTORS);
    for lba in VRS_START_SECTOR..limit {
        if disc.read_user_sector(lba, &mut sector).is_err() {
            break;
        }
        let id = &sector[1..6];
        match id {
            b"BEA01" => saw_bea = true,
            b"NSR02" | b"NSR03" => saw_nsr = true,
            b"TEA01" => break,
            b"CD001" | b"BOOT2" | b"CDW02" => {}
            _ => {
                if saw_bea {
                    break;
                }
            }
        }
    }
    saw_bea && saw_nsr
}

/// A mounted read-only ECMA-167 / OSTA UDF volume.
#[derive(Debug, Clone)]
pub struct Volume {
    logical_volume_id: String,
    block_size: u32,
    /// Partition descriptors indexed by Partition Number.
    partitions: BTreeMap<u16, Partition>,
    /// Partition map table: partition reference index -> Partition Number (Type 1 maps).
    partition_maps: Vec<u16>,
    /// Root directory ICB location.
    root_icb: LongAd,
}

impl Volume {
    /// Opens and validates the UDF volume structure on `disc`.
    ///
    /// Follows ECMA-167 Part 2 (VRS), Part 3 (AVDP at sector 256 or near volume end, Main or
    /// Reserve VDS), and Part 4 (File Set Descriptor).
    ///
    /// # Errors
    ///
    /// Returns a human-readable error if no valid UDF volume is present.
    pub fn open(disc: &mut Disc) -> Result<Self, String> {
        if !has_udf(disc) {
            return Err("the disc has no ECMA-167/UDF volume recognition sequence".into());
        }

        let (main_vds, reserve_vds) = find_avdp(disc)?;
        let vds = parse_vds(disc, main_vds).or_else(|main_err| {
            if reserve_vds.length > 0 { parse_vds(disc, reserve_vds) } else { Err(main_err) }
        })?;

        let mut volume = Self {
            logical_volume_id: vds.logical_volume_id,
            block_size: vds.block_size,
            partitions: vds.partitions,
            partition_maps: vds.partition_maps,
            root_icb: LongAd { raw_length: 0, block: 0, partition_ref: 0 },
        };

        // Read the File Set Descriptor (ECMA-167 4/14.1) referenced by the LVD's
        // Logical Volume Contents Use field (BP 248..264).
        let fsd_lba = volume.resolve_block(vds.fsd_loc.partition_ref, vds.fsd_loc.block)?;
        let mut fsd = [0u8; DVD_SECTOR];
        disc.read_user_sector(fsd_lba, &mut fsd)
            .map_err(|e| format!("cannot read UDF file set descriptor: {e}"))?;
        let tag = DescriptorTag::parse(&fsd, Some(vds.fsd_loc.block))?;
        if tag.id != TAG_FILE_SET {
            return Err(format!("expected UDF file set descriptor (256), got tag {}", tag.id));
        }
        // Root Directory ICB is at BP 400..416 (ECMA-167 4/14.1).
        volume.root_icb = LongAd::parse(&fsd[400..416]);
        if volume.root_icb.length() == 0 {
            return Err("UDF file set descriptor has an empty root directory ICB".into());
        }

        Ok(volume)
    }

    /// The decoded Logical Volume Identifier from the Logical Volume Descriptor.
    #[must_use]
    pub fn logical_volume_id(&self) -> &str {
        &self.logical_volume_id
    }

    /// Logical block size in bytes (2,048 on DVD-ROM).
    #[must_use]
    pub const fn block_size(&self) -> u32 {
        self.block_size
    }

    /// Starting logical sector of the partition identified by `partition_ref`.
    #[must_use]
    pub fn partition_start(&self, partition_ref: u16) -> Option<u32> {
        let number = *self.partition_maps.get(usize::from(partition_ref))?;
        self.partitions.get(&number).map(|p| p.start_sector)
    }

    /// Length in sectors of the partition identified by `partition_ref`.
    #[must_use]
    pub fn partition_length(&self, partition_ref: u16) -> Option<u32> {
        let number = *self.partition_maps.get(usize::from(partition_ref))?;
        self.partitions.get(&number).map(|p| p.length_sectors)
    }

    /// Resolves `(partition_ref, logical_block)` to a disc LBA.
    fn resolve_block(&self, partition_ref: u16, block: u32) -> Result<u32, String> {
        let number = *self
            .partition_maps
            .get(usize::from(partition_ref))
            .ok_or_else(|| format!("unknown UDF partition reference {partition_ref}"))?;
        let part = self
            .partitions
            .get(&number)
            .ok_or_else(|| format!("missing UDF partition descriptor {number}"))?;
        if block >= part.length_sectors {
            return Err(format!(
                "UDF block {block} exceeds partition {number} length {}",
                part.length_sectors
            ));
        }
        part.start_sector.checked_add(block).ok_or_else(|| "UDF block address overflow".into())
    }

    /// Lists all non-deleted, non-parent entries in the directory at `path` (`"/"` for root).
    ///
    /// # Errors
    ///
    /// Returns an error if `path` does not exist, is not a directory, or a descriptor is corrupt.
    pub fn list_dir(&self, disc: &mut Disc, path: &str) -> Result<Vec<Entry>, String> {
        let (block, partition_ref) = self.resolve_dir_icb(disc, path, false)?;
        self.read_dir_entries(disc, block, partition_ref)
    }

    /// Looks up a file or directory by exact path (leading `/` optional).
    ///
    /// # Errors
    ///
    /// Returns an error if a UDF descriptor is malformed or an I/O error occurs.
    pub fn find(&self, disc: &mut Disc, path: &str) -> Result<Option<Entry>, String> {
        self.find_with_case(disc, path, false)
    }

    /// Looks up a file or directory by path, comparing path components ASCII case-insensitively.
    ///
    /// # Errors
    ///
    /// Returns an error if a UDF descriptor is malformed or an I/O error occurs.
    pub fn find_ignore_ascii_case(
        &self,
        disc: &mut Disc,
        path: &str,
    ) -> Result<Option<Entry>, String> {
        self.find_with_case(disc, path, true)
    }

    /// Reads the entire contents of a file entry into memory.
    ///
    /// # Errors
    ///
    /// Returns an error if `entry` is a directory, its descriptors are invalid, or reading fails.
    pub fn read_file(&self, disc: &mut Disc, entry: &Entry) -> Result<Vec<u8>, String> {
        if entry.kind != EntryKind::File {
            return Err(format!("{} is not a regular file", entry.name));
        }
        let fe = self.read_file_entry(disc, entry.icb_block, entry.icb_partition)?;
        self.read_entry_data(disc, &fe)
    }

    /// Looks up `path` (case-sensitive) and reads its file contents.
    ///
    /// # Errors
    ///
    /// Returns an error if the path is missing, is not a file, or reading fails.
    pub fn read_path(&self, disc: &mut Disc, path: &str) -> Result<Vec<u8>, String> {
        let entry = self.find(disc, path)?.ok_or_else(|| format!("UDF path not found: {path}"))?;
        self.read_file(disc, &entry)
    }

    fn resolve_dir_icb(
        &self,
        disc: &mut Disc,
        path: &str,
        ignore_case: bool,
    ) -> Result<(u32, u16), String> {
        let components: Vec<&str> =
            path.split('/').filter(|c| !c.is_empty() && *c != ".").collect();
        if components.is_empty() {
            return Ok((self.root_icb.block, self.root_icb.partition_ref));
        }
        let Some(entry) = self.find_with_case(disc, path, ignore_case)? else {
            return Err(format!("UDF directory not found: {path}"));
        };
        if entry.kind != EntryKind::Directory {
            return Err(format!("UDF path is not a directory: {path}"));
        }
        Ok((entry.icb_block, entry.icb_partition))
    }

    fn find_with_case(
        &self,
        disc: &mut Disc,
        path: &str,
        ignore_case: bool,
    ) -> Result<Option<Entry>, String> {
        let components: Vec<&str> =
            path.split('/').filter(|c| !c.is_empty() && *c != ".").collect();
        if components.is_empty() {
            let fe =
                self.read_file_entry(disc, self.root_icb.block, self.root_icb.partition_ref)?;
            return Ok(Some(Entry {
                name: String::new(),
                kind: EntryKind::Directory,
                size: fe.info_length,
                icb_block: self.root_icb.block,
                icb_partition: self.root_icb.partition_ref,
                hidden: false,
            }));
        }

        let mut dir_block = self.root_icb.block;
        let mut dir_part = self.root_icb.partition_ref;
        let mut current: Option<Entry> = None;

        for (idx, component) in components.iter().enumerate() {
            let entries = self.read_dir_entries(disc, dir_block, dir_part)?;
            let found = entries.into_iter().find(|e| {
                if ignore_case {
                    e.name.eq_ignore_ascii_case(component)
                } else {
                    e.name == *component
                }
            });
            let Some(entry) = found else {
                return Ok(None);
            };
            if idx + 1 < components.len() {
                if entry.kind != EntryKind::Directory {
                    return Ok(None);
                }
                dir_block = entry.icb_block;
                dir_part = entry.icb_partition;
            }
            current = Some(entry);
        }
        Ok(current)
    }

    fn read_dir_entries(
        &self,
        disc: &mut Disc,
        dir_block: u32,
        dir_part: u16,
    ) -> Result<Vec<Entry>, String> {
        let fe = self.read_file_entry(disc, dir_block, dir_part)?;
        if fe.file_type != 4 {
            return Err(format!("expected UDF directory ICB (type 4), got {}", fe.file_type));
        }
        if fe.info_length > MAX_DIR_BYTES as u64 {
            return Err("UDF directory exceeds maximum supported size".into());
        }
        let raw = self.read_entry_data(disc, &fe)?;
        let mut entries = Vec::new();
        let mut pos = 0usize;

        while pos < raw.len() {
            if raw.len() - pos < 38 {
                return Err("truncated UDF file identifier descriptor".into());
            }
            let fid_slice = &raw[pos..];
            // Check descriptor tag checksum and ID (tag 257, ECMA-167 4/14.4).
            // Tag location is the logical block where this FID begins; skip exact location check
            // here because FIDs span logical block boundaries within a directory stream.
            let tag = DescriptorTag::parse(fid_slice, None)?;
            if tag.id != TAG_FILE_IDENTIFIER {
                return Err(format!("expected UDF file identifier (257), got tag {}", tag.id));
            }
            let characteristics = fid_slice[18];
            let l_fi = usize::from(fid_slice[19]);
            let icb = LongAd::parse(&fid_slice[20..36]);
            let l_iu = usize::from(u16::from_le_bytes([fid_slice[36], fid_slice[37]]));
            let name_start = 38 + l_iu;
            let name_end = name_start + l_fi;
            // ECMA-167 4/14.4.9: padded to a multiple of 4 bytes: 4 * floor((38 + L_IU + L_FI + 3) / 4).
            let fid_len = (name_end + 3) & !3;
            if pos + fid_len > raw.len() {
                return Err("UDF file identifier descriptor runs past directory end".into());
            }
            pos += fid_len;

            let is_hidden = (characteristics & 0x01) != 0;
            let is_dir = (characteristics & 0x02) != 0;
            let is_deleted = (characteristics & 0x04) != 0;
            let is_parent = (characteristics & 0x08) != 0;
            if is_deleted || is_parent {
                continue;
            }

            let name = decode_cs0(&fid_slice[name_start..name_end])?;
            let child_fe = self.read_file_entry(disc, icb.block, icb.partition_ref)?;
            let kind = if is_dir || child_fe.file_type == 4 {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            entries.push(Entry {
                name,
                kind,
                size: child_fe.info_length,
                icb_block: icb.block,
                icb_partition: icb.partition_ref,
                hidden: is_hidden,
            });
        }
        Ok(entries)
    }

    fn read_file_entry(
        &self,
        disc: &mut Disc,
        block: u32,
        partition_ref: u16,
    ) -> Result<ParsedFileEntry, String> {
        let lba = self.resolve_block(partition_ref, block)?;
        let mut buf = [0u8; DVD_SECTOR];
        disc.read_user_sector(lba, &mut buf)
            .map_err(|e| format!("cannot read UDF file entry: {e}"))?;
        let tag = DescriptorTag::parse(&buf, Some(block))?;

        // ICB Tag starts at BP 16 (20 bytes, ECMA-167 4/14.6):
        // RBP 11 (BP 27) = File Type; RBP 18..20 (BP 34..36) = Flags (bits 0..3 = AD type).
        let file_type = buf[27];
        let icb_flags = u16::from_le_bytes([buf[34], buf[35]]);
        let ad_type = (icb_flags & 0x0007) as u8;

        let (info_length, l_ea, l_ad, ea_base) = match tag.id {
            TAG_FILE_ENTRY => {
                // ECMA-167 4/14.9: Info Length at BP 56..64, L_EA at 168..172, L_AD at 172..176,
                // Extended Attributes at BP 176.
                let info_len = u64::from_le_bytes(buf[56..64].try_into().expect("8 bytes"));
                let l_ea = u32::from_le_bytes(buf[168..172].try_into().expect("4 bytes")) as usize;
                let l_ad = u32::from_le_bytes(buf[172..176].try_into().expect("4 bytes")) as usize;
                (info_len, l_ea, l_ad, 176usize)
            }
            TAG_EXTENDED_FILE_ENTRY => {
                // ECMA-167 4/14.17: Info Length at BP 56..64, L_EA at 208..212, L_AD at 212..216,
                // Extended Attributes at BP 216.
                let info_len = u64::from_le_bytes(buf[56..64].try_into().expect("8 bytes"));
                let l_ea = u32::from_le_bytes(buf[208..212].try_into().expect("4 bytes")) as usize;
                let l_ad = u32::from_le_bytes(buf[212..216].try_into().expect("4 bytes")) as usize;
                (info_len, l_ea, l_ad, 216usize)
            }
            other => {
                return Err(format!("expected UDF file entry (261 or 266), got tag {other}"));
            }
        };

        let ad_start = ea_base.checked_add(l_ea).ok_or("UDF extended attributes overflow")?;
        let ad_end = ad_start.checked_add(l_ad).ok_or("UDF allocation descriptors overflow")?;
        if ad_end > buf.len() {
            return Err("UDF allocation descriptors run past file entry block".into());
        }
        let ad_bytes = &buf[ad_start..ad_end];

        if ad_type == 3 {
            // Immediate / inline data stored directly in the Allocation Descriptors area
            // (ECMA-167 4/14.6.8).
            return Ok(ParsedFileEntry {
                file_type,
                ad_type,
                info_length,
                inline_data: ad_bytes.to_vec(),
                extents: Vec::new(),
            });
        }

        let mut extents = Vec::new();
        self.collect_alloc_descriptors(disc, ad_type, partition_ref, ad_bytes, &mut extents, 0)?;

        Ok(ParsedFileEntry { file_type, ad_type, info_length, inline_data: Vec::new(), extents })
    }

    fn collect_alloc_descriptors(
        &self,
        disc: &mut Disc,
        ad_type: u8,
        default_partition: u16,
        bytes: &[u8],
        out: &mut Vec<AllocExtent>,
        depth: usize,
    ) -> Result<(), String> {
        if depth > MAX_ALLOC_CHAINS {
            return Err("UDF allocation descriptor chain too deep".into());
        }
        let entry_len = match ad_type {
            0 => 8usize,  // short_ad (ECMA-167 4/14.14.1)
            1 => 16usize, // long_ad (ECMA-167 4/14.14.2)
            2 => 20usize, // ext_ad (ECMA-167 4/14.14.3)
            other => return Err(format!("unsupported UDF allocation descriptor type {other}")),
        };
        let mut offset = 0usize;
        while offset + entry_len <= bytes.len() {
            let chunk = &bytes[offset..offset + entry_len];
            offset += entry_len;
            let (raw_len, block, part_ref) = match ad_type {
                0 => {
                    let raw_len = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    let block = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                    (raw_len, block, default_partition)
                }
                1 => {
                    let ad = LongAd::parse(chunk);
                    (ad.raw_length, ad.block, ad.partition_ref)
                }
                2 => {
                    // ext_ad: RBP 0..4 Extent Length, RBP 12..18 Extent Location (lb_addr).
                    let raw_len = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    let block = u32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]);
                    let part = u16::from_le_bytes([chunk[16], chunk[17]]);
                    (raw_len, block, part)
                }
                _ => unreachable!(),
            };
            let length = raw_len & 0x3FFF_FFFF;
            let extent_type = (raw_len >> 30) as u8;
            if length == 0 {
                break;
            }
            if extent_type == 3 {
                // Next extent of allocation descriptors (Allocation Extent Descriptor, tag 258,
                // ECMA-167 4/14.5: Tag 0..16, Prev Loc 16..20, Length of ADs 20..24, ADs at 24..).
                let lba = self.resolve_block(part_ref, block)?;
                let mut aed = [0u8; DVD_SECTOR];
                disc.read_user_sector(lba, &mut aed)
                    .map_err(|e| format!("cannot read UDF allocation extent descriptor: {e}"))?;
                let tag = DescriptorTag::parse(&aed, Some(block))?;
                if tag.id != TAG_ALLOCATION_EXTENT {
                    return Err(format!(
                        "expected UDF allocation extent descriptor (258), got tag {}",
                        tag.id
                    ));
                }
                let next_len = u32::from_le_bytes([aed[20], aed[21], aed[22], aed[23]]) as usize;
                let next_end = 24usize.checked_add(next_len).ok_or("UDF AED length overflow")?;
                if next_end > aed.len() {
                    return Err("UDF allocation extent runs past block".into());
                }
                self.collect_alloc_descriptors(
                    disc,
                    ad_type,
                    part_ref,
                    &aed[24..next_end],
                    out,
                    depth + 1,
                )?;
                break;
            }
            out.push(AllocExtent { extent_type, length, block, partition_ref: part_ref });
        }
        Ok(())
    }

    fn read_entry_data(&self, disc: &mut Disc, fe: &ParsedFileEntry) -> Result<Vec<u8>, String> {
        let target_len =
            usize::try_from(fe.info_length).map_err(|_| "UDF file size exceeds platform limit")?;
        if fe.ad_type == 3 {
            if fe.info_length > fe.inline_data.len() as u64 {
                return Err("UDF inline file size exceeds descriptor data".into());
            }
            return Ok(fe.inline_data[..target_len].to_vec());
        }

        let extent_total =
            fe.extents.iter().fold(0u64, |acc, e| acc.saturating_add(u64::from(e.length)));
        let max_disc_bytes = u64::from(disc.sectors()).saturating_mul(DVD_SECTOR as u64);
        if fe.info_length > extent_total || fe.info_length > max_disc_bytes {
            return Err("UDF file size exceeds allocated extents or disc size".into());
        }

        let mut out = Vec::new();
        out.try_reserve_exact(target_len)
            .map_err(|_| "UDF file size exceeds available memory".to_string())?;
        let mut sector_buf = [0u8; DVD_SECTOR];

        for extent in &fe.extents {
            if out.len() >= target_len {
                break;
            }
            let remaining_file = target_len - out.len();
            let extent_bytes = (extent.length as usize).min(remaining_file);
            if extent.extent_type == 1 || extent.extent_type == 2 {
                // Allocated-not-recorded or sparse extent: reads as zeros (ECMA-167 4/14.14.1.1).
                out.resize(out.len() + extent_bytes, 0);
                continue;
            }
            let mut copied = 0usize;
            let mut block_offset = 0u32;
            while copied < extent_bytes {
                let lba = self.resolve_block(
                    extent.partition_ref,
                    extent.block.checked_add(block_offset).ok_or("UDF extent block overflow")?,
                )?;
                disc.read_user_sector(lba, &mut sector_buf)
                    .map_err(|e| format!("cannot read UDF file data at sector {lba}: {e}"))?;
                let take = (extent_bytes - copied).min(DVD_SECTOR);
                out.extend_from_slice(&sector_buf[..take]);
                copied += take;
                block_offset += 1;
            }
        }
        out.resize(target_len, 0);
        Ok(out)
    }
}

/// Locates the Anchor Volume Descriptor Pointer (ECMA-167 3/8.4.2.1 / OSTA UDF 2.2.3):
/// sector 256, else last sector `N - 1`, else `N - 257`.
fn find_avdp(disc: &mut Disc) -> Result<(ExtentAd, ExtentAd), String> {
    let total = disc.sectors();
    let mut candidates = Vec::with_capacity(3);
    if total > AVDP_SECTOR {
        candidates.push(AVDP_SECTOR);
    }
    if total > 0 {
        candidates.push(total - 1);
    }
    if total > AVDP_SECTOR + 1 {
        candidates.push(total - 1 - AVDP_SECTOR);
    }

    let mut buf = [0u8; DVD_SECTOR];
    for lba in candidates {
        if disc.read_user_sector(lba, &mut buf).is_err() {
            continue;
        }
        if let Ok(tag) = DescriptorTag::parse(&buf, Some(lba))
            && tag.id == TAG_ANCHOR_VOLUME_DESCRIPTOR_POINTER
        {
            // ECMA-167 3/10.2: Main VDS Extent at BP 16..24, Reserve VDS Extent at BP 24..32.
            let main = ExtentAd::parse(&buf[16..24]);
            let reserve = ExtentAd::parse(&buf[24..32]);
            return Ok((main, reserve));
        }
    }
    Err("no valid UDF Anchor Volume Descriptor Pointer found".into())
}

struct ParsedVds {
    logical_volume_id: String,
    block_size: u32,
    partitions: BTreeMap<u16, Partition>,
    partition_maps: Vec<u16>,
    fsd_loc: LongAd,
}

/// Walks a Volume Descriptor Sequence (ECMA-167 3/8.4.3).
fn parse_vds(disc: &mut Disc, initial: ExtentAd) -> Result<ParsedVds, String> {
    let mut partitions: BTreeMap<u16, Partition> = BTreeMap::new();
    let mut lvd: Option<(String, u32, Vec<u16>, LongAd)> = None;
    let mut current = initial;
    let mut visited_sectors = 0u32;
    let mut buf = [0u8; DVD_SECTOR];

    'outer: while current.length >= DVD_SECTOR as u32 {
        let count = current.length / DVD_SECTOR as u32;
        for i in 0..count {
            if visited_sectors >= MAX_VDS_SECTORS {
                return Err("UDF volume descriptor sequence exceeds limit".into());
            }
            visited_sectors += 1;
            let lba = current.location.checked_add(i).ok_or("UDF VDS sector overflow")?;
            disc.read_user_sector(lba, &mut buf)
                .map_err(|e| format!("cannot read UDF volume descriptor at sector {lba}: {e}"))?;
            let Ok(tag) = DescriptorTag::parse(&buf, Some(lba)) else {
                break 'outer;
            };
            match tag.id {
                TAG_TERMINATING => break 'outer,
                TAG_VOLUME_DESCRIPTOR_POINTER => {
                    // ECMA-167 3/10.3: Next VDS Extent at BP 20..28.
                    current = ExtentAd::parse(&buf[20..28]);
                    continue 'outer;
                }
                TAG_PARTITION => {
                    // ECMA-167 3/10.5: Partition Number at BP 22..24, Start at 188..192,
                    // Length at 192..196.
                    let number = u16::from_le_bytes([buf[22], buf[23]]);
                    let start_sector = u32::from_le_bytes([buf[188], buf[189], buf[190], buf[191]]);
                    let length_sectors =
                        u32::from_le_bytes([buf[192], buf[193], buf[194], buf[195]]);
                    partitions.insert(number, Partition { start_sector, length_sectors });
                }
                TAG_LOGICAL_VOLUME => {
                    // ECMA-167 3/10.6:
                    // BP 84..212: Logical Volume Identifier (128-byte dstring)
                    // BP 212..216: Logical Block Size
                    // BP 248..264: Logical Volume Contents Use (FSD long_ad)
                    // BP 264..268: Map Table Length (MT_L)
                    // BP 268..272: Number of Partition Maps (N_PM)
                    // BP 440..440+MT_L: Partition Maps
                    let id = decode_dstring(&buf[84..212])?;
                    let block_size = u32::from_le_bytes([buf[212], buf[213], buf[214], buf[215]]);
                    if block_size != DVD_SECTOR as u32 {
                        return Err(format!(
                            "unsupported UDF logical block size {block_size} (expected {DVD_SECTOR})"
                        ));
                    }
                    let fsd_loc = LongAd::parse(&buf[248..264]);
                    let mt_len =
                        u32::from_le_bytes([buf[264], buf[265], buf[266], buf[267]]) as usize;
                    let n_pm =
                        u32::from_le_bytes([buf[268], buf[269], buf[270], buf[271]]) as usize;
                    if 440usize.saturating_add(mt_len) > buf.len() {
                        return Err("UDF partition map table runs past descriptor".into());
                    }
                    let maps = parse_partition_maps(&buf[440..440 + mt_len], n_pm)?;
                    lvd = Some((id, block_size, maps, fsd_loc));
                }
                _ => {}
            }
        }
        break;
    }

    let (logical_volume_id, block_size, partition_maps, fsd_loc) =
        lvd.ok_or("UDF volume descriptor sequence is missing a Logical Volume Descriptor")?;
    if partitions.is_empty() {
        return Err("UDF volume descriptor sequence is missing a Partition Descriptor".into());
    }
    Ok(ParsedVds { logical_volume_id, block_size, partitions, partition_maps, fsd_loc })
}

/// Parses Type 1 Partition Maps (ECMA-167 3/10.7.2: 6 bytes, type = 1, length = 6,
/// volume sequence number at 2..4, partition number at 4..6).
fn parse_partition_maps(table: &[u8], expected_count: usize) -> Result<Vec<u16>, String> {
    if expected_count > table.len() / 2 {
        return Err("UDF partition map count exceeds map table length".into());
    }
    let mut maps = Vec::with_capacity(expected_count);
    let mut pos = 0usize;
    while maps.len() < expected_count && pos + 2 <= table.len() {
        let map_type = table[pos];
        let map_len = usize::from(table[pos + 1]);
        if map_len < 2 || pos + map_len > table.len() {
            return Err("truncated UDF partition map".into());
        }
        match map_type {
            1 => {
                if map_len < 6 {
                    return Err("short Type 1 UDF partition map".into());
                }
                let partition_number = u16::from_le_bytes([table[pos + 4], table[pos + 5]]);
                maps.push(partition_number);
            }
            2 => {
                // Type 2 Partition Map (ECMA-167 3/10.7.3): 64-byte OSTA UDF map with EntityID
                // identifier at offset 5..28 and partition number at offset 38..40. Only Sparable
                // maps resolve directly; UDF 2.50 Metadata/Virtual indirection is not implemented.
                if map_len < 40 {
                    return Err("short Type 2 UDF partition map".into());
                }
                if &table[pos + 5..pos + 28] != b"*UDF Sparable Partition" {
                    return Err("unsupported Type 2 UDF partition map (Virtual/Metadata)".into());
                }
                let partition_number = u16::from_le_bytes([table[pos + 38], table[pos + 39]]);
                maps.push(partition_number);
            }
            other => {
                return Err(format!("unsupported UDF partition map type {other}"));
            }
        }
        pos += map_len;
    }
    if maps.len() != expected_count {
        return Err("UDF partition map count mismatch".into());
    }
    Ok(maps)
}
