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

/// Writes an ECMA-119 Primary Volume Descriptor with the given volume space size into `sector`.
fn write_iso9660_pvd(sector: &mut [u8], volume_sectors: u32) {
    sector[0] = 0x01;
    sector[1..6].copy_from_slice(b"CD001");
    sector[6] = 0x01;
    sector[80..84].copy_from_slice(&volume_sectors.to_le_bytes());
    sector[84..88].copy_from_slice(&volume_sectors.to_be_bytes());
}

/// Stamps an ECMA-167 Descriptor Tag (Part 3/4, clause 7.2) into `buf[0..16]`.
fn stamp_udf_tag(buf: &mut [u8], id: u16, location: u32, crc_len: u16) {
    buf[0..2].copy_from_slice(&id.to_le_bytes());
    buf[2..4].copy_from_slice(&2u16.to_le_bytes()); // Descriptor Version 2 (UDF 1.02)
    buf[5] = 0;
    buf[6..8].copy_from_slice(&1u16.to_le_bytes()); // Tag Serial Number
    let crc = if crc_len > 0 { udf::crc_itu_t(&buf[16..16 + usize::from(crc_len)]) } else { 0 };
    buf[8..10].copy_from_slice(&crc.to_le_bytes());
    buf[10..12].copy_from_slice(&crc_len.to_le_bytes());
    buf[12..16].copy_from_slice(&location.to_le_bytes());
    let mut tag = [0u8; 16];
    tag.copy_from_slice(&buf[..16]);
    buf[4] = udf::tag_checksum(&tag);
}

/// Writes an OSTA CS0 8-bit `dstring` into a fixed-length field.
fn write_udf_dstring(field: &mut [u8], text: &str) {
    field.fill(0);
    field[0] = 8;
    let bytes = text.as_bytes();
    field[1..1 + bytes.len()].copy_from_slice(bytes);
    *field.last_mut().unwrap() = (1 + bytes.len()) as u8;
}

/// Encodes one ECMA-167 File Identifier Descriptor (tag 257).
fn build_udf_fid(
    location: u32,
    characteristics: u8,
    icb_block: u32,
    icb_part: u16,
    name: Option<&str>,
) -> Vec<u8> {
    let mut fi = Vec::new();
    if let Some(name) = name {
        fi.push(8u8); // OSTA CS0 8-bit
        fi.extend_from_slice(name.as_bytes());
    }
    let total = (38 + fi.len() + 3) & !3;
    let mut buf = vec![0u8; total];
    buf[16..18].copy_from_slice(&1u16.to_le_bytes()); // File Version Number = 1
    buf[18] = characteristics;
    buf[19] = fi.len() as u8;
    // ICB long_ad (BP 20..36)
    buf[20..24].copy_from_slice(&(DVD_SECTOR as u32).to_le_bytes());
    buf[24..28].copy_from_slice(&icb_block.to_le_bytes());
    buf[28..30].copy_from_slice(&icb_part.to_le_bytes());
    // L_IU = 0 at BP 36..38
    buf[38..38 + fi.len()].copy_from_slice(&fi);
    stamp_udf_tag(&mut buf, udf::TAG_FILE_IDENTIFIER, location, (total - 16) as u16);
    buf
}

/// Builds a minimal valid ECMA-167 / OSTA UDF 1.02 DVD image with:
/// - `/SYSTEM.CNF` (regular file via short_ad)
/// - `/DATA/NOTE.TXT` (inside a subdirectory, Extended File Entry tag 266, inline data)
/// - `/MULTI.BIN` (multi-sector file spanning 2 sectors via long_ad)
fn build_udf_dvd_iso() -> Vec<u8> {
    const TOTAL_SECTORS: usize = 300;
    const PART_START: u32 = 260;
    const PART_LEN: u32 = 40;
    let mut image = vec![0u8; TOTAL_SECTORS * DVD_SECTOR];
    fn sec(img: &mut [u8], lba: u32) -> &mut [u8] {
        let start = lba as usize * DVD_SECTOR;
        &mut img[start..start + DVD_SECTOR]
    }

    // VRS (ECMA-167 Part 2): ISO 9660 PVD at 16, BEA01 at 17, NSR02 at 18, TEA01 at 19.
    write_iso9660_pvd(sec(&mut image, 16), TOTAL_SECTORS as u32);
    sec(&mut image, 17)[1..6].copy_from_slice(b"BEA01");
    sec(&mut image, 17)[6] = 1;
    sec(&mut image, 18)[1..6].copy_from_slice(b"NSR02");
    sec(&mut image, 18)[6] = 1;
    sec(&mut image, 19)[1..6].copy_from_slice(b"TEA01");
    sec(&mut image, 19)[6] = 1;

    // Main VDS at sectors 32..36 (Partition Descriptor at 32, LVD at 33, Terminating at 34).
    {
        let pd = sec(&mut image, 32);
        pd[20..22].copy_from_slice(&1u16.to_le_bytes()); // Allocated
        pd[22..24].copy_from_slice(&0u16.to_le_bytes()); // Partition Number 0
        pd[188..192].copy_from_slice(&PART_START.to_le_bytes());
        pd[192..196].copy_from_slice(&PART_LEN.to_le_bytes());
        stamp_udf_tag(pd, udf::TAG_PARTITION, 32, 496);
    }
    {
        let lvd = sec(&mut image, 33);
        write_udf_dstring(&mut lvd[84..212], "DVD_UDF_TEST");
        lvd[212..216].copy_from_slice(&(DVD_SECTOR as u32).to_le_bytes());
        // Logical Volume Contents Use (BP 248..264): FSD long_ad at block 0, part ref 0.
        lvd[248..252].copy_from_slice(&(DVD_SECTOR as u32).to_le_bytes());
        lvd[252..256].copy_from_slice(&0u32.to_le_bytes());
        lvd[256..258].copy_from_slice(&0u16.to_le_bytes());
        // Type 1 Partition Map (6 bytes at BP 440..446).
        lvd[264..268].copy_from_slice(&6u32.to_le_bytes()); // MT_L
        lvd[268..272].copy_from_slice(&1u32.to_le_bytes()); // N_PM
        lvd[440] = 1; // Type 1
        lvd[441] = 6; // Length
        lvd[442..444].copy_from_slice(&1u16.to_le_bytes()); // Volume Sequence Number
        lvd[444..446].copy_from_slice(&0u16.to_le_bytes()); // Partition Number 0
        stamp_udf_tag(lvd, udf::TAG_LOGICAL_VOLUME, 33, 446 - 16);
    }
    {
        let term = sec(&mut image, 34);
        stamp_udf_tag(term, udf::TAG_TERMINATING, 34, 496);
    }

    // AVDP at sector 256 pointing to Main VDS at sector 32 (4 sectors).
    {
        let avdp = sec(&mut image, 256);
        avdp[16..20].copy_from_slice(&(4 * DVD_SECTOR as u32).to_le_bytes());
        avdp[20..24].copy_from_slice(&32u32.to_le_bytes());
        stamp_udf_tag(avdp, udf::TAG_ANCHOR_VOLUME_DESCRIPTOR_POINTER, 256, 496);
    }

    // Partition blocks:
    // 0: File Set Descriptor (root ICB = block 1)
    // 1: Root Directory File Entry (short_ad -> block 2)
    // 2: Root Directory FIDs (parent, SYSTEM.CNF -> 3, DATA -> 5, MULTI.BIN -> 8)
    // 3: SYSTEM.CNF File Entry (short_ad -> block 4)
    // 4: SYSTEM.CNF data
    // 5: DATA Directory File Entry (inline FIDs: parent, NOTE.TXT -> 6)
    // 6: NOTE.TXT Extended File Entry (tag 266, inline data)
    // 8: MULTI.BIN File Entry (long_ad -> blocks 9..11, 2500 bytes)
    // 9..11: MULTI.BIN data
    {
        let fsd = sec(&mut image, PART_START);
        fsd[400..404].copy_from_slice(&(DVD_SECTOR as u32).to_le_bytes());
        fsd[404..408].copy_from_slice(&1u32.to_le_bytes());
        fsd[408..410].copy_from_slice(&0u16.to_le_bytes());
        stamp_udf_tag(fsd, udf::TAG_FILE_SET, 0, 496);
    }

    // Root directory FIDs at block 2.
    let mut root_dir = Vec::new();
    root_dir.extend(build_udf_fid(2, 0x0A, 1, 0, None)); // parent (bit 3 | bit 1)
    root_dir.extend(build_udf_fid(2, 0x04, 1, 0, Some("DELETED.TXT"))); // deleted (bit 2)
    root_dir.extend(build_udf_fid(2, 0x00, 3, 0, Some("SYSTEM.CNF")));
    root_dir.extend(build_udf_fid(2, 0x02, 5, 0, Some("DATA")));
    root_dir.extend(build_udf_fid(2, 0x00, 8, 0, Some("MULTI.BIN")));
    sec(&mut image, PART_START + 2)[..root_dir.len()].copy_from_slice(&root_dir);

    // Root Directory FE at block 1 (short_ad -> block 2).
    {
        let fe = sec(&mut image, PART_START + 1);
        fe[27] = 4; // Directory
        fe[34..36].copy_from_slice(&0u16.to_le_bytes()); // short_ad
        fe[56..64].copy_from_slice(&(root_dir.len() as u64).to_le_bytes());
        fe[172..176].copy_from_slice(&8u32.to_le_bytes()); // L_AD = 8
        fe[176..180].copy_from_slice(&(root_dir.len() as u32).to_le_bytes());
        fe[180..184].copy_from_slice(&2u32.to_le_bytes());
        stamp_udf_tag(fe, udf::TAG_FILE_ENTRY, 1, 184 - 16);
    }

    // SYSTEM.CNF at blocks 3 (FE) and 4 (data).
    let sys_cnf = b"BOOT = disc0:\\APP.BIN\r\nVER = 1.00\r\n";
    sec(&mut image, PART_START + 4)[..sys_cnf.len()].copy_from_slice(sys_cnf);
    {
        let fe = sec(&mut image, PART_START + 3);
        fe[27] = 5; // Regular file
        fe[34..36].copy_from_slice(&0u16.to_le_bytes()); // short_ad
        fe[56..64].copy_from_slice(&(sys_cnf.len() as u64).to_le_bytes());
        fe[172..176].copy_from_slice(&8u32.to_le_bytes());
        fe[176..180].copy_from_slice(&(sys_cnf.len() as u32).to_le_bytes());
        fe[180..184].copy_from_slice(&4u32.to_le_bytes());
        stamp_udf_tag(fe, udf::TAG_FILE_ENTRY, 3, 184 - 16);
    }

    // DATA directory at block 5 with inline FIDs (AD type 3).
    let mut sub_dir = Vec::new();
    sub_dir.extend(build_udf_fid(5, 0x0A, 1, 0, None));
    sub_dir.extend(build_udf_fid(5, 0x01, 6, 0, Some("NOTE.TXT"))); // hidden regular file
    {
        let fe = sec(&mut image, PART_START + 5);
        fe[27] = 4; // Directory
        fe[34..36].copy_from_slice(&3u16.to_le_bytes()); // inline data
        fe[56..64].copy_from_slice(&(sub_dir.len() as u64).to_le_bytes());
        fe[172..176].copy_from_slice(&(sub_dir.len() as u32).to_le_bytes());
        fe[176..176 + sub_dir.len()].copy_from_slice(&sub_dir);
        stamp_udf_tag(fe, udf::TAG_FILE_ENTRY, 5, (176 + sub_dir.len() - 16) as u16);
    }

    // NOTE.TXT Extended File Entry (tag 266) at block 6 with inline data.
    let note = b"Hello from ECMA-167 Extended File Entry!";
    {
        let efe = sec(&mut image, PART_START + 6);
        efe[27] = 5; // Regular file
        efe[34..36].copy_from_slice(&3u16.to_le_bytes()); // inline
        efe[56..64].copy_from_slice(&(note.len() as u64).to_le_bytes());
        efe[212..216].copy_from_slice(&(note.len() as u32).to_le_bytes());
        efe[216..216 + note.len()].copy_from_slice(note);
        stamp_udf_tag(efe, udf::TAG_EXTENDED_FILE_ENTRY, 6, (216 + note.len() - 16) as u16);
    }

    // MULTI.BIN at block 8 (long_ad -> blocks 9..11, 2500 bytes).
    let multi: Vec<u8> = (0..2500usize).map(|i| ((i * 37) ^ (i >> 3)) as u8).collect();
    sec(&mut image, PART_START + 9).copy_from_slice(&multi[..DVD_SECTOR]);
    sec(&mut image, PART_START + 10)[..2500 - DVD_SECTOR].copy_from_slice(&multi[DVD_SECTOR..]);
    {
        let fe = sec(&mut image, PART_START + 8);
        fe[27] = 5;
        fe[34..36].copy_from_slice(&1u16.to_le_bytes()); // long_ad
        fe[56..64].copy_from_slice(&(multi.len() as u64).to_le_bytes());
        fe[172..176].copy_from_slice(&16u32.to_le_bytes()); // L_AD = 16
        fe[176..180].copy_from_slice(&(multi.len() as u32).to_le_bytes());
        fe[180..184].copy_from_slice(&9u32.to_le_bytes());
        fe[184..186].copy_from_slice(&0u16.to_le_bytes());
        stamp_udf_tag(fe, udf::TAG_FILE_ENTRY, 8, 192 - 16);
    }

    image
}

#[test]
fn ecma267_single_and_dual_layer_iso_images_format_data_frames_correctly() {
    // Single-layer DVD image (64 sectors).
    let mut sl = sectors(7, 64, DVD_SECTOR);
    write_iso9660_pvd(&mut sl[16 * DVD_SECTOR..17 * DVD_SECTOR], 64);
    let mut disc = Disc::from_iso_bytes(sl.clone()).unwrap();
    assert_eq!(disc.kind(), DiscKind::DvdSingleLayer);
    assert!(disc.is_dvd());
    assert_eq!(disc.layer_break(), None);
    assert_eq!(disc.sectors(), 64);

    let mut user = [0u8; DVD_SECTOR];
    disc.read_user_sector(5, &mut user).unwrap();
    assert_eq!(&user[..], &sl[5 * DVD_SECTOR..6 * DVD_SECTOR]);

    let mut frame = [0u8; DVD_DATA_FRAME];
    disc.read_dvd_frame(5, &mut frame).unwrap();
    // ECMA-267 clause 13.1 & 16.1: layer 0 info 0x20, PSN = 0x030005.
    assert_eq!(&frame[..4], &[0x20, 0x03, 0x00, 0x05]);
    assert_eq!(&frame[4..12], &[0u8; 8]);
    assert_eq!(&frame[12..12 + DVD_SECTOR], &user[..]);
    assert_eq!(&frame[12 + DVD_SECTOR..], &[0u8; 4]);

    // Dual-layer DVD image: Layer 0 = 40 sectors, Layer 1 = 40 sectors (PVDs at 16 and 56).
    let mut dl = sectors(9, 80, DVD_SECTOR);
    write_iso9660_pvd(&mut dl[16 * DVD_SECTOR..17 * DVD_SECTOR], 40);
    write_iso9660_pvd(&mut dl[56 * DVD_SECTOR..57 * DVD_SECTOR], 40);
    let mut dl_disc = Disc::from_iso_bytes(dl).unwrap();
    assert_eq!(dl_disc.kind(), DiscKind::DvdDualLayer { layer1_start: 40 });
    assert_eq!(dl_disc.layer_break(), Some(40));

    dl_disc.read_dvd_frame(39, &mut frame).unwrap();
    assert_eq!(&frame[..4], &[0x20, 0x03, 0x00, 39]);

    dl_disc.read_dvd_frame(40, &mut frame).unwrap();
    assert_eq!(&frame[..4], &[0x21, 0x03, 0x00, 0x00]);

    dl_disc.read_dvd_frame(45, &mut frame).unwrap();
    assert_eq!(&frame[..4], &[0x21, 0x03, 0x00, 5]);

    // Malformed ISO images are rejected cleanly.
    assert!(Disc::from_iso_bytes(Vec::new()).is_err());
    assert!(Disc::from_iso_bytes(vec![0u8; 100]).is_err());
    assert!(
        Disc::from_iso_with_layer_break(Box::new(Cursor::new(vec![0u8; 4 * DVD_SECTOR])), Some(4))
            .is_err()
    );
}

#[test]
fn ecma167_crc_and_osta_cs0_match_the_standard_vectors() {
    // ECMA-167 Part 3 clause 7.2.6 Note 4 official test vector.
    assert_eq!(udf::crc_itu_t(&[0x70, 0x6A, 0x77]), 0x3299);

    // OSTA UDF CS0 8-bit and 16-bit compressed Unicode decoding.
    assert_eq!(udf::decode_cs0(&[]).unwrap(), "");
    assert_eq!(udf::decode_cs0(&[8, b'U', b'D', b'F']).unwrap(), "UDF");
    assert_eq!(udf::decode_cs0(&[16, 0x00, b'A', 0x30, 0x42]).unwrap(), "A\u{3042}");
    assert!(udf::decode_cs0(&[16, 0x00]).is_err());
    assert!(udf::decode_cs0(&[9, b'X']).is_err());

    let mut dstr = [0u8; 16];
    write_udf_dstring(&mut dstr, "DISC");
    assert_eq!(udf::decode_dstring(&dstr).unwrap(), "DISC");
    assert_eq!(udf::decode_dstring(&[0u8; 16]).unwrap(), "");
}

#[test]
fn ecma167_udf_volume_reads_directories_files_inline_data_and_extended_file_entries() {
    let image = build_udf_dvd_iso();
    let mut disc = Disc::from_iso_bytes(image.clone()).unwrap();
    assert!(udf::has_udf(&mut disc));

    let vol = udf::Volume::open(&mut disc).unwrap();
    assert_eq!(vol.logical_volume_id(), "DVD_UDF_TEST");
    assert_eq!(vol.block_size(), DVD_SECTOR as u32);
    assert_eq!(vol.partition_start(0), Some(260));
    assert_eq!(vol.partition_length(0), Some(40));

    let root = vol.list_dir(&mut disc, "/").unwrap();
    let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["SYSTEM.CNF", "DATA", "MULTI.BIN"]);

    // Case-insensitive lookup and short_ad file read.
    let cnf = vol.find_ignore_ascii_case(&mut disc, "/system.cnf").unwrap().unwrap();
    assert_eq!(cnf.kind, udf::EntryKind::File);
    let cnf_bytes = vol.read_file(&mut disc, &cnf).unwrap();
    assert_eq!(cnf_bytes, b"BOOT = disc0:\\APP.BIN\r\nVER = 1.00\r\n");

    // Subdirectory with inline FIDs and Extended File Entry (tag 266) with inline file data.
    let note_entry = vol.find(&mut disc, "/DATA/NOTE.TXT").unwrap().unwrap();
    assert!(note_entry.hidden);
    let note_bytes = vol.read_path(&mut disc, "/DATA/NOTE.TXT").unwrap();
    assert_eq!(note_bytes, b"Hello from ECMA-167 Extended File Entry!");

    // Multi-sector file via long_ad.
    let multi = vol.read_path(&mut disc, "MULTI.BIN").unwrap();
    assert_eq!(multi.len(), 2500);
    let expected: Vec<u8> = (0..2500usize).map(|i| ((i * 37) ^ (i >> 3)) as u8).collect();
    assert_eq!(multi, expected);

    // Corrupting a descriptor payload invalidates its ECMA-167 CRC.
    let mut damaged = image;
    damaged[256 * DVD_SECTOR + 20] ^= 0xFF;
    let mut bad_disc = Disc::from_iso_bytes(damaged).unwrap();
    assert!(udf::Volume::open(&mut bad_disc).is_err());
}

#[test]
fn a_dvd_iso_can_be_opened_from_disk() {
    let dir = std::env::temp_dir().join(format!("forge-disc-dvd-iso-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let iso = build_udf_dvd_iso();
    let iso_path = dir.join("game.iso");
    std::fs::write(&iso_path, &iso).unwrap();

    let mut disc = Disc::open(&iso_path).unwrap();
    assert!(disc.is_dvd());
    let vol = udf::Volume::open(&mut disc).unwrap();
    assert_eq!(vol.logical_volume_id(), "DVD_UDF_TEST");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn malformed_udf_partition_count_and_info_length_return_err_without_oom() {
    // 1. Corrupt LVD N_PM = u32::MAX (re-stamped with valid CRC) must be rejected before alloc.
    let mut bad_npm = build_udf_dvd_iso();
    {
        let lvd = &mut bad_npm[33 * DVD_SECTOR..34 * DVD_SECTOR];
        lvd[268..272].copy_from_slice(&u32::MAX.to_le_bytes());
        stamp_udf_tag(lvd, udf::TAG_LOGICAL_VOLUME, 33, 446 - 16);
    }
    let mut disc_npm = Disc::from_iso_bytes(bad_npm).unwrap();
    assert!(udf::Volume::open(&mut disc_npm).is_err());

    // 2. Corrupt inline Extended File Entry info_length > inline data length must return Err.
    let mut bad_inline = build_udf_dvd_iso();
    {
        let efe = &mut bad_inline[266 * DVD_SECTOR..267 * DVD_SECTOR];
        efe[56..64].copy_from_slice(&(1u64 << 40).to_le_bytes());
        let crc_len = u16::from_le_bytes([efe[10], efe[11]]);
        stamp_udf_tag(efe, udf::TAG_EXTENDED_FILE_ENTRY, 6, crc_len);
    }
    let mut disc_inline = Disc::from_iso_bytes(bad_inline).unwrap();
    let vol_inline = udf::Volume::open(&mut disc_inline).unwrap();
    assert!(vol_inline.read_path(&mut disc_inline, "/DATA/NOTE.TXT").is_err());

    // 3. Corrupt extent-backed File Entry info_length > allocated extents must return Err.
    let mut bad_ext = build_udf_dvd_iso();
    {
        let fe = &mut bad_ext[268 * DVD_SECTOR..269 * DVD_SECTOR];
        fe[56..64].copy_from_slice(&(1u64 << 40).to_le_bytes());
        stamp_udf_tag(fe, udf::TAG_FILE_ENTRY, 8, 192 - 16);
    }
    let mut disc_ext = Disc::from_iso_bytes(bad_ext).unwrap();
    let vol_ext = udf::Volume::open(&mut disc_ext).unwrap();
    assert!(vol_ext.read_path(&mut disc_ext, "/MULTI.BIN").is_err());
}

/// Makes a hard disk's CHD with this geometry text, each sector filled with its number.
fn hdd_chd(geometry: &str, sectors: usize) -> Vec<u8> {
    use ::chd::metadata::KnownMetadata;
    use ::chd::write::{ChdWriteOptions, ChdWriter};

    let mut bytes: Vec<u8> = (0..sectors)
        .flat_map(|n| {
            let mut sector = [n as u8; 512];
            sector[..4].copy_from_slice(&(n as u32).to_le_bytes());
            sector
        })
        .collect();
    let options = ChdWriteOptions::hard_disk().logical_bytes(bytes.len() as u64);
    let hunk = options.sizes().0 as usize;
    bytes.resize(bytes.len().next_multiple_of(hunk), 0);
    let mut writer = ChdWriter::new(Cursor::new(Vec::new()), options).unwrap();
    for hunk in bytes.chunks(hunk) {
        writer.write_hunk(hunk).unwrap();
    }
    let text = format!("{geometry}\0");
    writer.add_metadata(KnownMetadata::HardDisk, text.as_bytes(), true).unwrap();
    writer.finish().unwrap().into_inner()
}

#[test]
fn a_hard_disk_chd_has_its_geometry_and_its_sectors_in_order() {
    let image = hdd_chd("CYLS:3,HEADS:2,SECS:5,BPS:512", 30);
    let mut disk = HardDisk::from_chd_bytes(image).unwrap();
    let geometry = disk.geometry();
    assert_eq!((geometry.cylinders, geometry.heads, geometry.sectors), (3, 2, 5));
    assert_eq!(disk.sectors(), 30);
    assert_eq!(disk.sector_bytes(), 512);
    assert_eq!(disk.header().kind(), ChdKind::HardDisk);
    assert!(disk.ident().is_none());
    let mut two = [0u8; 1024];
    disk.read(7, &mut two).unwrap();
    assert_eq!(&two[..4], &7u32.to_le_bytes());
    assert_eq!(two[511], 7);
    assert_eq!(&two[512..516], &8u32.to_le_bytes());
    // Back to an earlier hunk, after a later one was read.
    let mut one = [0u8; 512];
    disk.read(29, &mut one).unwrap();
    assert_eq!(one[100], 29);
    disk.read(0, &mut one).unwrap();
    assert_eq!(&one[..4], &0u32.to_le_bytes());
}

#[test]
fn a_hard_disk_reads_no_sector_past_its_end_and_only_whole_sectors() {
    let image = hdd_chd("CYLS:3,HEADS:2,SECS:5,BPS:512", 30);
    let mut disk = HardDisk::from_chd_bytes(image).unwrap();
    let mut one = [0u8; 512];
    assert!(disk.read(30, &mut one).is_err());
    let mut two = [0u8; 1024];
    assert!(disk.read(29, &mut two).is_err());
    let mut half = [0u8; 256];
    assert!(disk.read(0, &mut half).is_err());
}

#[test]
fn a_chd_header_has_the_sha1_that_the_chd_crate_reads_and_says_what_it_holds() {
    let image = hdd_chd("CYLS:3,HEADS:2,SECS:5,BPS:512", 30);
    let header = ChdHeader::read(&mut Cursor::new(&image)).unwrap();
    let theirs = ::chd::Chd::open(Cursor::new(image.clone()), None).unwrap();
    assert_eq!(Some(header.sha1), theirs.header().sha1());
    assert_eq!(Some(header.raw_sha1), theirs.header().raw_sha1());
    assert_eq!(header.parent_sha1, None);
    assert_eq!(header.sha1_hex().len(), 40);
    assert_eq!(header.kind(), ChdKind::HardDisk);
    assert_eq!(header.logical_bytes, 30 * 512);
    let cd = chd(&[("TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:4", sectors(1, 4, SECTOR))]);
    assert_eq!(ChdHeader::read(&mut Cursor::new(cd)).unwrap().kind(), ChdKind::Cd);
    assert!(ChdHeader::parse(b"not a chd at all").is_err());
}

#[test]
fn a_hard_disk_is_not_a_disc_and_a_disc_is_not_a_hard_disk() {
    let image = hdd_chd("CYLS:3,HEADS:2,SECS:5,BPS:512", 30);
    let why = Disc::from_chd_bytes(image).unwrap_err();
    assert!(why.contains("hard disk"), "{why}");
    let cd = chd(&[("TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:4", sectors(1, 4, SECTOR))]);
    let why = HardDisk::from_chd_bytes(cd).unwrap_err();
    assert!(why.contains("not of a hard disk"), "{why}");
}

#[test]
fn a_hard_disk_whose_geometry_is_larger_than_its_chd_is_refused() {
    let image = hdd_chd("CYLS:4,HEADS:2,SECS:5,BPS:512", 30);
    assert!(HardDisk::from_chd_bytes(image).unwrap_err().contains("not all in"));
    assert!(Geometry::parse("CYLS:0,HEADS:2,SECS:5,BPS:512").is_none());
    assert_eq!(
        Geometry::parse("CYLS:419,HEADS:13,SECS:47,BPS:512\0").map(|g| g.total_sectors()),
        Some(256_009)
    );
}

#[test]
fn a_playlist_has_the_discs_of_a_game() {
    let folder = std::env::temp_dir().join(format!("forge-disc-playlist-{}", std::process::id()));
    std::fs::create_dir_all(folder.join("discs")).unwrap();
    let put = |name: &str, data: &[u8]| {
        std::fs::write(folder.join(name), data).unwrap();
        folder.join(name)
    };
    for (n, sectors) in [(1, 4), (2, 5)] {
        let sheet = format!("FILE \"{n}.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n");
        put(&format!("discs/{n}.cue"), sheet.as_bytes());
        put(&format!("discs/{n}.bin"), &vec![0; sectors * SECTOR]);
    }
    let list = put("a.M3U", "\u{feff}#EXTM3U\r\ndiscs\\1.cue\r\n\r\n discs/2.cue\r\n".as_bytes());
    let discs = playlist(&list).unwrap();
    assert_eq!(discs, [folder.join("discs/1.cue"), folder.join("discs/2.cue")]);
    assert_eq!(Disc::open(&list).unwrap().sectors(), 4, "the first one");
    assert_eq!(Disc::open(&discs[1]).unwrap().sectors(), 5);

    // A sheet with other capitals than its file.
    let sheet = "FILE \"X:\\RIPS\\1.BIN\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n";
    let other = put("discs/other.cue", sheet.as_bytes());
    assert_eq!(Disc::open(&other).unwrap().sectors(), 4);

    for wrong in ["", "# nothing", "../a.cue", "/etc/a.cue", "a.M3U"] {
        let list = put("a.M3U", wrong.as_bytes());
        assert!(Disc::open(&list).is_err(), "{wrong:?}");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Builds a minimal valid uncompressed v5 CD-stride (`unit_bytes = 2448`) CHD with `total_frames`
/// logical frames.
///
/// Uncompressed v5 CHDs encode all-zero hunks as map entry `0` without storing hunk bytes, so
/// DVD-sized test images take kilobytes and build in under a millisecond.
///
/// `populated` lists `(lba, user_sector)` pairs to place into the image; all other sectors are
/// zero-filled.
fn sparse_cd_stride_chd(
    total_frames: u32,
    frames_per_hunk: u32,
    populated: &[(u32, [u8; DVD_SECTOR])],
    tracks: &[&str],
) -> Vec<u8> {
    use ::chd::metadata::KnownMetadata;
    use std::collections::BTreeMap;

    const HEADER_LEN: usize = 124;
    let stride = SECTOR + SUBCODE;
    let hunk_bytes = frames_per_hunk as usize * stride;
    let logical_bytes = u64::from(total_frames) * stride as u64;
    let total_hunks = total_frames.div_ceil(frames_per_hunk) as usize;

    let map_offset = HEADER_LEN as u64;
    let map_bytes = total_hunks * 4;
    let meta_offset = if tracks.is_empty() { 0 } else { map_offset + map_bytes as u64 };

    let mut out = vec![0u8; HEADER_LEN + map_bytes];
    out[0..8].copy_from_slice(b"MComprHD");
    out[8..12].copy_from_slice(&(HEADER_LEN as u32).to_be_bytes());
    out[12..16].copy_from_slice(&5u32.to_be_bytes());
    // Bytes 16..32 remain zero: uncompressed CHD v5 (compressors = 0).
    out[32..40].copy_from_slice(&logical_bytes.to_be_bytes());
    out[40..48].copy_from_slice(&map_offset.to_be_bytes());
    out[48..56].copy_from_slice(&meta_offset.to_be_bytes());
    out[56..60].copy_from_slice(&(hunk_bytes as u32).to_be_bytes());
    out[60..64].copy_from_slice(&(stride as u32).to_be_bytes());

    for (i, &text) in tracks.iter().enumerate() {
        let payload = format!("{text}\0");
        let len = payload.len();
        let entry_start = out.len();
        let next_offset = if i + 1 < tracks.len() { (entry_start + 16 + len) as u64 } else { 0 };
        out.extend_from_slice(&(KnownMetadata::CdRomTrack2 as u32).to_be_bytes());
        out.push(0x01); // METADATA_FLAG_CHECKSUM
        out.extend_from_slice(&[(len >> 16) as u8, (len >> 8) as u8, len as u8]);
        out.extend_from_slice(&next_offset.to_be_bytes());
        out.extend_from_slice(payload.as_bytes());
    }

    let mut by_hunk: BTreeMap<u32, Vec<(u32, &[u8; DVD_SECTOR])>> = BTreeMap::new();
    for (lba, data) in populated {
        by_hunk.entry(*lba / frames_per_hunk).or_default().push((*lba, data));
    }

    for (hunk_idx, entries) in by_hunk {
        let aligned = out.len().next_multiple_of(hunk_bytes).max(hunk_bytes);
        out.resize(aligned, 0);
        let block = (aligned / hunk_bytes) as u32;
        let map_pos = HEADER_LEN + hunk_idx as usize * 4;
        out[map_pos..map_pos + 4].copy_from_slice(&block.to_be_bytes());

        let hunk_start = out.len();
        out.resize(hunk_start + hunk_bytes, 0);
        let first_lba = hunk_idx * frames_per_hunk;
        for (lba, data) in entries {
            let offset = hunk_start + (lba - first_lba) as usize * stride;
            out[offset..offset + DVD_SECTOR].copy_from_slice(data);
            // Put non-zero bytes in the unused CD-stride trailer to prove user-sector reads
            // only consume bytes 0..2048 of each 2,448-byte unit.
            out[offset + DVD_SECTOR..offset + stride].fill(0x5A);
        }
    }

    out
}

#[test]
fn createcd_style_dvd_chd_opens_as_dvd_and_reads_user_sectors_and_frames() {
    let total_frames = MAX_SECTORS + 100;
    let mut sector5 = [0u8; DVD_SECTOR];
    for (i, byte) in sector5.iter_mut().enumerate() {
        *byte = ((i * 13) ^ 0xA5) as u8;
    }
    let mut pvd = [0u8; DVD_SECTOR];
    write_iso9660_pvd(&mut pvd, total_frames);

    let meta = format!(
        "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:{total_frames} PREGAP:0 PGTYPE:MODE1 PGSUB:NONE \
         POSTGAP:0"
    );
    let bytes = sparse_cd_stride_chd(total_frames, 64, &[(5, sector5), (16, pvd)], &[&meta]);

    let mut disc = Disc::from_chd_bytes(bytes).unwrap();
    assert_eq!(disc.kind(), DiscKind::DvdSingleLayer);
    assert!(disc.is_dvd());
    assert_eq!(disc.layer_break(), None);
    assert!(!disc.has_subchannel());
    assert_eq!(disc.sectors(), total_frames);
    assert_eq!(
        disc.tracks(),
        &[Track { number: 1, kind: TrackKind::Data, pause: 0, start: 0, end: total_frames }]
    );

    let mut user = [0u8; DVD_SECTOR];
    disc.read_user_sector(5, &mut user).unwrap();
    assert_eq!(user, sector5);
    disc.read_user_sector(16, &mut user).unwrap();
    assert_eq!(user, pvd);

    let mut frame = [0u8; DVD_DATA_FRAME];
    disc.read_dvd_frame(5, &mut frame).unwrap();
    assert_eq!(&frame[..4], &[0x20, 0x03, 0x00, 0x05]);
    assert_eq!(&frame[4..12], &[0u8; 8]);
    assert_eq!(&frame[12..12 + DVD_SECTOR], &sector5[..]);
    assert_eq!(&frame[12 + DVD_SECTOR..], &[0u8; 4]);

    // Reading the final valid sector succeeds; one past the end fails.
    disc.read_user_sector(total_frames - 1, &mut user).unwrap();
    assert_eq!(user, [0u8; DVD_SECTOR]);
    assert!(disc.read_user_sector(total_frames, &mut user).is_err());

    // Dual-layer detection also works for createcd-packed DVD CHDs.
    let layer1_start = 4096u32;
    let mut pvd_l0 = [0u8; DVD_SECTOR];
    write_iso9660_pvd(&mut pvd_l0, layer1_start);
    let mut pvd_l1 = [0u8; DVD_SECTOR];
    write_iso9660_pvd(&mut pvd_l1, total_frames - layer1_start);
    let dl_bytes = sparse_cd_stride_chd(
        total_frames,
        64,
        &[(16, pvd_l0), (layer1_start + 16, pvd_l1)],
        &[&meta],
    );
    let mut dl_disc = Disc::from_chd_bytes(dl_bytes).unwrap();
    assert_eq!(dl_disc.kind(), DiscKind::DvdDualLayer { layer1_start });
    assert_eq!(dl_disc.layer_break(), Some(layer1_start));
    dl_disc.read_dvd_frame(layer1_start, &mut frame).unwrap();
    assert_eq!(&frame[..4], &[0x21, 0x03, 0x00, 0x00]);

    // A normal single-track MODE1 CD CHD within MAX_SECTORS stays DiscKind::Cd.
    let cd_meta = "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:32 PREGAP:0 PGTYPE:MODE1 PGSUB:NONE \
        POSTGAP:0";
    let mut cd_pvd = [0u8; DVD_SECTOR];
    write_iso9660_pvd(&mut cd_pvd, 32);
    let cd_bytes = sparse_cd_stride_chd(32, 8, &[(16, cd_pvd)], &[cd_meta]);
    let cd_disc = Disc::from_chd_bytes(cd_bytes).unwrap();
    assert_eq!(cd_disc.kind(), DiscKind::Cd);
    assert!(!cd_disc.is_dvd());

    // Native unit_bytes == 2048 DVD CHDs continue to work identically.
    {
        use ::chd::write::{ChdWriteOptions, ChdWriter};
        let mut dvd_iso = vec![0u8; 32 * DVD_SECTOR];
        dvd_iso[5 * DVD_SECTOR..6 * DVD_SECTOR].copy_from_slice(&sector5);
        write_iso9660_pvd(&mut dvd_iso[16 * DVD_SECTOR..17 * DVD_SECTOR], 32);
        let options = ChdWriteOptions::dvd().logical_bytes(dvd_iso.len() as u64);
        let hunk_len = options.sizes().0 as usize;
        let mut writer = ChdWriter::new(Cursor::new(Vec::new()), options).unwrap();
        for chunk in dvd_iso.chunks(hunk_len) {
            writer.write_hunk(chunk).unwrap();
        }
        let native_bytes = writer.finish().unwrap().into_inner();
        let mut native_disc = Disc::from_chd_bytes(native_bytes).unwrap();
        assert_eq!(native_disc.kind(), DiscKind::DvdSingleLayer);
        assert_eq!(native_disc.sectors(), 32);
        native_disc.read_user_sector(5, &mut user).unwrap();
        assert_eq!(user, sector5);
    }
}

#[test]
fn createcd_chd_rejects_oversized_and_invalid_tracks_over_cd_limit() {
    let total_frames = MAX_SECTORS + 100;

    // 1. Oversized header logical_bytes beyond the dual-layer DVD CD-stride ceiling.
    let valid_meta = format!(
        "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:{total_frames} PREGAP:0 PGTYPE:MODE1 PGSUB:NONE \
         POSTGAP:0"
    );
    let mut too_big_header = sparse_cd_stride_chd(32, 8, &[], &[&valid_meta]);
    let over_ceiling = (u64::from(MAX_DVD_DUAL_LAYER_SECTORS) + 20_000) * (SECTOR + SUBCODE) as u64;
    too_big_header[32..40].copy_from_slice(&over_ceiling.to_be_bytes());
    let err = Disc::from_chd_bytes(too_big_header).unwrap_err();
    assert!(err.contains("longer than a disc"), "unexpected error: {err}");

    // 2. Truncated CHD whose CHT2 FRAMES exceeds logical_bytes.
    let truncated = sparse_cd_stride_chd(32, 8, &[], &[&valid_meta]);
    let err = Disc::from_chd_bytes(truncated).unwrap_err();
    assert!(err.contains("not all in the CHD"), "unexpected error: {err}");

    // 3. Multi-track CHD exceeding MAX_SECTORS must remain rejected.
    let multi_t1 = "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:300000 PREGAP:0 PGTYPE:MODE1 \
        PGSUB:NONE POSTGAP:0";
    let multi_t2 = "TRACK:2 TYPE:MODE1 SUBTYPE:NONE FRAMES:150000 PREGAP:0 PGTYPE:MODE1 \
        PGSUB:NONE POSTGAP:0";
    let multi = sparse_cd_stride_chd(450_000, 4096, &[], &[multi_t1, multi_t2]);
    let err = Disc::from_chd_bytes(multi).unwrap_err();
    assert!(err.contains("longer than a disc"), "unexpected error: {err}");

    // 4. Single-track MODE1_RAW exceeding MAX_SECTORS must be rejected.
    let raw_meta = format!(
        "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:{total_frames} PREGAP:0 PGTYPE:MODE1 \
         PGSUB:NONE POSTGAP:0"
    );
    let raw = sparse_cd_stride_chd(total_frames, 4096, &[], &[&raw_meta]);
    let err = Disc::from_chd_bytes(raw).unwrap_err();
    assert!(err.contains("longer than a disc"), "unexpected error: {err}");

    // 5. Embedded pregap or non-zero postgap on an oversized single MODE1 track must be rejected.
    let pregap_meta = format!(
        "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:{total_frames} PREGAP:150 PGTYPE:VMODE1 \
         PGSUB:NONE POSTGAP:0"
    );
    let pregap = sparse_cd_stride_chd(total_frames, 4096, &[], &[&pregap_meta]);
    let err = Disc::from_chd_bytes(pregap).unwrap_err();
    assert!(err.contains("longer than a disc"), "unexpected error: {err}");

    let postgap_meta = format!(
        "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:{total_frames} PREGAP:0 PGTYPE:MODE1 \
         PGSUB:NONE POSTGAP:10"
    );
    let postgap = sparse_cd_stride_chd(total_frames, 4096, &[], &[&postgap_meta]);
    let err = Disc::from_chd_bytes(postgap).unwrap_err();
    assert!(err.contains("longer than a disc"), "unexpected error: {err}");

    // 6. Single-track MODE1 exceeding MAX_DVD_DUAL_LAYER_SECTORS must be rejected.
    let over_dvd = MAX_DVD_DUAL_LAYER_SECTORS + 1;
    let over_dvd_meta = format!(
        "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:{over_dvd} PREGAP:0 PGTYPE:MODE1 \
         PGSUB:NONE POSTGAP:0"
    );
    let over_dvd_bytes = sparse_cd_stride_chd(over_dvd, 6500, &[], &[&over_dvd_meta]);
    let err = Disc::from_chd_bytes(over_dvd_bytes).unwrap_err();
    assert!(err.contains("longer than a disc"), "unexpected error: {err}");
}

#[test]
fn redump_gdrom_cue_anchors_high_density_area_at_lba_45000() {
    let t1 = sectors(1, 10, SECTOR);
    let t2 = sectors(2, 160, SECTOR);
    let t3 = sectors(3, 20, SECTOR);
    let t4 = sectors(4, 170, SECTOR);
    let t5 = sectors(5, 250, SECTOR);
    let sheet = "\
REM SINGLE-DENSITY AREA
FILE \"Game (Track 1).bin\" BINARY
  TRACK 01 MODE1/2352
    INDEX 01 00:00:00
FILE \"Game (Track 2).bin\" BINARY
  TRACK 02 AUDIO
    INDEX 00 00:00:00
    INDEX 01 00:02:00
REM HIGH-DENSITY AREA
FILE \"Game (Track 3).bin\" BINARY
  TRACK 03 MODE1/2352
    INDEX 01 00:00:00
FILE \"Game (Track 4).bin\" BINARY
  TRACK 04 AUDIO
    INDEX 00 00:00:00
    INDEX 01 00:02:00
FILE \"Game (Track 5).bin\" BINARY
  TRACK 05 MODE1/2352
    INDEX 00 00:00:00
    INDEX 01 00:03:00
";
    let files = [
        ("Game (Track 1).bin", t1.clone()),
        ("Game (Track 2).bin", t2.clone()),
        ("Game (Track 3).bin", t3.clone()),
        ("Game (Track 4).bin", t4.clone()),
        ("Game (Track 5).bin", t5.clone()),
    ];
    let mut disc = cue(sheet, &files).unwrap();
    assert_eq!(disc.kind(), DiscKind::GdRom);
    assert!(disc.is_gdrom());
    assert_eq!(disc.sessions().len(), 2);
    assert_eq!(
        disc.sessions()[0],
        Session { number: 1, first_track: 1, last_track: 2, start: 0, end: 170 }
    );
    assert_eq!(
        disc.sessions()[1],
        Session { number: 2, first_track: 3, last_track: 5, start: 45_000, end: 45_440 }
    );
    assert_eq!(
        places(&disc),
        [
            (1, 0, 0, 10),
            (2, 10, 160, 170),
            (3, 45_000, 45_000, 45_020),
            (4, 45_020, 45_170, 45_190),
            (5, 45_190, 45_415, 45_440),
        ]
    );
    // Unmapped SD-to-HD gap returns None / error.
    assert!(disc.track_at(20_000).is_none());
    assert!(disc.read(20_000, &mut [0; SECTOR]).is_err());
    // Track 3 sector 0 lives at LBA 45,000.
    assert_eq!(&read(&mut disc, 45_000)[..], &t3[..SECTOR]);
    // Track 5 Index 1 lives at LBA 45,415 (225 sectors into Track 5 file).
    assert_eq!(&read(&mut disc, 45_415)[..], &t5[225 * SECTOR..226 * SECTOR]);
}

#[test]
fn gdi_sheet_supports_2048_2352_quoted_names_offsets_and_hd_anchor() {
    let t1 = sectors(1, 8, 2048);
    let t2 = sectors(2, 10, SECTOR);
    let mut t3_with_offset = vec![0xEE; 512];
    let t3_body = sectors(3, 12, 2352);
    t3_with_offset.extend_from_slice(&t3_body);

    let gdi = "\u{FEFF}3\r\n\
1 0 4 2048 track01.iso 0\r\n\
2 158 0 2352 \"track 02.raw\" 0\r\n\
3 45000 4 2352 C:\\dc\\track03.bin 512\r\n";

    let files = [
        ("track01.iso", t1.clone()),
        ("track 02.raw", t2.clone()),
        ("track03.bin", t3_with_offset),
    ];
    let mut disc = Disc::from_gdi(gdi, |name| match files.iter().find(|(n, _)| *n == name) {
        Some((_, b)) => Ok(Box::new(Cursor::new(b.clone())) as Box<dyn Source>),
        None => Err(io::ErrorKind::NotFound.into()),
    })
    .unwrap();

    assert!(disc.is_gdrom());
    assert_eq!(disc.sessions().len(), 2);
    assert_eq!(places(&disc), [(1, 0, 0, 8), (2, 8, 158, 168), (3, 45_000, 45_000, 45_012)]);
    assert_eq!(disc.tracks()[0].kind, TrackKind::Data);
    assert_eq!(disc.tracks()[1].kind, TrackKind::Audio);
    assert_eq!(disc.tracks()[2].kind, TrackKind::Data);

    // 2048-byte Track 1 user data and raw synthesis.
    let mut user = [0u8; DVD_SECTOR];
    disc.read_user_sector(3, &mut user).unwrap();
    assert_eq!(&user[..], &t1[3 * 2048..4 * 2048]);
    let raw1 = read(&mut disc, 3);
    assert_eq!(raw1[15], 1);
    assert_eq!(&raw1[16..16 + 2048], &t1[3 * 2048..4 * 2048]);

    // Intra-session pregap silence before Track 2.
    assert_eq!(read(&mut disc, 50), [0; SECTOR]);
    assert_eq!(&read(&mut disc, 158)[..], &t2[..SECTOR]);

    // Track 3 at LBA 45,000 with 512-byte file offset.
    assert_eq!(&read(&mut disc, 45_000)[..], &t3_body[..SECTOR]);
    assert_eq!(&read(&mut disc, 45_011)[..], &t3_body[11 * SECTOR..12 * SECTOR]);
}

#[test]
fn gdrom_chd_chgd_metadata_anchors_track_3_at_45000_without_gap_shift() {
    use ::chd::write::{ChdWriteOptions, ChdWriter};

    let t1 = sectors(1, 6, SECTOR);
    let t2 = sectors(2, 5, SECTOR);
    let t3 = sectors(3, 10, SECTOR);
    let t4 = sectors(4, 7, SECTOR);

    let stride = SECTOR + SUBCODE;
    let mut raw_stream = Vec::new();
    for (data, is_audio) in [(&t1, false), (&t2, true), (&t3, false), (&t4, false)] {
        let payload = if is_audio { swapped(data) } else { data.clone() };
        for sec in payload.chunks(SECTOR) {
            raw_stream.extend_from_slice(sec);
            raw_stream.resize(raw_stream.len().next_multiple_of(stride), 0);
        }
        // CHD pads every track to a 4-sector boundary.
        raw_stream.resize(raw_stream.len().next_multiple_of(4 * stride), 0);
    }

    let length = raw_stream.len() as u64;
    let options = ChdWriteOptions::cd().logical_bytes(length);
    let hunk = options.sizes().0 as usize;
    raw_stream.resize(raw_stream.len().next_multiple_of(hunk), 0);
    let mut writer = ChdWriter::new(Cursor::new(Vec::new()), options).unwrap();
    for chunk in raw_stream.chunks(hunk) {
        writer.write_hunk(chunk).unwrap();
    }
    let chgd_tag = u32::from_be_bytes(*b"CHGD");
    let metas = [
        "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:6 PAD:0 PREGAP:150 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0\0",
        "TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:5 PAD:0 PREGAP:150 PGTYPE:AUDIO PGSUB:NONE POSTGAP:0\0",
        "TRACK:3 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:10 PAD:0 PREGAP:0 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0\0",
        "TRACK:4 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:7 PAD:0 PREGAP:225 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0\0",
    ];
    for m in metas {
        writer.add_metadata(chgd_tag, m.as_bytes(), true).unwrap();
    }
    let chd_bytes = writer.finish().unwrap().into_inner();

    let mut disc = Disc::from_chd_bytes(chd_bytes).unwrap();
    assert!(disc.is_gdrom());
    assert_eq!(disc.sessions().len(), 2);
    assert_eq!(
        places(&disc),
        [(1, 0, 0, 6), (2, 6, 156, 161), (3, 45_000, 45_000, 45_010), (4, 45_010, 45_235, 45_242),]
    );
    assert_eq!(&read(&mut disc, 0)[..], &t1[..SECTOR]);
    assert_eq!(&read(&mut disc, 156)[..], &t2[..SECTOR]);
    assert_eq!(&read(&mut disc, 45_000)[..], &t3[..SECTOR]);
    assert_eq!(&read(&mut disc, 45_009)[..], &t3[9 * SECTOR..10 * SECTOR]);
    assert_eq!(read(&mut disc, 45_015), [0; SECTOR]);
    assert_eq!(&read(&mut disc, 45_235)[..], &t4[..SECTOR]);
}

/// `(mode, sector_size_code, start_lba, pregap_sectors, data_bytes)` for synthetic `.cdi` tests.
type CdiTestTrack = (u32, u32, u32, u32, Vec<u8>);

/// Builds a synthetic DiscJuggler `.cdi` (v2.0, v3.0, or v3.5) image for unit testing.
fn build_synthetic_cdi(version: u32, sessions: &[&[CdiTestTrack]]) -> Vec<u8> {
    // Each track tuple: (mode, sector_size_code, start_lba, pregap_sectors, data_bytes)
    let mut out = Vec::new();
    for sess in sessions {
        for &(_, ss_code, _, pregap, ref data) in *sess {
            let stride: usize = match ss_code {
                0 => 2048,
                1 => MODE2_2336,
                2 => SECTOR,
                _ => SECTOR + SUBCODE,
            };
            out.extend(std::iter::repeat_n(0u8, pregap as usize * stride));
            out.extend_from_slice(data);
        }
    }

    let header_start = out.len();
    let mut hdr = Vec::new();
    hdr.extend_from_slice(&(sessions.len() as u16).to_le_bytes());
    let mark: [u8; 10] = [0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF];
    for sess in sessions {
        hdr.extend_from_slice(&(sess.len() as u16).to_le_bytes());
        for &(mode, ss_code, start_lba, pregap, ref data) in *sess {
            let stride: usize = match ss_code {
                0 => 2048,
                1 => MODE2_2336,
                2 => SECTOR,
                _ => SECTOR + SUBCODE,
            };
            let length = (data.len() / stride) as u32;
            let total_length = pregap + length;

            hdr.extend_from_slice(&0u32.to_le_bytes()); // temp == 0
            hdr.extend_from_slice(&mark);
            hdr.extend_from_slice(&mark);
            hdr.extend_from_slice(&[0u8; 4]);
            hdr.push(4); // filename len
            hdr.extend_from_slice(b"t.cd");
            hdr.extend_from_slice(&[0u8; 11 + 4 + 4]);
            hdr.extend_from_slice(&0u32.to_le_bytes()); // no cd-text
            hdr.extend_from_slice(&[0u8; 2]);
            hdr.extend_from_slice(&pregap.to_le_bytes());
            hdr.extend_from_slice(&length.to_le_bytes());
            hdr.extend_from_slice(&[0u8; 6]);
            hdr.extend_from_slice(&mode.to_le_bytes());
            hdr.extend_from_slice(&[0u8; 12]);
            hdr.extend_from_slice(&start_lba.to_le_bytes());
            hdr.extend_from_slice(&total_length.to_le_bytes());
            hdr.extend_from_slice(&[0u8; 16]);
            hdr.extend_from_slice(&ss_code.to_le_bytes());
            hdr.extend_from_slice(&[0u8; 29]);
            if version != 0x8000_0004 {
                hdr.extend_from_slice(&[0u8; 5]);
                hdr.extend_from_slice(&0u32.to_le_bytes());
            }
        }
        let trailer = if version == 0x8000_0004 { 12 } else { 13 };
        hdr.extend(std::iter::repeat_n(0u8, trailer));
    }

    out.extend_from_slice(&hdr);
    let offset_field =
        if version == 0x8000_0006 { (hdr.len() + 8) as u32 } else { header_start as u32 };
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&offset_field.to_le_bytes());
    out
}

#[test]
fn cdi_v2_v3_v35_multisession_and_mode2_2336_sectors_parse_and_read() {
    let audio_s1 = sectors(1, 4, SECTOR);
    let mut mode2_s2 = vec![0u8; 6 * MODE2_2336];
    for s in 0..6 {
        // 8-byte XA subheader + 2048-byte user data + 280-byte ECC
        let base = s * MODE2_2336;
        mode2_s2[base..base + 8].copy_from_slice(&[0, 0, 8, 0, 0, 0, 8, 0]);
        for i in 0..DVD_SECTOR {
            mode2_s2[base + 8 + i] = ((s * 17 + i) & 0xFF) as u8;
        }
    }

    for version in [0x8000_0004u32, 0x8000_0005, 0x8000_0006] {
        let bytes = build_synthetic_cdi(
            version,
            &[&[(0, 2, 0, 2, audio_s1.clone())], &[(2, 1, 11_702, 2, mode2_s2.clone())]],
        );
        let mut disc = Disc::from_cdi_bytes(bytes).unwrap();
        assert_eq!(disc.kind(), DiscKind::Cd);
        assert_eq!(disc.sessions().len(), 2);
        assert_eq!(disc.sessions()[0].start, 0);
        assert_eq!(disc.sessions()[1].start, 11_702);
        assert_eq!(places(&disc), [(1, 0, 0, 4), (2, 11_702, 11_702, 11_708)]);

        // Session 1 audio sector 1.
        assert_eq!(&read(&mut disc, 1)[..], &audio_s1[SECTOR..2 * SECTOR]);

        // Session 2 Mode 2 2336 user sector and synthesized raw 2352 sector.
        let mut user = [0u8; DVD_SECTOR];
        disc.read_user_sector(11_705, &mut user).unwrap();
        assert_eq!(&user[..], &mode2_s2[3 * MODE2_2336 + 8..3 * MODE2_2336 + 8 + DVD_SECTOR]);

        let raw = read(&mut disc, 11_705);
        assert_eq!(raw[0], 0);
        assert_eq!(&raw[1..11], &[0xFF; 10]);
        assert_eq!(raw[11], 0);
        assert_eq!(raw[15], 2);
        assert_eq!(&raw[16..16 + MODE2_2336], &mode2_s2[3 * MODE2_2336..4 * MODE2_2336]);
    }

    // Invalid CDI footer errors cleanly.
    assert!(Disc::from_cdi_bytes(vec![0u8; 32]).is_err());
    assert!(Disc::from_cdi_bytes(vec![0u8; 4]).is_err());
}

#[test]
fn chd_gdrom_mode1_2048_and_cht2_redump_cue_promotion_work() {
    // 1. CHGD with 2048-byte MODE1 tracks (standard TOSEC .gdi -> chdman createcd) + AUDIO swap.
    use ::chd::write::{ChdWriteOptions, ChdWriter};

    let mut t1_user = [0u8; DVD_SECTOR];
    t1_user[0..15].copy_from_slice(b"SEGA SEGAKATANA");
    let mut t3_user = [0u8; DVD_SECTOR];
    t3_user[0..15].copy_from_slice(b"SEGA SEGAKATANA");
    t3_user[16..24].copy_from_slice(b"GD-HD-OK");

    let stride = SECTOR + SUBCODE;
    let mut raw = Vec::new();
    // Track 1: 4 frames (2048-byte MODE1 at unit offset 0..2048).
    for i in 0..4u8 {
        let mut unit = vec![0u8; stride];
        if i == 0 {
            unit[..DVD_SECTOR].copy_from_slice(&t1_user);
        }
        raw.extend_from_slice(&unit);
    }
    // Track 2: 4 frames AUDIO (big-endian in CHD -> byte-swapped back to LE on read).
    for _ in 0..4 {
        let mut unit = vec![0u8; stride];
        unit[0] = 0x12;
        unit[1] = 0x34;
        raw.extend_from_slice(&unit);
    }
    // Track 3: 4 frames (2048-byte MODE1 at unit offset 0..2048).
    for i in 0..4u8 {
        let mut unit = vec![0u8; stride];
        if i == 0 {
            unit[..DVD_SECTOR].copy_from_slice(&t3_user);
        }
        raw.extend_from_slice(&unit);
    }

    let options = ChdWriteOptions::cd().logical_bytes(raw.len() as u64);
    let hunk_bytes = options.sizes().0 as usize;
    raw.resize(raw.len().next_multiple_of(hunk_bytes), 0);
    let mut writer = ChdWriter::new(Cursor::new(Vec::new()), options).unwrap();
    for chunk in raw.chunks(hunk_bytes) {
        writer.write_hunk(chunk).unwrap();
    }
    let chgd_tag = u32::from_be_bytes(*b"CHGD");
    for m in [
        "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:4 PAD:0 PREGAP:0 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0\0",
        "TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:4 PAD:0 PREGAP:150 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0\0",
        "TRACK:3 TYPE:MODE1 SUBTYPE:NONE FRAMES:4 PAD:0 PREGAP:0 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0\0",
    ] {
        writer.add_metadata(chgd_tag, m.as_bytes(), true).unwrap();
    }
    let mut disc = Disc::from_chd_bytes(writer.finish().unwrap().into_inner()).unwrap();
    assert!(disc.is_gdrom());
    assert_eq!(disc.sessions().len(), 2);
    let mut out = [0u8; DVD_SECTOR];
    disc.read_user_sector(45_000, &mut out).unwrap();
    assert_eq!(&out[..24], &t3_user[..24]);
    let audio = read(&mut disc, 154);
    assert_eq!(&audio[..2], &[0x34, 0x12]);

    // 2. Redump Dreamcast .cue packed as CHT2 (> MAX_SECTORS with SEGA SEGAKATANA at Track 3).
    // Track 1: 450 frames (padded to 452), Track 2: 706 frames (padded to 708), Track 3: 504,150.
    let t3_hunk_frame = 452 + 708;
    let total_frames = t3_hunk_frame + 504_150;
    let cht2_bytes = sparse_cd_stride_chd(
        total_frames,
        8,
        &[(t3_hunk_frame, t3_user)],
        &[
            "TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:450 PREGAP:0 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0",
            "TRACK:2 TYPE:AUDIO SUBTYPE:NONE FRAMES:706 PREGAP:150 PGTYPE:VAUDIO PGSUB:NONE POSTGAP:0",
            "TRACK:3 TYPE:MODE1 SUBTYPE:NONE FRAMES:504150 PREGAP:0 PGTYPE:MODE1 PGSUB:NONE POSTGAP:0",
        ],
    );
    let mut disc2 = Disc::from_chd_bytes(cht2_bytes).unwrap();
    assert!(disc2.is_gdrom());
    assert_eq!(disc2.sessions().len(), 2);
    assert_eq!(disc2.tracks()[2].start, GD_HD_START_LBA);
    disc2.read_user_sector(GD_HD_START_LBA, &mut out).unwrap();
    assert_eq!(&out[..24], &t3_user[..24]);
}
