//! DVD-ROM images (ECMA-267) and ECMA-119 volume-size probing for layer-break detection.
//!
//! A DVD-ROM sector carries 2,048 bytes of main user data inside a 2,064-byte Data Frame
//! (ECMA-267, clause 13.1). Plain `.iso` images store the 2,048-byte main data sectors back to
//! back starting at logical sector 0 (physical sector number `0x030000`, ECMA-267 clause 16.1).

use crate::{Disc, Files, Format, Layout, Place, Source, Subchannel, Track, TrackKind};
use std::io::{self, SeekFrom};

/// User data bytes per DVD sector (ECMA-267, clause 13.1: 2,048 Main Data bytes).
pub const DVD_SECTOR: usize = 2048;

/// Bytes in a DVD Data Frame: 4-byte ID, 2-byte IED, 6-byte CPR_MAI, 2,048-byte Main Data,
/// and 4-byte EDC (ECMA-267, clause 13.1: 12 rows of 172 bytes).
pub const DVD_DATA_FRAME: usize = 2064;

/// First Physical Sector Number of a DVD Data Area (ECMA-267, clause 16.1).
pub const DVD_DATA_START_PSN: u32 = 0x03_0000;

/// Maximum Data Area sectors on a 120 mm single-layer DVD-ROM (4.7 GB, ECMA-267 clause 16).
pub const MAX_DVD_SINGLE_LAYER_SECTORS: u32 = 2_295_104;

/// Maximum Data Area sectors on a 120 mm dual-layer DVD-ROM (8.54 GB, ECMA-267 clause 16).
pub const MAX_DVD_DUAL_LAYER_SECTORS: u32 = 4_173_824;

/// ECMA-119 (ISO 9660) Primary Volume Descriptor sector number (clause 6.2.1).
const ISO9660_PVD_SECTOR: u32 = 16;

/// What kind of optical medium a [`Disc`] holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscKind {
    /// A compact disc (ECMA-130), up to 99 tracks of 2,352-byte sectors.
    Cd,
    /// A Sega GD-ROM (single-density area + high-density area starting at LBA 45,000).
    GdRom,
    /// A single-layer DVD-ROM (ECMA-267), one data track of 2,048-byte sectors.
    DvdSingleLayer,
    /// A dual-layer DVD-ROM (ECMA-267), with layer 1 beginning at `layer1_start`.
    DvdDualLayer {
        /// First logical sector on layer 1 (the layer break).
        layer1_start: u32,
    },
}

impl DiscKind {
    /// Whether this medium is a DVD (single-layer or dual-layer).
    #[must_use]
    pub const fn is_dvd(self) -> bool {
        matches!(self, Self::DvdSingleLayer | Self::DvdDualLayer { .. })
    }

    /// Whether this medium is a Sega GD-ROM.
    #[must_use]
    pub const fn is_gdrom(self) -> bool {
        matches!(self, Self::GdRom)
    }

    /// The first logical sector of layer 1 for a dual-layer DVD, if any.
    #[must_use]
    pub const fn layer_break(self) -> Option<u32> {
        match self {
            Self::DvdDualLayer { layer1_start } => Some(layer1_start),
            Self::Cd | Self::GdRom | Self::DvdSingleLayer => None,
        }
    }
}

/// Parses the Volume Space Size from an ECMA-119 Primary Volume Descriptor sector.
///
/// ECMA-119 clause 8.4: byte 0 is `0x01` (Primary Volume Descriptor), bytes 1..6 are
/// `"CD001"`, byte 6 is `0x01` (version), bytes 80..84 are the little-endian Volume Space
/// Size in logical blocks, and bytes 84..88 are the matching big-endian value.
#[must_use]
pub(crate) fn parse_iso9660_pvd_sectors(sector: &[u8; DVD_SECTOR]) -> Option<u32> {
    if sector[0] != 0x01 || &sector[1..6] != b"CD001" || sector[6] != 0x01 {
        return None;
    }
    let le = u32::from_le_bytes([sector[80], sector[81], sector[82], sector[83]]);
    let be = u32::from_be_bytes([sector[84], sector[85], sector[86], sector[87]]);
    (le != 0 && le == be).then_some(le)
}

/// Detects whether a DVD image of `total_sectors` is single-layer or dual-layer by inspecting
/// its ECMA-119 Primary Volume Descriptor(s) and total sector count.
pub(crate) fn detect_dvd_kind(
    total_sectors: u32,
    mut read_sector: impl FnMut(u32, &mut [u8; DVD_SECTOR]) -> io::Result<()>,
) -> io::Result<DiscKind> {
    let mut buf = [0u8; DVD_SECTOR];
    if total_sectors > ISO9660_PVD_SECTOR {
        read_sector(ISO9660_PVD_SECTOR, &mut buf)?;
        if let Some(layer0_sectors) = parse_iso9660_pvd_sectors(&buf)
            && layer0_sectors > 0
            && layer0_sectors < total_sectors
            && layer0_sectors <= MAX_DVD_SINGLE_LAYER_SECTORS
        {
            // Check whether a second volume (layer 1 PVD) starts right after layer 0, or the
            // total size exceeds a single layer's capacity.
            let second_pvd_lba = layer0_sectors.saturating_add(ISO9660_PVD_SECTOR);
            let has_second_pvd = if second_pvd_lba < total_sectors {
                read_sector(second_pvd_lba, &mut buf)?;
                parse_iso9660_pvd_sectors(&buf).is_some()
            } else {
                false
            };
            if has_second_pvd || total_sectors > MAX_DVD_SINGLE_LAYER_SECTORS {
                return Ok(DiscKind::DvdDualLayer { layer1_start: layer0_sectors });
            }
        }
    }
    if total_sectors > MAX_DVD_SINGLE_LAYER_SECTORS {
        // Without a layer-0 PVD naming the break, split evenly as a deterministic fallback.
        return Ok(DiscKind::DvdDualLayer { layer1_start: total_sectors / 2 });
    }
    Ok(DiscKind::DvdSingleLayer)
}

/// Reads a plain 2,048-byte-per-sector DVD `.iso` image.
pub(crate) fn read_iso(
    mut file: Box<dyn Source>,
    layer1_start: Option<u32>,
) -> Result<Disc, String> {
    let length = file.seek(SeekFrom::End(0)).map_err(|e| format!("the ISO cannot be read: {e}"))?;
    file.seek(SeekFrom::Start(0)).map_err(|e| format!("the ISO cannot be read: {e}"))?;
    if length == 0 {
        return Err("the ISO image is empty".into());
    }
    if !length.is_multiple_of(DVD_SECTOR as u64) {
        return Err("the ISO image is not a whole number of 2,048-byte sectors".into());
    }
    let sectors_u64 = length / DVD_SECTOR as u64;
    if sectors_u64 > u64::from(MAX_DVD_DUAL_LAYER_SECTORS) {
        return Err("it is longer than a dual-layer DVD".into());
    }
    let sectors = sectors_u64 as u32;

    let mut files: Vec<Box<dyn Source>> = vec![file];
    let kind = match layer1_start {
        Some(lb) => {
            if lb == 0 || lb >= sectors || lb > MAX_DVD_SINGLE_LAYER_SECTORS {
                return Err("the layer break is outside the disc".into());
            }
            DiscKind::DvdDualLayer { layer1_start: lb }
        }
        None => detect_dvd_kind(sectors, |lba, buf| {
            files.read(0, u64::from(lba) * DVD_SECTOR as u64, buf)
        })
        .map_err(|e| format!("the ISO cannot be read: {e}"))?,
    };

    let mut layout = Layout::for_kind(kind);
    let place = Place::File {
        file: 0,
        offset: 0,
        stride: DVD_SECTOR as u64,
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
    Ok(layout.disc(Box::new(files)))
}

/// Formats a 2,048-byte DVD user sector into a 2,064-byte ECMA-267 Data Frame.
///
/// Layout (ECMA-267 clause 13.1, using Parallel Track Path PSN addressing):
/// - Byte `0`: Sector Information (`0x20` for layer 0, `0x21` for layer 1: reflectivity bit `0x20`
///   set, Data Area bits `00`, bit 0 = layer number).
/// - Bytes `1..4`: 24-bit big-endian Physical Sector Number (`sector_in_layer + 0x030000`,
///   ECMA-267 clause 16.1 Parallel Track Path).
/// - Bytes `4..12`: IED (2 bytes) and CPR_MAI (6 bytes), zero-filled.
/// - Bytes `12..2060`: 2,048 bytes of Main Data.
/// - Bytes `2060..2064`: EDC (4 bytes), zero-filled.
pub(crate) fn format_data_frame(
    kind: DiscKind,
    sector: u32,
    main_data: &[u8; DVD_SECTOR],
    out: &mut [u8; DVD_DATA_FRAME],
) {
    let (layer, sector_in_layer) = match kind {
        DiscKind::DvdDualLayer { layer1_start } if sector >= layer1_start => {
            (1u8, sector - layer1_start)
        }
        _ => (0u8, sector),
    };
    let psn = DVD_DATA_START_PSN.wrapping_add(sector_in_layer);
    let psn_bytes = psn.to_be_bytes();
    out[0] = 0x20 | layer;
    out[1] = psn_bytes[1];
    out[2] = psn_bytes[2];
    out[3] = psn_bytes[3];
    out[4..12].fill(0);
    out[12..12 + DVD_SECTOR].copy_from_slice(main_data);
    out[12 + DVD_SECTOR..].fill(0);
}
