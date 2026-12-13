use super::*;
use std::io::Cursor;

/// A file of sectors. Each byte says which sector of which file it is in.
fn sectors(file: u8, count: usize, size: usize) -> Vec<u8> {
    (0..count * size).map(|i| file ^ (i / size) as u8 ^ (i % size % 251) as u8).collect()
}

fn cue(sheet: &str, files: &[(&str, Vec<u8>)]) -> Result<Disc, String> {
    Disc::from_cue(sheet, |name| match files.iter().find(|(other, _)| *other == name) {
        Some((_, bytes)) => Ok(Box::new(Cursor::new(bytes.clone())) as Box<dyn Source>),
        None => Err(io::ErrorKind::NotFound.into()),
    })
}

fn read(disc: &mut Disc, sector: u32) -> [u8; SECTOR] {
    let mut bytes = [0xAA; SECTOR];
    disc.read(sector, &mut bytes).unwrap();
    bytes
}

/// Where each track's pause, start and end are.
fn places(disc: &Disc) -> Vec<(u8, u32, u32, u32)> {
    disc.tracks().iter().map(|t| (t.number, t.pause, t.start, t.end)).collect()
}

/// As most images are: a file for each track, with the pause of each in it.
const FILES: &str = r#"CATALOG 0000000000000
FILE "a (Track 1).bin" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
FILE "a (Track 2).bin" BINARY
  TRACK 02 AUDIO
    FLAGS DCP
    INDEX 00 00:00:00
    INDEX 01 00:02:00
    INDEX 02 00:02:10
"#;

#[test]
fn a_cue_sheet_can_have_a_file_for_each_track() {
    let files =
        [("a (Track 1).bin", sectors(1, 10, SECTOR)), ("a (Track 2).bin", sectors(2, 200, SECTOR))];
    let mut disc = cue(FILES, &files).unwrap();
    assert_eq!(places(&disc), [(1, 0, 0, 10), (2, 10, 160, 210)]);
    assert_eq!(disc.sectors(), 210);
    assert_eq!(disc.tracks()[0].kind, TrackKind::Data);
    assert_eq!(disc.tracks()[1].kind, TrackKind::Audio);

    assert_eq!(read(&mut disc, 9)[..], files[0].1[9 * SECTOR..]);
    assert_eq!(read(&mut disc, 10)[..], files[1].1[..SECTOR]);
    assert_eq!(read(&mut disc, 160)[..], files[1].1[150 * SECTOR..151 * SECTOR]);
    assert!(disc.read(210, &mut [0; SECTOR]).is_err());
    assert_eq!(disc.track_at(10).unwrap().number, 2);
    assert_eq!(disc.track_at(210), None);
}

#[test]
fn a_cue_sheet_can_have_one_file_with_sectors_of_two_sizes_and_pauses_in_none() {
    let mut bytes = sectors(1, 5, 2048);
    bytes.extend(sectors(2, 20, SECTOR));
    let sheet = "\u{FEFF}FILE all.bin BINARY\r\nTRACK 1 mode1/2048\r\nINDEX 1 00:00:00\r\n\
        POSTGAP 00:00:02\r\nTRACK 2 AUDIO\r\nPREGAP 00:00:03\r\nINDEX 01 00:00:05\r\n\
        TRACK 3 AUDIO\r\nINDEX 00 00:00:09\r\nINDEX 01 00:00:11\r\n";
    let mut disc = cue(sheet, &[("all.bin", bytes.clone())]).unwrap();
    assert_eq!(places(&disc), [(1, 0, 0, 7), (2, 7, 10, 14), (3, 14, 16, 30)]);

    let data = read(&mut disc, 4);
    assert_eq!(data[..16], [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 2, 4, 1]);
    assert_eq!(data[16..2064], bytes[4 * 2048..5 * 2048]);
    for silent in 5..10 {
        assert_eq!(read(&mut disc, silent), [0; SECTOR]);
    }
    let audio = |n: usize| &bytes[5 * 2048 + n * SECTOR..][..SECTOR];
    assert_eq!(&read(&mut disc, 10)[..], audio(0));
    assert_eq!(&read(&mut disc, 14)[..], audio(4));
    assert_eq!(&read(&mut disc, 29)[..], audio(19));
}

#[test]
fn a_cue_sheet_cannot_name_a_file_in_another_place() {
    for name in ["/etc/a.bin", "../../a.bin", "C:\\discs\\a.bin"] {
        let sheet = format!("FILE \"{name}\" BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00");
        assert!(cue(&sheet, &[("a.bin", sectors(1, 1, SECTOR))]).is_ok(), "{name}");
    }
    for name in ["..", "/", ""] {
        let sheet = format!("FILE \"{name}\" BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00");
        assert!(cue(&sheet, &[(name, sectors(1, 1, SECTOR))]).is_err(), "{name}");
    }
}

#[test]
fn wrong_cue_sheets_say_what_is_wrong() {
    let files = [("a", sectors(1, 10, SECTOR))];
    let wrong = |sheet: &str| cue(sheet, &files).unwrap_err();
    assert!(wrong("").contains("1 to 99"));
    assert!(wrong("TRACK 01 AUDIO").contains("line 1 of the cue sheet: it has no file"));
    assert!(wrong("INDEX 01 00:00:00").contains("it has no track"));
    assert!(wrong("FILE a WAVE").contains("WAVE"));
    assert!(wrong("FILE b BINARY").contains('b'));
    let track = |rest: &str| wrong(&format!("FILE a BINARY\nTRACK 01 {rest}"));
    assert!(track("CDG\nINDEX 01 00:00:00").contains("CDG"));
    assert!(track("AUDIO").contains("no index 1"));
    assert!(track("AUDIO\nINDEX 01 00:99:00").contains("not a time"));
    assert!(track("AUDIO\nINDEX 01 00:01:00").contains("not where it can be"));
    let two = "AUDIO\nINDEX 01 00:00:05\nTRACK 02 AUDIO\nINDEX 01 00:00:04";
    assert!(track(two).contains("not where it can be"));
    assert!(track("AUDIO\nINDEX 01 00:00:00\nTRACK 03 AUDIO\nINDEX 01 00:00:04").contains("order"));
    assert!(track("AUDIO\nPREGAP 99:59:74\nINDEX 01 00:00:00").contains("longer"));
}

#[test]
fn a_sectors_time_has_the_discs_first_two_seconds() {
    assert_eq!(time(0), [0, 2, 0]);
    assert_eq!(time(74), [0, 2, 0x74]);
    assert_eq!(time(59 * 75 - 150), [0, 0x59, 0]);
    assert_eq!(time(MAX_SECTORS - 1), [0x99, 0x59, 0x74]);
}

/// Makes a CHD. Each track has its text, and its sectors as a CHD has them.
fn chd(tracks: &[(&str, Vec<u8>)]) -> Vec<u8> {
    use ::chd::metadata::KnownMetadata;
    use ::chd::write::{ChdWriteOptions, ChdWriter};

    let stride = SECTOR + 96;
    let mut bytes = Vec::new();
    for (_, sectors) in tracks {
        for sector in sectors.chunks(SECTOR) {
            bytes.extend(sector);
            bytes.resize(bytes.len().next_multiple_of(stride), 0x55);
        }
        bytes.resize(bytes.len().next_multiple_of(4 * stride), 0);
    }
    let length = bytes.len() as u64;
    let options = ChdWriteOptions::cd().logical_bytes(length);
    let hunk = options.sizes().0 as usize;
    bytes.resize(bytes.len().next_multiple_of(hunk), 0);
    let mut writer = ChdWriter::new(Cursor::new(Vec::new()), options).unwrap();
    for hunk in bytes.chunks(hunk) {
        writer.write_hunk(hunk).unwrap();
    }
    for (text, _) in tracks {
        let text = format!("{text}\0");
        writer.add_metadata(KnownMetadata::CdRomTrack2, text.as_bytes(), true).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn swapped(bytes: &[u8]) -> Vec<u8> {
    bytes.chunks(2).flat_map(|sample| [sample[1], sample[0]]).collect()
}

#[test]
fn a_chd_has_the_same_sectors_as_the_cue_sheet_that_it_was_made_from() {
    let files =
        [("a (Track 1).bin", sectors(1, 10, SECTOR)), ("a (Track 2).bin", sectors(2, 200, SECTOR))];
    let mut from_cue = cue(FILES, &files).unwrap();
    let data = "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:10 PREGAP:0 PGTYPE:MODE1 PGSUB:RW \
        POSTGAP:0";
    let audio = "TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:200 PREGAP:150 PGTYPE:VAUDIO PGSUB:RW \
        POSTGAP:0";
    let bytes = chd(&[(data, files[0].1.clone()), (audio, swapped(&files[1].1))]);
    assert!(Disc::is_chd_bytes(&bytes));
    assert!(!Disc::is_chd_bytes(b"not a chd"));
    let mut from_chd = Disc::from_chd_bytes(bytes).unwrap();

    assert_eq!(from_chd.tracks(), from_cue.tracks());
    // Both ways, so that the hunk that is kept is not always the right one
    for sector in (0..210).chain((0..210).rev()) {
        assert_eq!(read(&mut from_chd, sector), read(&mut from_cue, sector), "sector {sector}");
    }
}

#[test]
fn a_chd_can_leave_out_pauses() {
    let data = "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:3 PREGAP:150 PGTYPE:MODE1 PGSUB:RW \
        POSTGAP:2";
    let audio = "TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:4 PREGAP:5 PGTYPE:AUDIO PGSUB:RW POSTGAP:0";
    let sound = sectors(2, 4, SECTOR);
    let bytes = chd(&[(data, sectors(1, 3, SECTOR)), (audio, swapped(&sound))]);
    let mut disc = Disc::from_chd(Box::new(Cursor::new(bytes))).unwrap();
    assert_eq!(places(&disc), [(1, 0, 0, 5), (2, 5, 10, 14)]);
    assert_eq!(read(&mut disc, 2)[..], sectors(1, 3, SECTOR)[2 * SECTOR..]);
    assert_eq!(read(&mut disc, 9), [0; SECTOR]);
    assert_eq!(read(&mut disc, 10)[..], sound[..SECTOR]);
}

#[test]
fn a_chd_cannot_ask_for_more_memory_than_a_disc_needs() {
    let text = "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:16 PREGAP:0 PGTYPE:MODE1 PGSUB:RW \
        POSTGAP:0";
    let whole = chd(&[(text, sectors(1, 16, SECTOR))]);
    let with = |at: usize, new: &[u8]| {
        let mut bytes = whole.clone();
        bytes[at..at + new.len()].copy_from_slice(new);
        Disc::from_chd(Box::new(Cursor::new(bytes))).map(|_| ()).unwrap_err()
    };
    assert!(Disc::from_chd(Box::new(Cursor::new(whole.clone()))).is_ok());
    assert!(with(0, b"X").contains("not one"));
    assert!(with(12, &4_u32.to_be_bytes()).contains("version 5"));
    // How many bytes it has, where its map is, and the sizes of its hunks and sectors
    assert!(with(32, &(1_u64 << 40).to_be_bytes()).contains("longer than a disc"));
    assert!(with(40, &(1_u64 << 40).to_be_bytes()).contains("map is not in it"));
    assert!(with(56, &u32::MAX.to_be_bytes()).contains("not of a CD"));
    assert!(with(60, &512_u32.to_be_bytes()).contains("not of a CD"));
    let map = u64::from_be_bytes(whole[40..48].try_into().unwrap()) as usize;
    assert!(with(map, &u32::MAX.to_be_bytes()).contains("map is not all in it"));
}

#[test]
fn damaged_chds_never_stop_the_emulator() {
    let text = "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:16 PREGAP:0 PGTYPE:MODE1 PGSUB:RW \
        POSTGAP:0";
    let whole = chd(&[(text, sectors(1, 16, SECTOR))]);
    let mut random = 0x1234_5678_u32;
    let mut next = || {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        random as usize
    };
    for n in 0..400 {
        let mut bytes = whole.clone();
        if n % 8 == 0 {
            bytes.truncate(next() % bytes.len());
        }
        for _ in 0..1 + next() % 4 {
            // Half of them are in the header
            let length = if n % 2 == 0 { bytes.len().min(124) } else { bytes.len() };
            if length != 0 {
                bytes[next() % length] = next() as u8;
            }
        }
        if let Ok(mut disc) = Disc::from_chd(Box::new(Cursor::new(bytes))) {
            for sector in 0..disc.sectors().min(20) {
                let _ = disc.read(sector, &mut [0; SECTOR]);
            }
        }
    }
}

/// Track specification for synthetic CHD tests with per-sector subcode trailers.
type SubcodeTrack<'a> = (&'a str, Vec<u8>, Vec<[u8; SUBCODE]>);

/// Makes a CHD whose sectors carry custom 96-byte P-W subcode trailers.
fn chd_with_subcode(tracks: &[SubcodeTrack<'_>]) -> Vec<u8> {
    use ::chd::metadata::KnownMetadata;
    use ::chd::write::{ChdWriteOptions, ChdWriter};

    let stride = SECTOR + SUBCODE;
    let mut bytes = Vec::new();
    for (_, sectors, subcodes) in tracks {
        for (i, sector) in sectors.chunks(SECTOR).enumerate() {
            bytes.extend(sector);
            bytes.extend(subcodes.get(i).copied().unwrap_or([0; SUBCODE]));
        }
        bytes.resize(bytes.len().next_multiple_of(4 * stride), 0);
    }
    let length = bytes.len() as u64;
    let options = ChdWriteOptions::cd().logical_bytes(length);
    let hunk = options.sizes().0 as usize;
    bytes.resize(bytes.len().next_multiple_of(hunk), 0);
    let mut writer = ChdWriter::new(Cursor::new(Vec::new()), options).unwrap();
    for hunk in bytes.chunks(hunk) {
        writer.write_hunk(hunk).unwrap();
    }
    for (text, _, _) in tracks {
        let text = format!("{text}\0");
        writer.add_metadata(KnownMetadata::CdRomTrack2, text.as_bytes(), true).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn subq_crc_and_interleaved_pw_encoding_roundtrip() {
    let payload: [u8; 10] = [0x41, 0x01, 0x01, 0x00, 0x00, 0x05, 0x00, 0x00, 0x02, 0x05];
    let crc = subq_crc(&payload).to_be_bytes();
    let mut subq = [0u8; SUBQ];
    subq[..10].copy_from_slice(&payload);
    subq[10..12].copy_from_slice(&crc);
    assert!(subq_crc_valid(&subq));

    let subcode = encode_subq_interleaved(&subq);
    assert_eq!(extract_subq_interleaved(&subcode), subq);

    // Flipping any bit invalidates the ECMA-130 CRC.
    let mut bad = subq;
    bad[9] ^= 0x04;
    assert!(!subq_crc_valid(&bad));
    let mut bad_crc = subq;
    bad_crc[11] ^= 0x01;
    assert!(!subq_crc_valid(&bad_crc));
}

#[test]
fn a_plain_disc_synthesizes_valid_subq_for_tracks_pregaps_and_leadout() {
    let files =
        [("a (Track 1).bin", sectors(1, 10, SECTOR)), ("a (Track 2).bin", sectors(2, 200, SECTOR))];
    let mut disc = cue(FILES, &files).unwrap();
    assert!(!disc.has_subchannel());

    // Track 1 data sector 0 -> 00:00:00 rel, 00:02:00 abs.
    let q0 = disc.read_subq(0).unwrap();
    assert!(subq_crc_valid(&q0));
    assert_eq!(&q0[..10], &[0x41, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00]);

    // Track 2 pregap (LBA 10, 150 sectors before start=160 -> index 0, rel 00:02:00).
    let q_pre = disc.read_subq(10).unwrap();
    assert!(subq_crc_valid(&q_pre));
    assert_eq!(&q_pre[..10], &[0x01, 0x02, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x10]);

    // Track 2 body (LBA 160 -> index 1, rel 00:00:00, abs 00:04:10).
    let q_t2 = disc.read_subq(160).unwrap();
    assert!(subq_crc_valid(&q_t2));
    assert_eq!(&q_t2[..10], &[0x01, 0x02, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x10]);

    // Lead-out (LBA 210 -> track 0xAA).
    let q_lo = disc.read_subq(210).unwrap();
    assert!(subq_crc_valid(&q_lo));
    assert_eq!(q_lo[1], 0xAA);
}

#[test]
fn sbi_records_of_types_1_2_and_3_produce_invalid_crc_subq_and_reject_malformed_files() {
    let mut sbi = Vec::from(&b"SBI\0"[..]);
    // Type 1 at 00:02:02 (LBA 2): full 10-byte payload.
    sbi.extend([0x00, 0x02, 0x02, 1]);
    sbi.extend([0x41, 0x01, 0x01, 0x20, 0x00, 0x02, 0x00, 0x00, 0x02, 0x06]);
    // Type 2 at 00:02:04 (LBA 4): patched relative MSF.
    sbi.extend([0x00, 0x02, 0x04, 2, 0x00, 0x10, 0x04]);
    // Type 3 at 00:02:06 (LBA 6): patched absolute MSF.
    sbi.extend([0x00, 0x02, 0x06, 3, 0x00, 0x82, 0x06]);

    let files = [("a.bin", sectors(1, 10, SECTOR))];
    let sheet = "FILE \"a.bin\" BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:00\n";
    let mut disc = cue(sheet, &files).unwrap().with_sbi_bytes(&sbi).unwrap();
    assert!(disc.has_subchannel());

    // Normal sectors remain valid.
    assert!(subq_crc_valid(&disc.read_subq(1).unwrap()));
    assert!(subq_crc_valid(&disc.read_subq(3).unwrap()));

    // Patched sectors carry the SBI payload and fail CRC validation.
    let q2 = disc.read_subq(2).unwrap();
    assert!(!subq_crc_valid(&q2));
    assert_eq!(&q2[..10], &[0x41, 0x01, 0x01, 0x20, 0x00, 0x02, 0x00, 0x00, 0x02, 0x06]);

    let q4 = disc.read_subq(4).unwrap();
    assert!(!subq_crc_valid(&q4));
    assert_eq!(&q4[3..6], &[0x00, 0x10, 0x04]);

    let q6 = disc.read_subq(6).unwrap();
    assert!(!subq_crc_valid(&q6));
    assert_eq!(&q6[7..10], &[0x00, 0x82, 0x06]);

    // Malformed SBI inputs fail cleanly.
    let make = || cue(sheet, &files).unwrap();
    assert!(make().with_sbi_bytes(b"NOPE").is_err());
    assert!(make().with_sbi_bytes(b"SBI\0\x00\x02").is_err());
    assert!(make().with_sbi_bytes(b"SBI\0\x00\x01\x00\x010123456789").is_err()); // in lead-in
    assert!(make().with_sbi_bytes(b"SBI\0\x00\x02\x00\x09").is_err()); // unknown type
    assert!(make().with_sbi_bytes(b"SBI\0\x00\x02\x00\x01short").is_err()); // truncated
    assert!(make().with_sbi_bytes(b"SBI\0\x0A\x02\x00\x02\x00\x00\x00").is_err()); // bad BCD
}

#[test]
fn chd_embedded_rw_raw_and_rw_subchannels_expose_valid_and_corrupt_subq() {
    let valid_payload = [0x41, 0x01, 0x01, 0x00, 0x00, 0x03, 0x00, 0x00, 0x02, 0x03];
    let valid_crc = subq_crc(&valid_payload).to_be_bytes();
    let mut valid_q = [0u8; SUBQ];
    valid_q[..10].copy_from_slice(&valid_payload);
    valid_q[10..12].copy_from_slice(&valid_crc);

    // Sector 4 has an intentionally corrupted CRC (like hardware copy protection).
    let mut bad_q = valid_q;
    bad_q[5] = 0x04;
    bad_q[9] = 0x04;
    let bad_payload: [u8; 10] = bad_q[..10].try_into().unwrap();
    bad_q[10..12].copy_from_slice(&(subq_crc(&bad_payload) ^ 0x8001).to_be_bytes());

    let mut subcodes = vec![[0u8; SUBCODE]; 8];
    for (lba, slot) in subcodes.iter_mut().enumerate() {
        let payload = [0x41, 0x01, 0x01, 0x00, 0x00, lba as u8, 0x00, 0x00, 0x02, lba as u8];
        let crc = subq_crc(&payload).to_be_bytes();
        let mut q = [0u8; SUBQ];
        q[..10].copy_from_slice(&payload);
        q[10..12].copy_from_slice(&crc);
        *slot = encode_subq_interleaved(&q);
    }
    subcodes[3] = encode_subq_interleaved(&valid_q);
    subcodes[4] = encode_subq_interleaved(&bad_q);

    let meta_raw = "TRACK:1 TYPE:MODE2_RAW SUBTYPE:RW_RAW FRAMES:8 PREGAP:0 PGTYPE:MODE2 \
        PGSUB:NONE POSTGAP:0";
    let bytes_raw = chd_with_subcode(&[(meta_raw, sectors(1, 8, SECTOR), subcodes.clone())]);
    let mut disc_raw = Disc::from_chd_bytes(bytes_raw).unwrap();
    assert!(disc_raw.has_subchannel());
    assert_eq!(disc_raw.read_subq(3).unwrap(), valid_q);
    assert!(subq_crc_valid(&disc_raw.read_subq(3).unwrap()));
    assert_eq!(disc_raw.read_subq(4).unwrap(), bad_q);
    assert!(!subq_crc_valid(&disc_raw.read_subq(4).unwrap()));

    // On SUBTYPE:RW, an all-zero subcode sector falls back to synthesized valid SubQ.
    subcodes[5] = [0u8; SUBCODE];
    let meta_rw = "TRACK:1 TYPE:MODE2_RAW SUBTYPE:RW FRAMES:8 PREGAP:0 PGTYPE:MODE2 \
        PGSUB:NONE POSTGAP:0";
    let bytes_rw = chd_with_subcode(&[(meta_rw, sectors(1, 8, SECTOR), subcodes)]);
    let mut disc_rw = Disc::from_chd_bytes(bytes_rw).unwrap();
    assert!(disc_rw.has_subchannel());
    assert!(!subq_crc_valid(&disc_rw.read_subq(4).unwrap()));
    let q5 = disc_rw.read_subq(5).unwrap();
    assert!(subq_crc_valid(&q5));
    assert_eq!(q5[9], 0x05);
}

#[test]
fn opening_a_cue_or_chd_automatically_loads_a_matching_sbi_sidecar() {
    let dir = std::env::temp_dir().join(format!("forge-disc-sbi-sidecar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut sbi = Vec::from(&b"SBI\0"[..]);
    sbi.extend([0x00, 0x02, 0x05, 1]);
    sbi.extend([0x41, 0x01, 0x01, 0x00, 0x00, 0x05, 0x00, 0x00, 0x02, 0x05]);

    // CUE + BIN + SBI
    let cue_path = dir.join("game.cue");
    std::fs::write(dir.join("game.bin"), sectors(1, 8, SECTOR)).unwrap();
    std::fs::write(&cue_path, "FILE \"game.bin\" BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:00\n")
        .unwrap();
    std::fs::write(dir.join("game.sbi"), &sbi).unwrap();

    let mut cue_disc = Disc::open(&cue_path).unwrap();
    assert!(cue_disc.has_subchannel());
    assert!(subq_crc_valid(&cue_disc.read_subq(4).unwrap()));
    assert!(!subq_crc_valid(&cue_disc.read_subq(5).unwrap()));

    // CHD + SBI
    let chd_path = dir.join("disk.chd");
    let meta = "TRACK:1 TYPE:MODE2_RAW SUBTYPE:NONE FRAMES:8 PREGAP:0 PGTYPE:MODE2 \
        PGSUB:NONE POSTGAP:0";
    std::fs::write(&chd_path, chd(&[(meta, sectors(1, 8, SECTOR))])).unwrap();
    std::fs::write(dir.join("disk.sbi"), &sbi).unwrap();

    let mut chd_disc = Disc::open(&chd_path).unwrap();
    assert!(chd_disc.has_subchannel());
    assert!(subq_crc_valid(&chd_disc.read_subq(4).unwrap()));
    assert!(!subq_crc_valid(&chd_disc.read_subq(5).unwrap()));

    let _ = std::fs::remove_dir_all(&dir);
}
