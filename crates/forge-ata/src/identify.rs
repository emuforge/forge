//! The 256 words that IDENTIFY DEVICE sends (ATA/ATAPI-4), for a drive that does
//! not keep its own: an ATA-4 hard disk with LBA, multiple mode, PIO modes 0 to 4 and multiword
//! DMA modes 0 to 2. Text fields hold two characters a word, the first in the high byte.

/// Words of IDENTIFY DEVICE data.
pub const IDENTIFY_WORDS: usize = 256;

/// The most sectors a READ/WRITE MULTIPLE block may have (word 47).
pub const MAX_MULTIPLE: u8 = 16;

/// Puts `text`, padded with spaces, into `words`, two characters a word with the first in the
/// high byte, as IDENTIFY DEVICE's serial number (words 10 to 19), firmware revision (23 to 26)
/// and model (27 to 46) hold them. For a board that sets the words its games check
/// ([`crate::AtaDrive::set_identify`]).
pub fn put_text(words: &mut [u16], text: &str) {
    let mut bytes = text.bytes().chain(std::iter::repeat(b' '));
    for word in words {
        let high = bytes.next().unwrap_or(b' ');
        let low = bytes.next().unwrap_or(b' ');
        *word = u16::from_be_bytes([high, low]);
    }
}

/// The words for a drive of this native geometry and size.
pub(crate) fn words((cylinders, heads, sectors): (u32, u32, u32), total: u64) -> [u16; 256] {
    let mut w = [0u16; IDENTIFY_WORDS];
    // General configuration: a fixed, not removable device (bit 6).
    w[0] = 0x0040;
    w[1] = cylinders.min(16_383) as u16;
    w[3] = heads.min(16) as u16;
    w[4] = (sectors * 512).min(0xFFFF) as u16;
    w[5] = 512;
    w[6] = sectors.min(255) as u16;
    put_text(&mut w[10..20], "FORGE00000000000001");
    // Buffer type 3 (dual ported, read cache), 64 KiB, 4 ECC bytes for READ/WRITE LONG.
    w[20] = 3;
    w[21] = 128;
    w[22] = 4;
    put_text(&mut w[23..27], "1.0");
    put_text(&mut w[27..47], "FORGE ATA HARD DISK");
    w[47] = 0x8000 | u16::from(MAX_MULTIPLE);
    // Capabilities: DMA (bit 8), LBA (bit 9), IORDY may be disabled (10) and is supported (11).
    w[49] = 0x0F00;
    // PIO and DMA data transfer cycle timing modes (obsolete since ATA-3): mode 2.
    w[51] = 0x0200;
    w[52] = 0x0200;
    // Words 54 to 58, 64 to 70 and 88 are valid.
    w[53] = 0x0007;
    let lba = total.min(0x0FFF_FFFF) as u32;
    w[60] = lba as u16;
    w[61] = (lba >> 16) as u16;
    // Multiword DMA modes 0 to 2 supported; advanced PIO modes 3 and 4.
    w[63] = 0x0007;
    w[64] = 0x0003;
    w[65] = 120;
    w[66] = 120;
    w[67] = 240;
    w[68] = 120;
    // Major version: ATA-1 to ATA/ATAPI-4. Command sets: bit 14 of 83, 84 and 87 shall be 1.
    w[80] = 0x001E;
    w[83] = 0x4000;
    w[84] = 0x4000;
    w[87] = 0x4000;
    // Ultra DMA modes 0 to 2 supported.
    w[88] = 0x0007;
    w
}

/// The words that commands change: the current geometry (54 to 58), the multiple setting (59)
/// and the transfer mode SET FEATURES chose (63 and 88).
pub(crate) fn with_current(
    mut w: [u16; IDENTIFY_WORDS],
    (cylinders, heads, sectors): (u32, u32, u32),
    multiple: u8,
    transfer_mode: u8,
) -> [u16; IDENTIFY_WORDS] {
    w[54] = cylinders as u16;
    w[55] = heads as u16;
    w[56] = sectors as u16;
    let capacity = cylinders * heads * sectors;
    w[57] = capacity as u16;
    w[58] = (capacity >> 16) as u16;
    w[59] = if multiple == 0 { 0 } else { 0x0100 | u16::from(multiple) };
    w[63] &= 0x00FF;
    w[88] &= 0x00FF;
    let mode = transfer_mode & 0x07;
    match transfer_mode & 0xF8 {
        0x20 => w[63] |= 0x0100 << mode,
        0x40 => w[88] |= 0x0100 << mode,
        _ => {}
    }
    w
}
