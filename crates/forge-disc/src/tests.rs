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
