use std::io::Cursor;

use forge_disc::{Disc, SECTOR, Source};
use forge_state::{StateIo, Stateful};

use crate::cdrom::{AudioStatus, CdRom, Timing};
use crate::{Phase, Target, message, sense, status};

const SHEET: &str = r#"FILE "data.iso" BINARY
  TRACK 01 MODE1/2048
    INDEX 01 00:00:00
FILE "one.bin" BINARY
  TRACK 02 AUDIO
    INDEX 00 00:00:00
    INDEX 01 00:00:10
FILE "two.bin" BINARY
  TRACK 03 AUDIO
    INDEX 01 00:00:00
"#;

/// Track 1: 20 data sectors, each byte its sector's number. Tracks 2 and 3: audio of 40 and 30
/// sectors, track 2 with a 10-sector pause in its file, each sample its sector and place.
fn disc() -> Disc {
    let data: Vec<u8> = (0..20u8).flat_map(|n| [n; 2048]).collect();
    let audio = |first: u32, count: u32| -> Vec<u8> {
        (first..first + count)
            .flat_map(|sector| {
                (0..SECTOR as u32 / 4).flat_map(move |i| {
                    let left = (sector * 1000 + i) as i16;
                    let right = -left;
                    [left.to_le_bytes(), right.to_le_bytes()].concat()
                })
            })
            .collect()
    };
    let files = [("data.iso", data), ("one.bin", audio(20, 40)), ("two.bin", audio(60, 30))];
    Disc::from_cue(SHEET, |name| {
        let (_, bytes) = files.iter().find(|(n, _)| *n == name).expect("a file");
        Ok(Box::new(Cursor::new(bytes.clone())) as Box<dyn Source>)
    })
    .unwrap()
}

fn drive() -> CdRom {
    CdRom::new(Some(disc())).with_unit_attention(false)
}

/// A whole command as an initiator runs it: its status and the data it sent.
fn command(target: &mut impl Target, cdb: &[u8], out: &[u8]) -> (u8, Vec<u8>) {
    assert!(target.select(false));
    assert_eq!(target.phase(), Phase::Command);
    assert_eq!(target.write_bytes(cdb), cdb.len(), "the target takes the whole CDB");
    let mut data = Vec::new();
    if target.phase() == Phase::DataOut {
        assert_eq!(target.write_bytes(out), out.len());
    }
    while target.phase() == Phase::DataIn {
        let mut block = [0u8; 700];
        let n = target.read_bytes(&mut block);
        data.extend_from_slice(&block[..n]);
    }
    assert_eq!(target.phase(), Phase::Status);
    let status = target.read_byte();
    assert_eq!(target.phase(), Phase::MessageIn);
    assert_eq!(target.read_byte(), message::COMMAND_COMPLETE);
    assert_eq!(target.phase(), Phase::BusFree);
    (status, data)
}

fn sense_of(target: &mut CdRom) -> [u8; 3] {
    let (st, data) = command(target, &[0x03, 0, 0, 0, 18, 0], &[]);
    assert_eq!(st, status::GOOD);
    [data[2], data[12], data[13]]
}

#[test]
fn the_first_command_after_power_on_reports_unit_attention_once() {
    let mut drive = CdRom::new(Some(disc()));
    assert_eq!(command(&mut drive, &[0; 6], &[]).0, status::CHECK_CONDITION);
    assert_eq!(sense_of(&mut drive), [sense::UNIT_ATTENTION, 0x29, 0]);
    assert_eq!(sense_of(&mut drive), [sense::NO_SENSE, 0, 0], "sense is cleared once read");
    assert_eq!(command(&mut drive, &[0; 6], &[]).0, status::GOOD);
    // REQUEST SENSE right after it: the unit attention.
    let mut fresh = CdRom::new(Some(disc()));
    assert_eq!(sense_of(&mut fresh), [sense::UNIT_ATTENTION, 0x29, 0]);
    assert_eq!(command(&mut fresh, &[0; 6], &[]).0, status::GOOD);
    fresh.bus_reset();
    assert_eq!(command(&mut fresh, &[0; 6], &[]).0, status::CHECK_CONDITION);
}

#[test]
fn inquiry_says_a_removable_cd_rom_and_a_board_can_replace_its_names() {
    let mut drive = drive();
    let (st, data) = command(&mut drive, &[0x12, 0, 0, 0, 36, 0], &[]);
    assert_eq!(st, status::GOOD);
    assert_eq!(&data[..4], &[0x05, 0x80, 0x02, 0x02]);
    assert_eq!(&data[8..13], b"FORGE");
    let mut names = [b' '; 36];
    names[..8].copy_from_slice(&[5, 0x80, 2, 2, 31, 0, 0, 0]);
    names[8..15].copy_from_slice(b"TOSHIBA");
    drive.set_inquiry(names);
    assert_eq!(&command(&mut drive, &[0x12, 0, 0, 0, 16, 0], &[]).1[8..15], b"TOSHIBA");
    // Logical unit 1 is not there.
    assert_eq!(command(&mut drive, &[0x12, 0x20, 0, 0, 36, 0], &[]).1[0], 0x7F);
    assert_eq!(command(&mut drive, &[0x00, 0x20, 0, 0, 0, 0], &[]).0, status::CHECK_CONDITION);
}

#[test]
fn reads_send_the_data_tracks_blocks_in_any_block_size_mode_select_sets() {
    let mut drive = drive();
    let (st, data) = command(&mut drive, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
    assert_eq!(st, status::GOOD);
    assert_eq!(data, [0, 0, 0, 89, 0, 0, 0x08, 0x00]);
    let (st, data) = command(&mut drive, &[0x28, 0, 0, 0, 0, 3, 0, 0, 2, 0], &[]);
    assert_eq!(st, status::GOOD);
    assert_eq!(data.len(), 4096);
    assert_eq!((data[0], data[4095]), (3, 4));
    assert_eq!(command(&mut drive, &[0x08, 0, 0, 7, 1, 0], &[]).1[100], 7);
    // An audio track's sectors are not 2,048-byte data.
    let (st, _) = command(&mut drive, &[0x28, 0, 0, 0, 0, 30, 0, 0, 1, 0], &[]);
    assert_eq!(st, status::CHECK_CONDITION);
    assert_eq!(sense_of(&mut drive), [sense::ILLEGAL_REQUEST, 0x64, 0]);
    // 512-byte blocks: block 9 is the second quarter of sector 2.
    let select = [0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0x02, 0x00];
    assert_eq!(command(&mut drive, &[0x15, 0x10, 0, 0, 12, 0], &select).0, status::GOOD);
    let (_, block) = command(&mut drive, &[0x08, 0, 0, 9, 1, 0], &[]);
    assert_eq!((block.len(), block[0]), (512, 2));
    assert_eq!(&command(&mut drive, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]).1[4..], [0, 0, 2, 0]);
    // Past the end.
    assert_eq!(
        command(&mut drive, &[0x28, 0, 0, 0, 0x10, 0, 0, 0, 1, 0], &[]).0,
        status::CHECK_CONDITION
    );
    assert_eq!(sense_of(&mut drive), [sense::ILLEGAL_REQUEST, 0x21, 0]);
}

#[test]
fn read_toc_lists_each_track_and_the_lead_out_as_lbas_or_msf() {
    let mut drive = drive();
    let (st, toc) = command(&mut drive, &[0x43, 0, 0, 0, 0, 0, 0, 0x03, 0x24, 0], &[]);
    assert_eq!(st, status::GOOD);
    assert_eq!(&toc[..4], &[0, 34, 1, 3]);
    assert_eq!(&toc[4..12], &[0, 0x14, 1, 0, 0, 0, 0, 0]);
    assert_eq!(&toc[12..20], &[0, 0x10, 2, 0, 0, 0, 0, 30]);
    assert_eq!(&toc[20..28], &[0, 0x10, 3, 0, 0, 0, 0, 60]);
    assert_eq!(&toc[28..36], &[0, 0x10, 0xAA, 0, 0, 0, 0, 90]);
    let (_, msf) = command(&mut drive, &[0x43, 2, 0, 0, 0, 0, 3, 0, 12, 0], &[]);
    // Track 3 at LBA 60 is 00:02:60 with the first two seconds.
    assert_eq!(&msf[4..12], &[0, 0x10, 3, 0, 0, 0, 2, 60]);
    assert_eq!(
        command(&mut drive, &[0x43, 0, 0, 0, 0, 0, 9, 0, 12, 0], &[]).0,
        status::CHECK_CONDITION
    );
}

/// The samples of `count` stereo frames from sector `sector`, place `at`.
fn expected(sector: u32, at: u32, count: u32) -> Vec<i16> {
    (at..at + count)
        .flat_map(|i| {
            let left = (sector * 1000 + i) as i16;
            [left, -left]
        })
        .collect()
}

#[test]
fn play_audio_msf_plays_the_tracks_samples_and_ends_completed() {
    let mut drive = drive();
    // 00:02:30 to 00:02:32: LBA 30 and 31, the first two sectors of track 2's index 1.
    let (st, _) = command(&mut drive, &[0x47, 0, 0, 0, 2, 30, 0, 2, 32, 0], &[]);
    assert_eq!(st, status::GOOD);
    assert_eq!(drive.audio_status(), AudioStatus::Playing);
    let mut out = vec![0i16; 2 * 600];
    drive.render(&mut out);
    assert_eq!(out[..1176], expected(30, 0, 588)[..]);
    assert_eq!(out[1176..], expected(31, 0, 12)[..]);
    let (_, sub) = command(&mut drive, &[0x42, 0, 0x40, 1, 0, 0, 0, 0, 16, 0], &[]);
    assert_eq!(&sub[..4], &[0, 0x11, 0, 12]);
    assert_eq!(&sub[4..8], &[1, 0x10, 2, 1]);
    assert_eq!(&sub[8..16], &[0, 0, 0, 31, 0, 0, 0, 1]);
    let mut rest = vec![1i16; 2 * 600];
    drive.render(&mut rest);
    assert_eq!(rest[..1152], expected(31, 12, 576)[..]);
    assert!(rest[1152..].iter().all(|&s| s == 0), "silence after the end");
    assert_eq!(drive.audio_status(), AudioStatus::Completed);
    let (_, sub) = command(&mut drive, &[0x42, 0, 0, 1, 0, 0, 0, 0, 4, 0], &[]);
    assert_eq!(sub[1], 0x13, "completed is reported once");
    let (_, sub) = command(&mut drive, &[0x42, 0, 0, 1, 0, 0, 0, 0, 4, 0], &[]);
    assert_eq!(sub[1], 0x15);
}

#[test]
fn play_track_index_pause_and_resume_and_what_is_refused() {
    let mut drive = drive();
    let (st, _) = command(&mut drive, &[0x48, 0, 0, 0, 3, 1, 0, 3, 1, 0], &[]);
    assert_eq!(st, status::GOOD);
    assert_eq!(drive.audio_position(), 60);
    let pause = [0x4B, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let resume = [0x4B, 0, 0, 0, 0, 0, 0, 0, 1, 0];
    assert_eq!(command(&mut drive, &pause, &[]).0, status::GOOD);
    let mut out = vec![5i16; 40];
    drive.render(&mut out);
    assert!(out.iter().all(|&s| s == 0), "paused is silent");
    assert_eq!(command(&mut drive, &resume, &[]).0, status::GOOD);
    drive.render(&mut out);
    assert_eq!(out, expected(60, 0, 20));
    // Stop, then pausing has nothing to pause.
    assert_eq!(command(&mut drive, &[0x1B, 0, 0, 0, 0, 0], &[]).0, status::GOOD);
    assert_eq!(command(&mut drive, &pause, &[]).0, status::CHECK_CONDITION);
    assert_eq!(sense_of(&mut drive), [sense::ILLEGAL_REQUEST, 0x2C, 0]);
    // The data track is not played.
    assert_eq!(
        command(&mut drive, &[0x45, 0, 0, 0, 0, 0, 0, 0, 5, 0], &[]).0,
        status::CHECK_CONDITION
    );
    assert_eq!(sense_of(&mut drive), [sense::ILLEGAL_REQUEST, 0x64, 0]);
    // A length of 0 plays nothing and is no error.
    assert_eq!(command(&mut drive, &[0x45, 0, 0, 0, 0, 40, 0, 0, 0, 0], &[]).0, status::GOOD);
    assert_eq!(drive.audio_status(), AudioStatus::None);
    // An unknown command.
    assert_eq!(
        command(&mut drive, &[0x2E, 0, 0, 0, 0, 0, 0, 0, 1, 0], &[]).0,
        status::CHECK_CONDITION
    );
    assert_eq!(sense_of(&mut drive), [sense::ILLEGAL_REQUEST, 0x20, 0]);
}

#[test]
fn the_audio_control_page_sets_which_channel_each_output_takes_and_its_volume() {
    let mut drive = drive();
    let (_, page) = command(&mut drive, &[0x1A, 0x08, 0x0E, 0, 24, 0], &[]);
    assert_eq!(page.len(), 20);
    assert_eq!(&page[4..6], &[0x0E, 0x0E]);
    assert_eq!(&page[12..16], &[1, 0xFF, 2, 0xFF]);
    // Both outputs take the right channel, the left at half volume.
    let mut select = vec![0, 0, 0, 0];
    let mut p = [0u8; 16];
    p[..2].copy_from_slice(&[0x0E, 0x0E]);
    p[8..12].copy_from_slice(&[2, 0x80, 2, 0xFF]);
    select.extend_from_slice(&p);
    assert_eq!(command(&mut drive, &[0x15, 0x10, 0, 0, 20, 0], &select).0, status::GOOD);
    command(&mut drive, &[0x45, 0, 0, 0, 0, 40, 0, 0, 1, 0], &[]);
    let mut out = [0i16; 4];
    drive.render(&mut out);
    let right = -((40 * 1000) as i16);
    assert_eq!(out[..2], [(i32::from(right) * 0x80 / 255) as i16, right]);
}

#[test]
fn messages_out_identify_the_unit_and_a_message_it_does_not_know_is_rejected() {
    let mut drive = drive();
    assert!(drive.select(true));
    assert_eq!(drive.phase(), Phase::MessageOut);
    drive.write_byte(0x80);
    assert_eq!(drive.phase(), Phase::MessageOut, "ATN is still asserted");
    drive.set_atn(false);
    assert_eq!(drive.phase(), Phase::Command);
    drive.write_bytes(&[0, 0, 0, 0, 0, 0]);
    assert_eq!(drive.read_byte(), status::GOOD);
    assert_eq!(drive.read_byte(), message::COMMAND_COMPLETE);
    // Synchronous data transfer request: refused, then the command follows.
    assert!(drive.select(true));
    drive.write_bytes(&[0x80, 0x01, 0x03, 0x01, 0x19, 0x08]);
    drive.set_atn(false);
    assert_eq!(drive.phase(), Phase::MessageIn);
    assert_eq!(drive.read_byte(), message::MESSAGE_REJECT);
    assert_eq!(drive.phase(), Phase::Command);
    assert!(!drive.select(false), "a busy target does not answer another selection");
    drive.bus_reset();
    assert_eq!(drive.phase(), Phase::BusFree);
}

#[test]
fn with_timing_the_drive_holds_req_off_while_it_works() {
    let mut drive = drive().with_timing(Timing { command: 50 });
    assert!(drive.select(false));
    drive.write_bytes(&[0x12, 0, 0, 0, 36, 0]);
    assert_eq!(drive.phase(), Phase::Command);
    assert!(!drive.req());
    assert_eq!(drive.busy_ticks(), 50);
    drive.advance(49);
    assert!(!drive.req());
    drive.advance(1);
    assert_eq!(drive.phase(), Phase::DataIn);
    assert_eq!(drive.data(), 0x05);
}

#[test]
fn without_a_disc_the_drive_is_not_ready() {
    let mut drive = CdRom::new(None).with_unit_attention(false);
    assert_eq!(command(&mut drive, &[0; 6], &[]).0, status::CHECK_CONDITION);
    assert_eq!(sense_of(&mut drive), [sense::NOT_READY, 0x3A, 0]);
    assert_eq!(command(&mut drive, &[0x12, 0, 0, 0, 36, 0], &[]).0, status::GOOD);
}

#[test]
fn a_saved_drive_goes_on_playing_and_transferring_the_same() {
    let mut a = drive();
    command(&mut a, &[0x45, 0, 0, 0, 0, 40, 0, 0, 10, 0], &[]);
    let mut out = vec![0i16; 2 * 1000];
    a.render(&mut out);
    assert!(a.select(false));
    a.write_bytes(&[0x28, 0, 0, 0, 0, 2, 0, 0, 1, 0]);
    let mut first = [0u8; 100];
    a.read_bytes(&mut first);
    let mut io = StateIo::save();
    a.state(&mut io);
    let mut b = drive();
    let mut io = StateIo::load(io.into_bytes());
    b.state(&mut io);
    assert!(io.failed().is_none());
    let (mut x, mut y) = ([0u8; 4000], [0u8; 4000]);
    assert_eq!(a.read_bytes(&mut x), b.read_bytes(&mut y));
    assert_eq!(x, y);
    let (mut sa, mut sb) = (vec![0i16; 3000], vec![0i16; 3000]);
    a.render(&mut sa);
    b.render(&mut sb);
    assert_eq!(sa, sb);
    assert!(sa.iter().any(|&s| s != 0));
}

#[test]
fn the_saved_layout_of_the_drive_is_stable() {
    let mut drive = drive();
    let mut probe = StateIo::probe();
    drive.state(&mut probe);
    assert_eq!(probe.shape(), "SCCDv1{1,1,8,12,1,1,blob,8,1,blob,blob,1,3,1,4,8,1,4,4,2,2,2,}");
}

/// A real CD's CHD, read through the drive as a controller reads it: the path is in
/// `FORGE_TEST_CD_CHD` (such as a CPS-3 game's `jojo/cap-jjk-3.chd`). Without it the test passes
/// and says so.
#[test]
fn a_real_cd_chd_is_read_through_the_drive_as_the_disc_has_it() {
    let Some(path) = std::env::var_os("FORGE_TEST_CD_CHD") else {
        eprintln!("FORGE_TEST_CD_CHD is not set: no real CD was read");
        return;
    };
    let path = std::path::Path::new(&path);
    let mut direct = Disc::open(path).unwrap();
    let mut drive = CdRom::new(Some(Disc::open(path).unwrap()));
    // Power on: UNIT ATTENTION, then ready.
    assert_eq!(command(&mut drive, &[0; 6], &[]).0, status::CHECK_CONDITION);
    assert_eq!(sense_of(&mut drive)[..2], [sense::UNIT_ATTENTION, 0x29]);
    assert_eq!(command(&mut drive, &[0; 6], &[]).0, status::GOOD);
    let (_, inquiry) = command(&mut drive, &[0x12, 0, 0, 0, 36, 0], &[]);
    assert_eq!(inquiry[0], 0x05);
    let (_, capacity) = command(&mut drive, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
    let last = u32::from_be_bytes(capacity[..4].try_into().unwrap());
    assert_eq!(last + 1, direct.sectors());
    let (_, toc) = command(&mut drive, &[0x43, 0, 0, 0, 0, 0, 0, 0x03, 0x24, 0], &[]);
    let tracks = direct.tracks().to_vec();
    assert_eq!((toc[2], toc[3]), (tracks[0].number, tracks[tracks.len() - 1].number));
    let lead_out = 4 + 8 * tracks.len();
    assert_eq!(toc[lead_out + 2], 0xAA);
    assert_eq!(u32::from_be_bytes(toc[lead_out + 4..lead_out + 8].try_into().unwrap()), last + 1);
    // Every data sector, 16 at a time by READ(10).
    let data = tracks.iter().filter(|t| t.kind == forge_disc::TrackKind::Data);
    let mut user = [0u8; 2048];
    for track in data {
        let mut lba = track.start;
        while lba < track.end {
            let count = (track.end - lba).min(16);
            let [_, _, hi, lo] = count.to_be_bytes();
            let [a, b, c, d] = lba.to_be_bytes();
            let (st, got) = command(&mut drive, &[0x28, 0, a, b, c, d, 0, hi, lo, 0], &[]);
            assert_eq!(st, status::GOOD, "READ(10) at {lba}");
            for (i, block) in got.chunks(2048).enumerate() {
                direct.read_user_sector(lba + i as u32, &mut user).unwrap();
                assert_eq!(block, user, "sector {}", lba + i as u32);
            }
            lba += count;
        }
    }
}
