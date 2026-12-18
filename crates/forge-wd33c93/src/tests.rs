use super::*;

/// A stub target at ID 1: INQUIRY answers 36 bytes, TEST UNIT READY a CHECK CONDITION,
/// READ(10) its block numbers as data, WRITE(10) keeps what it is sent.
#[derive(Default)]
struct Stub {
    written: Vec<u8>,
    luns: Vec<u8>,
}

impl ScsiBus for Stub {
    fn select(&mut self, id: u8) -> bool {
        id == 1
    }
    fn command(&mut self, _id: u8, lun: u8, cdb: &[u8]) -> Reply {
        self.luns.push(lun);
        match cdb[0] {
            0x12 => Reply::DataIn((0..36).collect(), 0),
            0x00 => Reply::Status(0x02),
            0x28 => {
                let blocks = u16::from_be_bytes([cdb[7], cdb[8]]) as usize;
                Reply::DataIn((0..blocks * 4).map(|i| i as u8).collect(), 0)
            }
            0x2A => Reply::DataOut(u16::from_be_bytes([cdb[7], cdb[8]]) as usize * 4),
            _ => Reply::Status(0x02),
        }
    }
    fn data_out(&mut self, _id: u8, _lun: u8, _cdb: &[u8], data: &[u8]) -> u8 {
        self.written.extend_from_slice(data);
        0
    }
}

fn set(c: &mut Wd33c93, bus: &mut dyn ScsiBus, r: u8, v: u8) {
    c.write(false, r, bus);
    c.write(true, v, bus);
}

fn get(c: &mut Wd33c93, bus: &mut dyn ScsiBus, r: u8) -> u8 {
    c.write(false, r, bus);
    c.read(true, bus)
}

fn status(c: &mut Wd33c93, bus: &mut dyn ScsiBus) -> u8 {
    assert!(c.aux_status() & aux::INT != 0, "no interrupt pending");
    get(c, bus, reg::SCSI_STATUS)
}

fn reset(c: &mut Wd33c93, bus: &mut dyn ScsiBus, own: u8) {
    status(c, bus); // the power-on interrupt
    set(c, bus, reg::OWN_ID, own);
    set(c, bus, reg::COMMAND, 0x00);
}

/// Loads `cdb` into the CDB registers with one auto-incrementing run (6.2.2).
fn load_cdb(c: &mut Wd33c93, bus: &mut dyn ScsiBus, cdb: &[u8]) {
    c.write(false, reg::CDB1, bus);
    for &b in cdb {
        c.write(true, b, bus);
    }
}

fn set_count(c: &mut Wd33c93, bus: &mut dyn ScsiBus, n: u32) {
    let b = n.to_be_bytes();
    c.write(false, reg::COUNT_MSB, bus);
    c.write(true, b[1], bus);
    c.write(true, b[2], bus);
    c.write(true, b[3], bus);
}

fn read_polled(c: &mut Wd33c93, bus: &mut dyn ScsiBus) -> Vec<u8> {
    let mut out = Vec::new();
    while c.aux_status() & aux::DBR != 0 {
        c.write(false, reg::DATA, bus);
        out.push(c.read(true, bus));
    }
    out
}

#[test]
fn reset_reports_advanced_mode() {
    let mut bus = EmptyBus;
    let mut c = Wd33c93::new();
    assert_eq!(c.aux_status() & aux::INT, aux::INT);
    reset(&mut c, &mut bus, 0x08 | 7);
    assert_eq!(status(&mut c, &mut bus), 0x01);
    set(&mut c, &mut bus, reg::OWN_ID, 7);
    set(&mut c, &mut bus, reg::COMMAND, 0x00);
    assert_eq!(status(&mut c, &mut bus), 0x00);
    assert_eq!(c.aux_status() & aux::INT, 0);
}

#[test]
fn select_and_transfer_times_out_on_an_empty_bus() {
    let mut bus = EmptyBus;
    let mut c = Wd33c93::new();
    reset(&mut c, &mut bus, 7);
    status(&mut c, &mut bus);
    load_cdb(&mut c, &mut bus, &[0x12, 0, 0, 0, 36, 0]);
    set(&mut c, &mut bus, reg::DEST_ID, 1);
    set(&mut c, &mut bus, reg::COMMAND, 0x08);
    assert_eq!(status(&mut c, &mut bus), 0x42);
    assert_eq!(get(&mut c, &mut bus, reg::COMMAND_PHASE), 0x00);
}

#[test]
fn select_and_transfer_reads_data_by_polling() {
    let mut bus = Stub::default();
    let mut c = Wd33c93::new();
    reset(&mut c, &mut bus, 0x08 | 7);
    status(&mut c, &mut bus);
    load_cdb(&mut c, &mut bus, &[0x12, 0, 0, 0, 36, 0]);
    set(&mut c, &mut bus, reg::TARGET_LUN, 0);
    set_count(&mut c, &mut bus, 36);
    set(&mut c, &mut bus, reg::DEST_ID, 0x40 | 1);
    set(&mut c, &mut bus, reg::COMMAND, 0x08);
    assert_eq!(c.aux_status() & (aux::BSY | aux::DBR), aux::BSY | aux::DBR);
    let data = read_polled(&mut c, &mut bus);
    assert_eq!(data, (0..36).collect::<Vec<u8>>());
    assert_eq!(status(&mut c, &mut bus), 0x16);
    assert_eq!(get(&mut c, &mut bus, reg::COMMAND_PHASE), 0x60);
    assert_eq!(get(&mut c, &mut bus, reg::TARGET_LUN), 0x00);
    assert_eq!(c.aux_status() & aux::BSY, 0);
    assert_eq!(status(&mut c, &mut bus), 0x85);
}

#[test]
fn select_and_transfer_without_data_keeps_the_status_byte() {
    let mut bus = Stub::default();
    let mut c = Wd33c93::new();
    reset(&mut c, &mut bus, 7);
    status(&mut c, &mut bus);
    load_cdb(&mut c, &mut bus, &[0x00, 0, 0, 0, 0, 0]);
    set(&mut c, &mut bus, reg::DEST_ID, 1);
    set(&mut c, &mut bus, reg::COMMAND, 0x09);
    assert_eq!(status(&mut c, &mut bus), 0x16);
    assert_eq!(get(&mut c, &mut bus, reg::TARGET_LUN), 0x02);
    assert_eq!(status(&mut c, &mut bus), 0x85);
}

#[test]
fn a_short_count_ends_in_unexpected_phase_then_transfer_info_finishes() {
    let mut bus = Stub::default();
    let mut c = Wd33c93::new();
    reset(&mut c, &mut bus, 7);
    status(&mut c, &mut bus);
    // READ(10) of 2 blocks (8 bytes) with a count of 4.
    load_cdb(&mut c, &mut bus, &[0x28, 0, 0, 0, 0, 0, 0, 0, 2, 0]);
    set_count(&mut c, &mut bus, 4);
    set(&mut c, &mut bus, reg::DEST_ID, 1);
    set(&mut c, &mut bus, reg::COMMAND, 0x09);
    assert_eq!(read_polled(&mut c, &mut bus), vec![0, 1, 2, 3]);
    assert_eq!(status(&mut c, &mut bus), 0x49);
    assert_eq!(get(&mut c, &mut bus, reg::COMMAND_PHASE), 0x46);
    // Transfer Info for the rest, then status, then the message.
    set_count(&mut c, &mut bus, 4);
    set(&mut c, &mut bus, reg::COMMAND, 0x20);
    assert_eq!(read_polled(&mut c, &mut bus), vec![4, 5, 6, 7]);
    assert_eq!(status(&mut c, &mut bus), 0x1B);
    set(&mut c, &mut bus, reg::COMMAND, 0x80 | 0x20);
    assert_eq!(read_polled(&mut c, &mut bus), vec![0]);
    assert_eq!(status(&mut c, &mut bus), 0x1F);
    set(&mut c, &mut bus, reg::COMMAND, 0x80 | 0x20);
    assert_eq!(read_polled(&mut c, &mut bus), vec![0]);
    assert_eq!(status(&mut c, &mut bus), 0x20);
    set(&mut c, &mut bus, reg::COMMAND, 0x03);
    assert_eq!(status(&mut c, &mut bus), 0x85);
}

#[test]
fn select_with_atn_then_transfer_info_sends_identify_and_command() {
    let mut bus = Stub::default();
    let mut c = Wd33c93::new();
    reset(&mut c, &mut bus, 7);
    status(&mut c, &mut bus);
    set(&mut c, &mut bus, reg::DEST_ID, 1);
    set(&mut c, &mut bus, reg::COMMAND, 0x06);
    assert_eq!(status(&mut c, &mut bus), 0x11);
    assert_eq!(status(&mut c, &mut bus), 0x8E);
    set(&mut c, &mut bus, reg::COMMAND, 0x80 | 0x20);
    set(&mut c, &mut bus, reg::DATA, 0x80 | 3);
    assert_eq!(status(&mut c, &mut bus), 0x1A);
    // WRITE(10) of one block: 4 bytes out.
    set_count(&mut c, &mut bus, 10);
    set(&mut c, &mut bus, reg::COMMAND, 0x20);
    c.write(false, reg::DATA, &mut bus);
    for b in [0x2A, 0, 0, 0, 0, 0, 0, 0, 1, 0] {
        c.write(true, b, &mut bus);
    }
    assert_eq!(status(&mut c, &mut bus), 0x18);
    set_count(&mut c, &mut bus, 4);
    set(&mut c, &mut bus, reg::COMMAND, 0x20);
    c.write(false, reg::DATA, &mut bus);
    for b in [9, 8, 7, 6] {
        c.write(true, b, &mut bus);
    }
    assert_eq!(status(&mut c, &mut bus), 0x1B);
    assert_eq!(bus.written, vec![9, 8, 7, 6]);
    assert_eq!(bus.luns, vec![3]);
}

#[test]
fn a_command_during_an_interrupt_is_ignored() {
    let mut bus = Stub::default();
    let mut c = Wd33c93::new();
    set(&mut c, &mut bus, reg::DEST_ID, 1);
    set(&mut c, &mut bus, reg::COMMAND, 0x06);
    assert_eq!(c.aux_status() & aux::LCI, aux::LCI);
    assert_eq!(status(&mut c, &mut bus), 0x00);
}

#[test]
fn savestate_resumes_a_transfer() {
    let mut bus = Stub::default();
    let mut c = Wd33c93::new();
    reset(&mut c, &mut bus, 7);
    status(&mut c, &mut bus);
    load_cdb(&mut c, &mut bus, &[0x12, 0, 0, 0, 36, 0]);
    set_count(&mut c, &mut bus, 36);
    set(&mut c, &mut bus, reg::DEST_ID, 1);
    set(&mut c, &mut bus, reg::COMMAND, 0x09);
    c.write(false, reg::DATA, &mut bus);
    for _ in 0..10 {
        c.read(true, &mut bus);
    }
    let mut io = StateIo::save();
    c.state(&mut io);
    let snap = io.into_bytes();
    let mut d = Wd33c93::new();
    let mut io = StateIo::load(snap);
    d.state(&mut io);
    assert!(io.failed().is_none());
    assert_eq!(read_polled(&mut d, &mut bus), (10..36).collect::<Vec<u8>>());
    assert_eq!(status(&mut d, &mut bus), 0x16);
    assert_eq!(status(&mut d, &mut bus), 0x85);

    let mut probe = StateIo::probe();
    Wd33c93::new().state(&mut probe);
    assert_eq!(probe.shape_hash(), 0x5624_23F1_62C2_CF7A, "WD33 layout changed: {}", probe.shape());
}

#[test]
fn select_and_transfer_resumes_from_the_command_phase() {
    let mut bus = Stub::default();
    let mut c = Wd33c93::new();
    reset(&mut c, &mut bus, 0x08 | 7);
    status(&mut c, &mut bus);
    // READ(10) of 2 blocks (8 bytes) with a count of 4: the rest by a resume at 45 hex.
    load_cdb(&mut c, &mut bus, &[0x28, 0, 0, 0, 0, 0, 0, 0, 2, 0]);
    set_count(&mut c, &mut bus, 4);
    set(&mut c, &mut bus, reg::DEST_ID, 0x40 | 1);
    set(&mut c, &mut bus, reg::COMMAND, 0x09);
    assert_eq!(read_polled(&mut c, &mut bus), vec![0, 1, 2, 3]);
    assert_eq!(status(&mut c, &mut bus), 0x49);
    set_count(&mut c, &mut bus, 4);
    set(&mut c, &mut bus, reg::COMMAND_PHASE, 0x45);
    set(&mut c, &mut bus, reg::COMMAND, 0x09);
    assert_eq!(read_polled(&mut c, &mut bus), vec![4, 5, 6, 7]);
    assert_eq!(status(&mut c, &mut bus), 0x16);
    assert_eq!(status(&mut c, &mut bus), 0x85);

    // INQUIRY's 36 bytes with a count of 40: the target goes to Status early (4B hex),
    // and a resume at 46 hex with no count finishes it.
    load_cdb(&mut c, &mut bus, &[0x12, 0, 0, 0, 40, 0]);
    set_count(&mut c, &mut bus, 40);
    set(&mut c, &mut bus, reg::COMMAND, 0x09);
    assert_eq!(read_polled(&mut c, &mut bus).len(), 36);
    assert_eq!(status(&mut c, &mut bus), 0x4B);
    assert_eq!(get(&mut c, &mut bus, 0x14), 4);
    set_count(&mut c, &mut bus, 0);
    set(&mut c, &mut bus, reg::COMMAND_PHASE, 0x46);
    set(&mut c, &mut bus, reg::COMMAND, 0x09);
    assert_eq!(status(&mut c, &mut bus), 0x16);
    assert_eq!(get(&mut c, &mut bus, reg::COMMAND_PHASE), 0x60);
}
