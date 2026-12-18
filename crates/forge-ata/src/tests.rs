use super::*;

/// A disk of 4 cylinders, 2 heads and 8 sectors a track: each sector's first word is its number.
fn image() -> MemoryImage {
    let bytes = (0..64u32)
        .flat_map(|n| {
            let mut sector = [n as u8 ^ 0x5A; SECTOR];
            sector[..4].copy_from_slice(&n.to_le_bytes());
            sector
        })
        .collect();
    MemoryImage::new(bytes, 4, 2, 8)
}

fn drive() -> AtaDrive {
    AtaDrive::new(Some(Box::new(image())), 0)
}

fn lba(drive: &mut AtaDrive, lba: u32, count: u8) {
    drive.write(reg::SECTOR_COUNT, count);
    drive.write(reg::SECTOR_NUMBER, lba as u8);
    drive.write(reg::CYLINDER_LOW, (lba >> 8) as u8);
    drive.write(reg::CYLINDER_HIGH, (lba >> 16) as u8);
    drive.write(reg::DEVICE_HEAD, 0xE0 | ((lba >> 24) as u8 & 0x0F));
}

fn read_block(drive: &mut AtaDrive, words: usize) -> Vec<u8> {
    (0..words).flat_map(|_| drive.read_data().to_le_bytes()).collect()
}

#[test]
fn a_drive_powers_on_ready_with_its_signature() {
    let mut drive = drive();
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC);
    assert_eq!(drive.read(reg::ERROR_FEATURES), 0x01);
    assert_eq!(drive.read(reg::SECTOR_COUNT), 1);
    assert_eq!(drive.read(reg::SECTOR_NUMBER), 1);
    assert!(!drive.irq());
}

#[test]
fn identify_device_sends_the_geometry_size_and_model_and_interrupts() {
    let mut drive = drive();
    drive.write(reg::DEVICE_HEAD, 0xA0);
    drive.write(reg::STATUS_COMMAND, 0xEC);
    assert!(drive.irq());
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC | status::DRQ);
    assert!(!drive.irq(), "reading Status clears the interrupt");
    let words: Vec<u16> = (0..256).map(|_| drive.read_data()).collect();
    assert_eq!((words[1], words[3], words[6]), (4, 2, 8));
    assert_eq!((words[54], words[55], words[56]), (4, 2, 8));
    assert_eq!(u32::from(words[60]) | u32::from(words[61]) << 16, 64);
    assert_eq!(words[49] & 0x0300, 0x0300, "LBA and DMA");
    let model: Vec<u8> = words[27..47].iter().flat_map(|w| w.to_be_bytes()).collect();
    assert!(model.starts_with(b"FORGE ATA HARD DISK "));
    assert_eq!(drive.read_alt_status(), status::DRDY | status::DSC);
    assert!(!drive.irq(), "no interrupt after the last word of a PIO read");
}

#[test]
fn read_sectors_by_lba_sends_each_sector_in_turn_with_an_interrupt_for_each() {
    let mut drive = drive();
    lba(&mut drive, 10, 3);
    drive.write(reg::STATUS_COMMAND, 0x20);
    for n in 10..13u32 {
        assert!(drive.irq());
        assert_eq!(drive.read(reg::STATUS_COMMAND) & status::DRQ, status::DRQ);
        let sector = read_block(&mut drive, 256);
        assert_eq!(&sector[..4], &n.to_le_bytes());
        assert_eq!(sector[511], n as u8 ^ 0x5A);
    }
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC);
    assert!(!drive.irq());
    // The address registers hold the last sector read, and no sectors are left.
    assert_eq!(drive.read(reg::SECTOR_NUMBER), 12);
    assert_eq!(drive.read(reg::SECTOR_COUNT), 0);
}

#[test]
fn a_32_bit_host_reads_two_words_at_a_time() {
    let mut drive = drive();
    lba(&mut drive, 5, 1);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert_eq!(drive.read_data_u32(), 5);
    assert_eq!(drive.read_data_u32(), u32::from_le_bytes([0x5F; 4]));
}

#[test]
fn chs_addresses_use_the_geometry_that_initialize_device_parameters_set() {
    let mut drive = drive();
    // Native: 2 heads, 8 sectors. Cylinder 1, head 1, sector 3 is (1 * 2 + 1) * 8 + 2 = 26.
    drive.write(reg::SECTOR_COUNT, 1);
    drive.write(reg::SECTOR_NUMBER, 3);
    drive.write(reg::CYLINDER_LOW, 1);
    drive.write(reg::CYLINDER_HIGH, 0);
    drive.write(reg::DEVICE_HEAD, 0xA1);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert_eq!(&read_block(&mut drive, 256)[..4], &26u32.to_le_bytes());
    // One head and four sectors a track: cylinder 1, head 0, sector 3 is 4 + 2 = 6.
    drive.write(reg::SECTOR_COUNT, 4);
    drive.write(reg::DEVICE_HEAD, 0xA0);
    drive.write(reg::STATUS_COMMAND, 0x91);
    assert!(drive.irq());
    assert_eq!(drive.identify()[55..57], [1, 4]);
    drive.write(reg::SECTOR_COUNT, 1);
    drive.write(reg::SECTOR_NUMBER, 3);
    drive.write(reg::CYLINDER_LOW, 1);
    drive.write(reg::DEVICE_HEAD, 0xA0);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert_eq!(&read_block(&mut drive, 256)[..4], &6u32.to_le_bytes());
    // Sector 5 is not on a track of four.
    drive.write(reg::SECTOR_NUMBER, 5);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert_eq!(drive.read(reg::STATUS_COMMAND) & status::ERR, status::ERR);
    assert_eq!(drive.read(reg::ERROR_FEATURES), error::IDNF);
}

#[test]
fn read_multiple_needs_set_multiple_mode_and_then_moves_blocks_of_that_many() {
    let mut drive = drive();
    lba(&mut drive, 0, 6);
    drive.write(reg::STATUS_COMMAND, 0xC4);
    assert_eq!(drive.read(reg::ERROR_FEATURES), error::ABRT);
    drive.write(reg::SECTOR_COUNT, 3);
    drive.write(reg::STATUS_COMMAND, 0xC6);
    assert_eq!(drive.read(reg::ERROR_FEATURES), error::ABRT, "3 is not a power of two");
    drive.write(reg::SECTOR_COUNT, 4);
    drive.write(reg::STATUS_COMMAND, 0xC6);
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC);
    assert_eq!(drive.identify()[59], 0x0104);
    lba(&mut drive, 0, 6);
    drive.write(reg::STATUS_COMMAND, 0xC4);
    assert!(drive.irq());
    drive.read(reg::STATUS_COMMAND);
    let first = read_block(&mut drive, 4 * 256);
    assert_eq!(&first[3 * SECTOR..3 * SECTOR + 4], &3u32.to_le_bytes());
    assert!(drive.irq(), "the second block interrupts");
    let second = read_block(&mut drive, 2 * 256);
    assert_eq!(&second[SECTOR..SECTOR + 4], &5u32.to_le_bytes());
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC);
}

#[test]
fn what_the_game_writes_is_read_back_and_the_image_is_never_changed() {
    let mut drive = drive();
    lba(&mut drive, 7, 2);
    drive.write(reg::STATUS_COMMAND, 0x30);
    assert!(!drive.irq(), "the first block of a write does not interrupt");
    assert_eq!(drive.read_alt_status(), status::DRDY | status::DSC | status::DRQ);
    for word in 0..512u16 {
        drive.write_data(word);
    }
    assert!(drive.irq());
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC);
    assert_eq!(drive.written().map(|(lba, _)| lba).collect::<Vec<_>>(), [7, 8]);
    lba(&mut drive, 8, 1);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert_eq!(drive.read_data(), 256);
    // Another drive over the same image has what the image had.
    let mut fresh = drive_over(image());
    let mut sector = [0; SECTOR];
    fresh.read_sector(8, &mut sector).unwrap();
    assert_eq!(&sector[..4], &8u32.to_le_bytes());
}

fn drive_over(image: MemoryImage) -> AtaDrive {
    AtaDrive::new(Some(Box::new(image)), 0)
}

#[test]
fn a_sector_past_the_end_fails_with_idnf_and_an_unknown_command_with_abrt() {
    let mut drive = drive();
    lba(&mut drive, 63, 2);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert!(drive.irq());
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC | status::ERR);
    assert_eq!(drive.read(reg::ERROR_FEATURES), error::IDNF);
    assert_eq!(drive.read_data(), 0);
    drive.write(reg::STATUS_COMMAND, 0xA0);
    assert_eq!(drive.read(reg::ERROR_FEATURES), error::ABRT);
    let mut empty = AtaDrive::new(None, 0);
    lba(&mut empty, 0, 1);
    empty.write(reg::STATUS_COMMAND, 0x20);
    assert_eq!(empty.read(reg::ERROR_FEATURES), error::IDNF);
}

#[test]
fn nien_keeps_the_interrupt_off_the_line_and_srst_resets_with_the_signature() {
    let mut drive = drive();
    drive.write_control(control::NIEN);
    lba(&mut drive, 0, 1);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert!(!drive.irq());
    drive.write_control(0);
    assert!(drive.irq());
    drive.write_control(control::SRST);
    assert_eq!(drive.read_alt_status(), status::BSY);
    drive.advance(1_000_000);
    assert_eq!(drive.read_alt_status(), status::BSY, "held in reset while SRST is set");
    drive.write_control(0);
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC);
    assert_eq!(drive.read(reg::SECTOR_COUNT), 1);
    assert_eq!(drive.read(reg::ERROR_FEATURES), 1);
    assert_eq!(drive.read_data(), 0, "the read was ended by the reset");
}

#[test]
fn with_timing_the_drive_is_busy_for_the_command_and_each_sector() {
    let timing = Timing { command: 100, sector: 10, reset: 50 };
    let mut drive = drive_over(image()).with_timing(timing);
    drive.advance(50);
    lba(&mut drive, 0, 2);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert_eq!(drive.read_alt_status(), status::BSY | status::DSC);
    assert_eq!(drive.busy_ticks(), 110);
    drive.write(reg::SECTOR_COUNT, 9);
    drive.advance(109);
    assert!(!drive.irq());
    assert_eq!(drive.busy_ticks(), 1);
    drive.advance(1);
    assert!(drive.irq());
    assert_eq!(drive.read(reg::SECTOR_COUNT), 2, "writes while busy are not taken");
    read_block(&mut drive, 256);
    assert_eq!(drive.busy_ticks(), 10);
    drive.advance(10);
    assert_eq!(&read_block(&mut drive, 256)[..4], &1u32.to_le_bytes());
    assert_eq!(drive.busy_ticks(), 0);
}

#[test]
fn read_dma_moves_every_sector_to_the_dma_engine_and_interrupts_at_the_end() {
    let mut drive = drive();
    lba(&mut drive, 20, 3);
    drive.write(reg::STATUS_COMMAND, 0xC8);
    assert!(drive.dmarq());
    assert!(!drive.irq());
    assert_eq!(drive.read_data(), 0, "the data register does not move DMA data");
    let mut out = vec![0u8; 3 * SECTOR + 2];
    assert_eq!(drive.dma_read_bytes(&mut out), 3 * SECTOR);
    assert_eq!(&out[2 * SECTOR..2 * SECTOR + 4], &22u32.to_le_bytes());
    assert!(!drive.dmarq());
    assert!(drive.irq());
    // WRITE DMA, a word at a time.
    lba(&mut drive, 1, 1);
    drive.write(reg::STATUS_COMMAND, 0xCA);
    for word in 0..256u16 {
        assert!(drive.dmarq());
        drive.dma_write(word ^ 0xAAAA);
    }
    assert!(drive.irq());
    let mut sector = [0; SECTOR];
    drive.read_sector(1, &mut sector).unwrap();
    assert_eq!(sector[..2], 0xAAAAu16.to_le_bytes());
}

#[test]
fn a_drive_that_is_not_selected_reads_as_zero_and_runs_no_command() {
    let mut drive = drive();
    drive.write(reg::DEVICE_HEAD, 0xB0);
    assert_eq!(drive.read(reg::SECTOR_COUNT), 0);
    drive.write(reg::STATUS_COMMAND, 0xEC);
    assert!(!drive.irq());
    drive.write(reg::DEVICE_HEAD, 0xA0);
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC);
    let mut second = AtaDrive::new(Some(Box::new(image())), 1);
    second.write(reg::DEVICE_HEAD, 0xB0);
    second.write(reg::STATUS_COMMAND, 0xEC);
    assert!(second.irq());
}

#[test]
fn set_features_records_the_transfer_mode_and_refuses_what_it_does_not_know() {
    let mut drive = drive();
    drive.write(reg::ERROR_FEATURES, 0x03);
    drive.write(reg::SECTOR_COUNT, 0x22);
    drive.write(reg::STATUS_COMMAND, 0xEF);
    assert!(drive.irq());
    assert_eq!(drive.identify()[63], 0x0407);
    drive.write(reg::ERROR_FEATURES, 0x77);
    drive.write(reg::STATUS_COMMAND, 0xEF);
    assert_eq!(drive.read(reg::ERROR_FEATURES), error::ABRT);
}

#[test]
fn write_buffer_is_read_back_by_read_buffer() {
    let mut drive = drive();
    drive.write(reg::STATUS_COMMAND, 0xE8);
    for word in 0..256u16 {
        drive.write_data(word);
    }
    assert!(drive.irq());
    drive.write(reg::STATUS_COMMAND, 0xE4);
    let back: Vec<u16> = (0..256).map(|_| drive.read_data()).collect();
    assert_eq!(back[255], 255);
    assert_eq!(drive.written().count(), 0);
}

#[test]
fn a_saved_drive_goes_on_the_same_in_the_middle_of_a_transfer_and_keeps_its_writes() {
    let mut a = drive();
    lba(&mut a, 3, 1);
    a.write(reg::STATUS_COMMAND, 0x30);
    for word in 0..256u16 {
        a.write_data(word.wrapping_mul(7));
    }
    lba(&mut a, 2, 3);
    a.write(reg::STATUS_COMMAND, 0x20);
    read_block(&mut a, 300);
    let mut io = StateIo::save();
    a.state(&mut io);
    let saved = io.into_bytes();

    let mut b = drive();
    let mut io = StateIo::load(saved);
    b.state(&mut io);
    assert!(io.failed().is_none());
    assert_eq!(read_block(&mut a, 468), read_block(&mut b, 468));
    assert_eq!(a.read(reg::STATUS_COMMAND), b.read(reg::STATUS_COMMAND));
    assert_eq!(a.written().count(), 1);
    assert_eq!(b.written().map(|(lba, s)| (lba, s[2])).collect::<Vec<_>>(), [(3, 7)]);
}

#[test]
fn the_saved_layout_of_a_drive_is_stable() {
    let mut drive = drive();
    let mut probe = StateIo::probe();
    drive.state(&mut probe);
    assert_eq!(
        probe.shape(),
        "ATA v1{1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,8,1,4,4,4,blob,8,1,4,}",
        "a new field goes at the end of the section, with a version, and is read with a default"
    );
}

#[test]
fn a_hard_disk_chd_is_read_through_the_drive() {
    use ::chd::metadata::KnownMetadata;
    use ::chd::write::{ChdWriteOptions, ChdWriter};
    use std::io::Cursor;

    let mut bytes: Vec<u8> = (0..48u32).flat_map(|n| [n as u8; SECTOR]).collect();
    let options = ChdWriteOptions::hard_disk().logical_bytes(bytes.len() as u64);
    let hunk = options.sizes().0 as usize;
    bytes.resize(bytes.len().next_multiple_of(hunk), 0);
    let mut writer = ChdWriter::new(Cursor::new(Vec::new()), options).unwrap();
    for hunk in bytes.chunks(hunk) {
        writer.write_hunk(hunk).unwrap();
    }
    writer
        .add_metadata(KnownMetadata::HardDisk, b"CYLS:3,HEADS:2,SECS:8,BPS:512\0".as_slice(), true)
        .unwrap();
    let chd = writer.finish().unwrap().into_inner();
    let disk = forge_disc::HardDisk::from_chd_bytes(chd).unwrap();
    let mut drive = AtaDrive::new(Some(Box::new(disk)), 0);
    assert_eq!(drive.sectors(), 48);
    lba(&mut drive, 40, 2);
    drive.write(reg::STATUS_COMMAND, 0x20);
    let two = read_block(&mut drive, 512);
    assert_eq!((two[0], two[SECTOR]), (40, 41));
    drive.write(reg::STATUS_COMMAND, 0xEC);
    let words: Vec<u16> = (0..256).map(|_| drive.read_data()).collect();
    assert_eq!((words[1], words[3], words[6]), (3, 2, 8));
}

#[test]
fn a_board_sets_the_model_its_boot_code_checks_and_reads_by_its_own_chs_geometry() {
    // 3 cylinders of 13 heads and 47 sectors, as Killer Instinct's drive is laid out (MAME's
    // rare/kinst.cpp gives its IDENTIFY words and its first commands).
    let bytes = (0..3 * 13 * 47u32)
        .flat_map(|n| {
            let mut sector = [0u8; SECTOR];
            sector[..4].copy_from_slice(&n.to_le_bytes());
            sector
        })
        .collect();
    let mut drive = drive_over(MemoryImage::new(bytes, 3, 13, 47));
    let mut words = drive.identify();
    words[10..20].fill(u16::from_be_bytes(*b"00"));
    put_text(&mut words[27..47], "ST9150AG");
    drive.set_identify(words);

    // INITIALIZE DEVICE PARAMETERS: 14 heads (Device/Head 0Dh), 40 sectors a track (28h).
    drive.write(reg::SECTOR_COUNT, 0x28);
    drive.write(reg::DEVICE_HEAD, 0x0D);
    drive.write(reg::STATUS_COMMAND, 0x91);
    assert!(drive.irq());
    assert_eq!(drive.read_alt_status(), status::DRDY | status::DSC);
    assert!(drive.irq(), "Alternate Status leaves the interrupt pending");
    assert_eq!(drive.read(reg::STATUS_COMMAND), status::DRDY | status::DSC);
    assert!(!drive.irq());

    drive.write(reg::STATUS_COMMAND, 0xEC);
    assert!(drive.irq());
    // A 32-bit bus reads the 16-bit data register in its low half.
    let words: Vec<u16> =
        (0..256).map(|_| (u32::from(drive.read_data()) & 0xFFFF) as u16).collect();
    let model: Vec<u8> = words[27..47].iter().flat_map(|w| w.to_be_bytes()).collect();
    assert!(model.starts_with(b"ST9150AG  "));
    assert_eq!(words[10], u16::from_be_bytes(*b"00"));
    assert_eq!((words[55], words[56]), (14, 40), "the current geometry is the one set");

    // Cylinder 1, head 2, sector 5 by 14 heads and 40 sectors: (1 * 14 + 2) * 40 + 4 = 644.
    drive.write(reg::SECTOR_COUNT, 1);
    drive.write(reg::SECTOR_NUMBER, 5);
    drive.write(reg::CYLINDER_LOW, 1);
    drive.write(reg::CYLINDER_HIGH, 0);
    drive.write(reg::DEVICE_HEAD, 0xA2);
    drive.write(reg::STATUS_COMMAND, 0x20);
    assert!(drive.irq());
    assert_eq!(drive.read_data_u32(), 644);
    drive.write_control(control::NIEN);
    assert!(!drive.irq(), "nIEN in Device Control keeps INTRQ off the line");
}
