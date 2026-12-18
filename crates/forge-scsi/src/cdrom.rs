//! **A SCSI-2 CD-ROM drive** over a `forge-disc` [`Disc`]: the commands every device has, the
//! direct-access reads, and the CD-ROM model's TOC, sub-channel, header and audio commands, with
//! CD audio played out as 44,100 Hz stereo samples ([`CdRom::render`]).
//!
//! Commands: TEST UNIT READY, REZERO UNIT, REQUEST SENSE, READ(6), SEEK(6), INQUIRY,
//! MODE SELECT(6), RESERVE, RELEASE, MODE SENSE(6), START STOP UNIT, SEND DIAGNOSTIC,
//! PREVENT ALLOW MEDIUM REMOVAL, READ CAPACITY, READ(10), SEEK(10), VERIFY(10), READ SUB-CHANNEL,
//! READ TOC, READ HEADER, PLAY AUDIO(10), PLAY AUDIO MSF, PLAY AUDIO TRACK INDEX, PAUSE/RESUME,
//! STOP PLAY, MODE SELECT(10), MODE SENSE(10), PLAY AUDIO(12) and READ(12). Any other is refused
//! with ILLEGAL REQUEST (invalid command operation code).
//!
//! Audio commands end as soon as play starts (the audio control page's IMMED), and play goes on
//! while the board renders samples. Logical blocks are 2,048 bytes unless MODE SELECT sets 512,
//! 1,024 or 2,352 (raw sectors, which audio tracks can be read as).

use forge_disc::{Disc, SECTOR, TrackKind};
use forge_state::{StateIo, Stateful};

use crate::{Phase, Target, message, sense, status};

/// Stereo samples in a CD sector.
const FRAMES_PER_SECTOR: usize = SECTOR / 4;
/// The sectors before LBA 0 in an MSF address.
const MSF_OFFSET: u32 = 150;

/// What audio play is doing, as READ SUB-CHANNEL reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioStatus {
    /// No play has been asked for, or its end was reported (15h).
    #[default]
    None,
    /// Playing (11h).
    Playing,
    /// Paused (12h).
    Paused,
    /// Play reached its end (13h).
    Completed,
    /// Play stopped on an error (14h).
    Error,
}

forge_state::state_enum!(AudioStatus { None, Playing, Paused, Completed, Error });

impl AudioStatus {
    /// The byte READ SUB-CHANNEL sends.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::None => 0x15,
            Self::Playing => 0x11,
            Self::Paused => 0x12,
            Self::Completed => 0x13,
            Self::Error => 0x14,
        }
    }
}

/// How long the drive takes, in the board's ticks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    /// From the last byte of a command to its data or status.
    pub command: u64,
}

impl Timing {
    /// Every step done at once.
    pub const INSTANT: Self = Self { command: 0 };
}

/// A SCSI CD-ROM drive, logical unit 0 of its target.
pub struct CdRom {
    disc: Option<Disc>,
    inquiry: [u8; 36],
    timing: Timing,
    unit_attention_on_reset: bool,

    phase: Phase,
    atn: bool,
    busy: u64,
    cdb: [u8; 12],
    cdb_len: u8,
    cdb_pos: u8,
    /// Bytes of DATA IN, or of DATA OUT as they come.
    buffer: Vec<u8>,
    pos: usize,
    /// How many DATA OUT bytes the command takes.
    expect_out: usize,
    status: u8,
    /// MESSAGE IN bytes still to send.
    message_in: Vec<u8>,
    /// MESSAGE OUT bytes of the message being received.
    message_out: Vec<u8>,
    lun: u8,

    sense: [u8; 3],
    unit_attention: bool,
    block_bytes: u32,

    audio: AudioStatus,
    /// The sector playing, the first after the play, and the stereo sample in the sector.
    audio_lba: u32,
    audio_end: u32,
    audio_frame: u16,
    /// Output ports 0 and 1: the channels each takes (bit 0 left, bit 1 right) and its volume.
    port_select: [u8; 2],
    port_volume: [u8; 2],
    /// The sector being played, read from the disc (not in the savestate: read again).
    sector: Box<[u8; SECTOR]>,
    sector_lba: Option<u32>,
}

impl std::fmt::Debug for CdRom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdRom")
            .field("disc", &self.disc.is_some())
            .field("phase", &self.phase)
            .field("audio", &self.audio)
            .finish_non_exhaustive()
    }
}

/// INQUIRY's 36 bytes for a drive that does not say otherwise.
fn default_inquiry() -> [u8; 36] {
    let mut data = [b' '; 36];
    // Peripheral device type 05h (CD-ROM), removable, SCSI-2, response data format 2.
    data[..8].copy_from_slice(&[0x05, 0x80, 0x02, 0x02, 31, 0, 0, 0]);
    data[8..13].copy_from_slice(b"FORGE");
    data[16..22].copy_from_slice(b"CD-ROM");
    data[32..35].copy_from_slice(b"1.0");
    data
}

/// An LBA as minutes, seconds and frames.
fn msf(lba: u32) -> [u8; 3] {
    let at = lba + MSF_OFFSET;
    [(at / (60 * 75)) as u8, (at / 75 % 60) as u8, (at % 75) as u8]
}

/// An MSF address as an LBA, if it is after the first two seconds.
fn lba_of(m: u8, s: u8, f: u8) -> Option<u32> {
    (u32::from(m) * 60 * 75 + u32::from(s) * 75 + u32::from(f)).checked_sub(MSF_OFFSET)
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn be16(bytes: &[u8]) -> usize {
    usize::from(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// Why a command fails: sense key, additional sense code and qualifier.
type Fail = (u8, u8, u8);

const INVALID_OPCODE: Fail = (sense::ILLEGAL_REQUEST, 0x20, 0);
const OUT_OF_RANGE: Fail = (sense::ILLEGAL_REQUEST, 0x21, 0);
const INVALID_FIELD: Fail = (sense::ILLEGAL_REQUEST, 0x24, 0);
const NO_SUCH_LUN: Fail = (sense::ILLEGAL_REQUEST, 0x25, 0);
const INVALID_PARAMETER: Fail = (sense::ILLEGAL_REQUEST, 0x26, 0);
const SEQUENCE_ERROR: Fail = (sense::ILLEGAL_REQUEST, 0x2C, 0);
const WRONG_TRACK_MODE: Fail = (sense::ILLEGAL_REQUEST, 0x64, 0);
const NO_MEDIUM: Fail = (sense::NOT_READY, 0x3A, 0);
const READ_ERROR: Fail = (sense::MEDIUM_ERROR, 0x11, 0);
const POWER_ON: Fail = (sense::UNIT_ATTENTION, 0x29, 0);

/// What a command did.
enum Done {
    /// It ends now, with this status.
    Status,
    /// It sends these bytes, at most this many of them.
    DataIn(Vec<u8>, usize),
    /// It takes this many bytes, then ends.
    DataOut(usize),
}

impl CdRom {
    /// A drive with `disc` in it (or none), powered on.
    #[must_use]
    pub fn new(disc: Option<Disc>) -> Self {
        Self {
            disc,
            inquiry: default_inquiry(),
            timing: Timing::INSTANT,
            unit_attention_on_reset: true,
            phase: Phase::BusFree,
            atn: false,
            busy: 0,
            cdb: [0; 12],
            cdb_len: 0,
            cdb_pos: 0,
            buffer: Vec::new(),
            pos: 0,
            expect_out: 0,
            status: status::GOOD,
            message_in: Vec::new(),
            message_out: Vec::new(),
            lun: 0,
            sense: [0; 3],
            unit_attention: true,
            block_bytes: 2048,
            audio: AudioStatus::None,
            audio_lba: 0,
            audio_end: 0,
            audio_frame: 0,
            port_select: [1, 2],
            port_volume: [0xFF, 0xFF],
            sector: Box::new([0; SECTOR]),
            sector_lba: None,
        }
    }

    /// Sets how long the drive takes.
    #[must_use]
    pub const fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// Whether the drive reports UNIT ATTENTION (power on or reset) to the first command after
    /// power on and after a bus reset, as drives do. On by default.
    #[must_use]
    pub const fn with_unit_attention(mut self, report: bool) -> Self {
        self.unit_attention_on_reset = report;
        self.unit_attention = report;
        self
    }

    /// Replaces INQUIRY's data, such as with the vendor and product a game checks for.
    pub fn set_inquiry(&mut self, data: [u8; 36]) {
        self.inquiry = data;
    }

    /// The disc in the drive.
    #[must_use]
    pub const fn disc(&self) -> Option<&Disc> {
        self.disc.as_ref()
    }

    /// What audio play is doing.
    #[must_use]
    pub const fn audio_status(&self) -> AudioStatus {
        self.audio
    }

    /// The sector audio play is at.
    #[must_use]
    pub const fn audio_position(&self) -> u32 {
        self.audio_lba
    }

    /// Plays CD audio into `out`, stereo samples (left, right) at 44,100 Hz, as many as it has
    /// room for. It is silence when nothing plays. Play moves on by the samples rendered, so a
    /// board renders every frame, the same number whether its sound is heard or not.
    pub fn render(&mut self, out: &mut [i16]) {
        if self.audio != AudioStatus::Playing {
            out.fill(0);
            return;
        }
        self.render_playing(out);
    }

    #[cold]
    #[inline(never)]
    fn render_playing(&mut self, mut out: &mut [i16]) {
        let plain = self.port_select == [1, 2] && self.port_volume == [0xFF, 0xFF];
        while out.len() >= 2 {
            if self.audio != AudioStatus::Playing {
                out.fill(0);
                return;
            }
            if self.audio_lba >= self.audio_end {
                self.audio = AudioStatus::Completed;
                continue;
            }
            if self.sector_lba != Some(self.audio_lba) && !self.load_audio_sector() {
                self.audio = AudioStatus::Error;
                continue;
            }
            let start = usize::from(self.audio_frame);
            let frames = (FRAMES_PER_SECTOR - start).min(out.len() / 2);
            let bytes = &self.sector[start * 4..(start + frames) * 4];
            let (now, later) = out.split_at_mut(frames * 2);
            for (pair, sample) in
                now.as_chunks_mut::<2>().0.iter_mut().zip(bytes.as_chunks::<4>().0)
            {
                let left = i16::from_le_bytes([sample[0], sample[1]]);
                let right = i16::from_le_bytes([sample[2], sample[3]]);
                *pair = if plain {
                    [left, right]
                } else {
                    [self.port(0, left, right), self.port(1, left, right)]
                };
            }
            out = later;
            self.audio_frame += frames as u16;
            if usize::from(self.audio_frame) == FRAMES_PER_SECTOR {
                self.audio_frame = 0;
                self.audio_lba += 1;
            }
        }
        out.fill(0);
    }

    /// An output port's sample: the channels it takes, at its volume.
    fn port(&self, port: usize, left: i16, right: i16) -> i16 {
        let sum = match self.port_select[port] & 3 {
            1 => i32::from(left),
            2 => i32::from(right),
            3 => (i32::from(left) + i32::from(right)) / 2,
            _ => 0,
        };
        (sum * i32::from(self.port_volume[port]) / 255) as i16
    }

    fn load_audio_sector(&mut self) -> bool {
        let lba = self.audio_lba;
        let Some(disc) = &mut self.disc else { return false };
        if disc.track_at(lba).is_some_and(|track| track.kind == TrackKind::Data) {
            return false;
        }
        if disc.read(lba, &mut self.sector).is_err() {
            return false;
        }
        self.sector_lba = Some(lba);
        true
    }

    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.pos = 0;
    }

    fn end_with_status(&mut self, status: u8) {
        self.status = status;
        self.buffer.clear();
        self.enter(Phase::Status);
    }

    fn fail(&mut self, (key, asc, ascq): Fail) {
        self.sense = [key, asc, ascq];
        self.end_with_status(status::CHECK_CONDITION);
    }

    /// The command descriptor block's length, by its group.
    const fn cdb_length(opcode: u8) -> u8 {
        match opcode >> 5 {
            0 => 6,
            1 | 2 => 10,
            5 => 12,
            _ => 6,
        }
    }

    fn command_byte(&mut self, byte: u8) {
        if self.cdb_pos == 0 {
            self.cdb_len = Self::cdb_length(byte);
        }
        self.cdb[usize::from(self.cdb_pos)] = byte;
        self.cdb_pos += 1;
        if self.cdb_pos == self.cdb_len {
            self.busy = self.timing.command;
            if self.busy == 0 {
                self.execute();
            }
        }
    }

    fn message_byte(&mut self, byte: u8) {
        self.message_out.push(byte);
        let first = self.message_out[0];
        let whole = match first {
            message::EXTENDED => {
                self.message_out.len() >= 2
                    && self.message_out.len() >= 2 + usize::from(self.message_out[1])
            }
            0x20..=0x2F => self.message_out.len() >= 2,
            _ => true,
        };
        if !whole {
            return;
        }
        self.message_out.clear();
        match first {
            message::ABORT => {
                self.enter(Phase::BusFree);
                return;
            }
            message::BUS_DEVICE_RESET => {
                self.reset_unit();
                self.enter(Phase::BusFree);
                return;
            }
            m if m & message::IDENTIFY != 0 => self.lun = m & 7,
            message::NO_OPERATION => {}
            _ => self.message_in.push(message::MESSAGE_REJECT),
        }
        if !self.atn {
            self.after_messages_out();
        }
    }

    /// MESSAGE OUT ends: a reply is sent, or the command follows.
    fn after_messages_out(&mut self) {
        self.message_out.clear();
        if self.message_in.is_empty() {
            self.cdb_pos = 0;
            self.enter(Phase::Command);
        } else {
            self.enter(Phase::MessageIn);
        }
    }

    /// The byte that the target offers now.
    fn offered(&self) -> u8 {
        match self.phase {
            Phase::DataIn => self.buffer.get(self.pos).copied().unwrap_or(0),
            Phase::Status => self.status,
            Phase::MessageIn => self.message_in.first().copied().unwrap_or(0),
            _ => 0,
        }
    }

    fn reset_unit(&mut self) {
        self.audio = AudioStatus::None;
        self.block_bytes = 2048;
        self.port_select = [1, 2];
        self.port_volume = [0xFF, 0xFF];
        self.unit_attention = self.unit_attention_on_reset;
        self.busy = 0;
        self.message_in.clear();
        self.message_out.clear();
    }

    #[cold]
    #[inline(never)]
    fn execute(&mut self) {
        let opcode = self.cdb[0];
        let lun = if self.cdb[1] >> 5 != 0 { self.cdb[1] >> 5 } else { self.lun };
        self.buffer.clear();
        if lun != 0 {
            if opcode == 0x12 {
                let mut data = self.inquiry;
                data[0] = 0x7F;
                let length = usize::from(self.cdb[4]);
                self.start_data_in(data.to_vec(), length);
            } else if opcode == 0x03 {
                self.sense = [NO_SUCH_LUN.0, NO_SUCH_LUN.1, NO_SUCH_LUN.2];
                self.request_sense();
            } else {
                self.fail(NO_SUCH_LUN);
            }
            return;
        }
        if self.unit_attention && !matches!(opcode, 0x03 | 0x12) {
            self.unit_attention = false;
            self.fail(POWER_ON);
            return;
        }
        if opcode == 0x03 {
            self.request_sense();
            return;
        }
        self.sense = [0; 3];
        match self.run(opcode) {
            Ok(Done::Status) => self.end_with_status(status::GOOD),
            Ok(Done::DataIn(data, length)) => self.start_data_in(data, length),
            Ok(Done::DataOut(length)) => {
                if length == 0 {
                    self.end_with_status(status::GOOD);
                } else {
                    self.buffer.clear();
                    self.buffer.reserve(length);
                    self.enter(Phase::DataOut);
                    self.expect_out = length;
                }
            }
            Err(fail) => self.fail(fail),
        }
    }

    fn start_data_in(&mut self, mut data: Vec<u8>, length: usize) {
        data.truncate(length);
        if data.is_empty() {
            self.end_with_status(status::GOOD);
            return;
        }
        self.buffer = data;
        self.status = status::GOOD;
        self.enter(Phase::DataIn);
    }

    fn request_sense(&mut self) {
        let mut data = vec![0u8; 18];
        data[0] = 0x70;
        let [key, asc, ascq] = if self.unit_attention {
            self.unit_attention = false;
            [POWER_ON.0, POWER_ON.1, POWER_ON.2]
        } else {
            self.sense
        };
        data[2] = key;
        data[7] = 10;
        data[12] = asc;
        data[13] = ascq;
        self.sense = [0; 3];
        // An allocation length of 0 asks for the 4 bytes that SCSI-1 hosts expect.
        let length = match self.cdb[4] {
            0 => 4,
            n => usize::from(n),
        };
        self.start_data_in(data, length);
    }

    fn loaded(&mut self) -> Result<&mut Disc, Fail> {
        self.disc.as_mut().ok_or(NO_MEDIUM)
    }

    fn run(&mut self, opcode: u8) -> Result<Done, Fail> {
        let c = self.cdb;
        match opcode {
            // TEST UNIT READY, REZERO UNIT, SEEK(6), SEEK(10), VERIFY(10)
            0x00 | 0x01 | 0x0B | 0x2B | 0x2F => {
                self.loaded()?;
                Ok(Done::Status)
            }
            // RESERVE, RELEASE, SEND DIAGNOSTIC, PREVENT ALLOW MEDIUM REMOVAL
            0x16 | 0x17 | 0x1D | 0x1E => Ok(Done::Status),
            // INQUIRY
            0x12 => Ok(Done::DataIn(self.inquiry.to_vec(), usize::from(c[4]))),
            // START STOP UNIT: stopping ends audio play.
            0x1B => {
                if c[4] & 1 == 0 && matches!(self.audio, AudioStatus::Playing | AudioStatus::Paused)
                {
                    self.audio = AudioStatus::None;
                }
                Ok(Done::Status)
            }
            // READ(6)
            0x08 => {
                let lba = (u32::from(c[1] & 0x1F) << 16) | (u32::from(c[2]) << 8) | u32::from(c[3]);
                let count = if c[4] == 0 { 256 } else { u32::from(c[4]) };
                self.read_blocks(lba, count)
            }
            // READ(10), READ(12)
            0x28 => self.read_blocks(be32(&c[2..6]), be16(&c[7..9]) as u32),
            0xA8 => self.read_blocks(be32(&c[2..6]), be32(&c[6..10])),
            // READ CAPACITY
            0x25 => {
                let blocks = self.capacity_blocks()?;
                let mut data = Vec::with_capacity(8);
                data.extend_from_slice(&blocks.saturating_sub(1).to_be_bytes());
                data.extend_from_slice(&self.block_bytes.to_be_bytes());
                Ok(Done::DataIn(data, 8))
            }
            // MODE SENSE(6), MODE SENSE(10)
            0x1A => self.mode_sense(false),
            0x5A => self.mode_sense(true),
            // MODE SELECT(6), MODE SELECT(10)
            0x15 => Ok(Done::DataOut(usize::from(c[4]))),
            0x55 => Ok(Done::DataOut(be16(&c[7..9]))),
            // READ SUB-CHANNEL
            0x42 => self.read_sub_channel(),
            // READ TOC
            0x43 => self.read_toc(),
            // READ HEADER
            0x44 => {
                let lba = be32(&c[2..6]);
                let disc = self.loaded()?;
                let track = disc.track_at(lba).copied().ok_or(OUT_OF_RANGE)?;
                if track.kind == TrackKind::Audio {
                    return Err(WRONG_TRACK_MODE);
                }
                let mut data = vec![1, 0, 0, 0];
                data.extend_from_slice(&self.address(lba, c[1] & 2 != 0));
                Ok(Done::DataIn(data, be16(&c[7..9])))
            }
            // PLAY AUDIO(10), PLAY AUDIO(12)
            0x45 => self.play_length(be32(&c[2..6]), be16(&c[7..9]) as u32),
            0xA5 => self.play_length(be32(&c[2..6]), be32(&c[6..10])),
            // PLAY AUDIO MSF
            0x47 => {
                let start = if c[3..6] == [0xFF; 3] {
                    self.audio_lba
                } else {
                    lba_of(c[3], c[4], c[5]).ok_or(OUT_OF_RANGE)?
                };
                let end = lba_of(c[6], c[7], c[8]).ok_or(OUT_OF_RANGE)?;
                if end < start {
                    return Err(INVALID_FIELD);
                }
                self.play(start, end)
            }
            // PLAY AUDIO TRACK INDEX: from the start track's index to the end track's end.
            0x48 => {
                let disc = self.loaded()?;
                let tracks = disc.tracks();
                let first = tracks.first().map_or(1, |t| t.number);
                let last = tracks.last().map_or(1, |t| t.number);
                if c[4] < first || c[4] > last || c[7] < c[4] {
                    return Err(INVALID_FIELD);
                }
                let start_track = tracks[usize::from(c[4] - first)];
                let end_track = tracks[usize::from(c[7].min(last) - first)];
                let start = if c[5] == 0 { start_track.pause } else { start_track.start };
                self.play(start, end_track.end)
            }
            // PAUSE/RESUME
            0x4B => {
                let resume = c[8] & 1 != 0;
                match (self.audio, resume) {
                    (AudioStatus::Playing | AudioStatus::Paused, false) => {
                        self.audio = AudioStatus::Paused;
                    }
                    (AudioStatus::Paused | AudioStatus::Playing, true) => {
                        self.audio = AudioStatus::Playing;
                    }
                    _ => return Err(SEQUENCE_ERROR),
                }
                Ok(Done::Status)
            }
            // STOP PLAY/SCAN
            0x4E => {
                if matches!(self.audio, AudioStatus::Playing | AudioStatus::Paused) {
                    self.audio = AudioStatus::None;
                }
                Ok(Done::Status)
            }
            _ => Err(INVALID_OPCODE),
        }
    }

    /// The disc's size in logical blocks.
    fn capacity_blocks(&mut self) -> Result<u32, Fail> {
        let block = self.block_bytes;
        let sectors = self.loaded()?.sectors();
        Ok(if block == SECTOR as u32 { sectors } else { sectors * (2048 / block) })
    }

    fn read_blocks(&mut self, lba: u32, count: u32) -> Result<Done, Fail> {
        let block = self.block_bytes as usize;
        let total = self.capacity_blocks()?;
        if lba.checked_add(count).is_none_or(|end| end > total) {
            return Err(OUT_OF_RANGE);
        }
        let mut data = Vec::with_capacity(count as usize * block);
        let disc = self.loaded()?;
        if block == SECTOR {
            let mut raw = [0u8; SECTOR];
            for sector in lba..lba + count {
                disc.read(sector, &mut raw).map_err(|_| READ_ERROR)?;
                data.extend_from_slice(&raw);
            }
        } else {
            let per_sector = 2048 / block as u32;
            let mut user = [0u8; 2048];
            let mut loaded = None;
            for n in lba..lba + count {
                let sector = n / per_sector;
                if loaded != Some(sector) {
                    if disc.track_at(sector).is_some_and(|t| t.kind == TrackKind::Audio) {
                        return Err(WRONG_TRACK_MODE);
                    }
                    disc.read_user_sector(sector, &mut user).map_err(|_| READ_ERROR)?;
                    loaded = Some(sector);
                }
                let at = (n % per_sector) as usize * block;
                data.extend_from_slice(&user[at..at + block]);
            }
        }
        let length = data.len();
        Ok(Done::DataIn(data, length))
    }

    fn play_length(&mut self, start: u32, length: u32) -> Result<Done, Fail> {
        if length == 0 {
            return Ok(Done::Status);
        }
        let start = if start == u32::MAX { self.audio_lba } else { start };
        self.play(start, start.checked_add(length).ok_or(OUT_OF_RANGE)?)
    }

    /// Plays from `start` up to `end` (not included).
    fn play(&mut self, start: u32, end: u32) -> Result<Done, Fail> {
        let disc = self.loaded()?;
        if start == end {
            return Ok(Done::Status);
        }
        if end > disc.sectors() {
            return Err(OUT_OF_RANGE);
        }
        let track = disc.track_at(start).copied().ok_or(OUT_OF_RANGE)?;
        if track.kind != TrackKind::Audio {
            return Err(WRONG_TRACK_MODE);
        }
        self.audio = AudioStatus::Playing;
        self.audio_lba = start;
        self.audio_end = end;
        self.audio_frame = 0;
        Ok(Done::Status)
    }

    /// An address as READ TOC and READ SUB-CHANNEL send it: an LBA, or 0, M, S, F.
    fn address(&self, lba: u32, as_msf: bool) -> [u8; 4] {
        if as_msf {
            let [m, s, f] = msf(lba);
            [0, m, s, f]
        } else {
            lba.to_be_bytes()
        }
    }

    fn read_toc(&mut self) -> Result<Done, Fail> {
        let c = self.cdb;
        let as_msf = c[1] & 2 != 0;
        let format = c[2] & 0x0F | (c[9] >> 6);
        let disc = self.loaded()?;
        let tracks = disc.tracks().to_vec();
        let lead_out = disc.sectors();
        let first = tracks.first().map_or(1, |t| t.number);
        let last = tracks.last().map_or(1, |t| t.number);
        let control = |kind: TrackKind| if kind == TrackKind::Data { 0x14 } else { 0x10 };
        let mut data = vec![0, 0, first, last];
        match format {
            0 => {
                let from = c[6];
                if from > last && from != 0xAA {
                    return Err(INVALID_FIELD);
                }
                for track in tracks.iter().filter(|t| from != 0xAA && t.number >= from) {
                    data.extend_from_slice(&[0, control(track.kind), track.number, 0]);
                    data.extend_from_slice(&self.address(track.start, as_msf));
                }
                let kind = tracks.last().map_or(TrackKind::Data, |t| t.kind);
                data.extend_from_slice(&[0, control(kind), 0xAA, 0]);
                data.extend_from_slice(&self.address(lead_out, as_msf));
            }
            1 => {
                // Session information: one session, its first track.
                data[2] = 1;
                data[3] = 1;
                let track = tracks[0];
                data.extend_from_slice(&[0, control(track.kind), track.number, 0]);
                data.extend_from_slice(&self.address(track.start, as_msf));
            }
            _ => return Err(INVALID_FIELD),
        }
        let length = (data.len() - 2) as u16;
        data[..2].copy_from_slice(&length.to_be_bytes());
        Ok(Done::DataIn(data, be16(&c[7..9])))
    }

    fn read_sub_channel(&mut self) -> Result<Done, Fail> {
        let c = self.cdb;
        let as_msf = c[1] & 2 != 0;
        self.loaded()?;
        let audio = self.audio;
        if matches!(audio, AudioStatus::Completed | AudioStatus::Error) {
            self.audio = AudioStatus::None;
        }
        let mut data = vec![0, audio.code(), 0, 0];
        if c[2] & 0x40 != 0 {
            match c[3] {
                1 => {
                    let lba = self.audio_lba.min(self.audio_end.max(1) - 1);
                    let disc = self.loaded()?;
                    let track = disc.track_at(lba).copied();
                    let (number, index, start, kind) = track
                        .map_or((0, 0, 0, TrackKind::Audio), |t| {
                            (t.number, u8::from(lba >= t.start), t.start, t.kind)
                        });
                    let control = if kind == TrackKind::Data { 0x14 } else { 0x10 };
                    data.extend_from_slice(&[1, control, number, index]);
                    data.extend_from_slice(&self.address(lba, as_msf));
                    // Relative to the track's index 1, as a two's complement LBA or an MSF
                    // without the two seconds.
                    let relative = if as_msf {
                        let r = lba.saturating_sub(start);
                        [0, (r / 4500) as u8, (r / 75 % 60) as u8, (r % 75) as u8]
                    } else {
                        lba.wrapping_sub(start).to_be_bytes()
                    };
                    data.extend_from_slice(&relative);
                }
                2 | 3 => {
                    // Media catalogue number or ISRC: none is known (MCVal and TCVal 0).
                    data.extend_from_slice(&[c[3], 0, 0, 0]);
                    data.resize(24, 0);
                }
                _ => return Err(INVALID_FIELD),
            }
        }
        let length = (data.len() - 4) as u16;
        data[2..4].copy_from_slice(&length.to_be_bytes());
        Ok(Done::DataIn(data, be16(&c[7..9])))
    }

    fn mode_pages(&self, page: u8, changeable: bool) -> Result<Vec<u8>, Fail> {
        let mut out = Vec::new();
        let all = page == 0x3F;
        if all || page == 0x01 {
            // Read-write error recovery.
            out.extend_from_slice(&[0x01, 0x06, 0, 0, 0, 0, 0, 0]);
        }
        if all || page == 0x0D {
            // CD-ROM parameters: 60 S units per M, 75 F units per S.
            out.extend_from_slice(&[0x0D, 0x06, 0, 0, 0, 60, 0, 75]);
        }
        if all || page == 0x0E {
            // CD-ROM audio control: IMMED, 75 blocks a second, ports 0 and 1.
            let mut p = [0u8; 16];
            p[0] = 0x0E;
            p[1] = 0x0E;
            if changeable {
                p[8..12].copy_from_slice(&[0x0F, 0xFF, 0x0F, 0xFF]);
            } else {
                p[2] = 0x04;
                p[4] = 0x80;
                p[7] = 75;
                p[8] = self.port_select[0];
                p[9] = self.port_volume[0];
                p[10] = self.port_select[1];
                p[11] = self.port_volume[1];
            }
            out.extend_from_slice(&p);
        }
        if out.is_empty() && page != 0 {
            return Err(INVALID_FIELD);
        }
        Ok(out)
    }

    fn mode_sense(&mut self, ten: bool) -> Result<Done, Fail> {
        let c = self.cdb;
        let no_descriptor = c[1] & 0x08 != 0;
        let changeable = c[2] >> 6 == 1;
        let pages = self.mode_pages(c[2] & 0x3F, changeable)?;
        let mut descriptor = Vec::new();
        if !no_descriptor {
            let block = if changeable { 0x00FF_FFFF } else { self.block_bytes };
            descriptor.extend_from_slice(&[0, 0, 0, 0, 0]);
            descriptor.extend_from_slice(&block.to_be_bytes()[1..]);
        }
        let mut data = if ten { vec![0; 8] } else { vec![0; 4] };
        if ten {
            data[7] = descriptor.len() as u8;
        } else {
            data[3] = descriptor.len() as u8;
        }
        data.extend_from_slice(&descriptor);
        data.extend_from_slice(&pages);
        let length = data.len();
        if ten {
            data[..2].copy_from_slice(&((length - 2) as u16).to_be_bytes());
            Ok(Done::DataIn(data, be16(&c[7..9])))
        } else {
            data[0] = (length - 1) as u8;
            Ok(Done::DataIn(data, usize::from(c[4])))
        }
    }

    /// MODE SELECT's parameter list has come in.
    fn mode_select(&mut self) -> Result<(), Fail> {
        let ten = self.cdb[0] == 0x55;
        let list = std::mem::take(&mut self.buffer);
        let header = if ten { 8 } else { 4 };
        if list.len() < header {
            return if list.is_empty() { Ok(()) } else { Err(INVALID_PARAMETER) };
        }
        let descriptor = if ten { be16(&list[6..8]) } else { usize::from(list[3]) };
        let mut at = header;
        if descriptor >= 8 && list.len() >= at + 8 {
            let block = u32::from_be_bytes([0, list[at + 5], list[at + 6], list[at + 7]]);
            if block != 0 {
                if !matches!(block, 512 | 1024 | 2048 | 2352) {
                    return Err(INVALID_PARAMETER);
                }
                self.block_bytes = block;
            }
        }
        at += descriptor;
        while at + 2 <= list.len() {
            let page = list[at] & 0x3F;
            let length = usize::from(list[at + 1]);
            let body = list.get(at + 2..at + 2 + length).ok_or(INVALID_PARAMETER)?;
            if page == 0x0E && body.len() >= 10 {
                self.port_select = [body[6] & 0x0F, body[8] & 0x0F];
                self.port_volume = [body[7], body[9]];
            }
            at += 2 + length;
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn after_in_byte(&mut self) {
        match self.phase {
            Phase::DataIn => {
                self.pos += 1;
                if self.pos >= self.buffer.len() {
                    let status = self.status;
                    self.end_with_status(status);
                }
            }
            Phase::Status => {
                self.message_in.clear();
                self.message_in.push(message::COMMAND_COMPLETE);
                self.enter(Phase::MessageIn);
            }
            Phase::MessageIn => {
                let sent = self.message_in.remove(0);
                if sent == message::COMMAND_COMPLETE {
                    self.enter(Phase::BusFree);
                } else if self.message_in.is_empty() {
                    self.cdb_pos = 0;
                    self.enter(Phase::Command);
                }
            }
            _ => return,
        }
        if self.atn && self.phase != Phase::BusFree {
            self.enter(Phase::MessageOut);
        }
    }
}

impl Target for CdRom {
    fn select(&mut self, atn: bool) -> bool {
        if self.phase != Phase::BusFree {
            return false;
        }
        self.atn = atn;
        self.lun = 0;
        self.cdb_pos = 0;
        self.busy = 0;
        self.message_in.clear();
        self.message_out.clear();
        self.enter(if atn { Phase::MessageOut } else { Phase::Command });
        true
    }

    fn phase(&self) -> Phase {
        self.phase
    }

    #[inline]
    fn req(&self) -> bool {
        self.phase != Phase::BusFree && self.busy == 0
    }

    fn data(&self) -> u8 {
        self.offered()
    }

    #[inline]
    fn read_byte(&mut self) -> u8 {
        if !self.phase.is_in() || self.busy != 0 {
            return 0;
        }
        let byte = self.offered();
        self.after_in_byte();
        byte
    }

    fn write_byte(&mut self, byte: u8) {
        if self.busy != 0 {
            return;
        }
        match self.phase {
            Phase::Command => self.command_byte(byte),
            Phase::MessageOut => self.message_byte(byte),
            Phase::DataOut => {
                self.buffer.push(byte);
                if self.buffer.len() >= self.expect_out {
                    match self.mode_select() {
                        Ok(()) => self.end_with_status(status::GOOD),
                        Err(fail) => self.fail(fail),
                    }
                }
            }
            _ => {}
        }
    }

    fn set_atn(&mut self, atn: bool) {
        let released = self.atn && !atn;
        self.atn = atn;
        if released && self.phase == Phase::MessageOut && self.message_out.is_empty() {
            self.after_messages_out();
        }
    }

    fn bus_reset(&mut self) {
        self.reset_unit();
        self.atn = false;
        self.enter(Phase::BusFree);
    }

    fn advance(&mut self, ticks: u64) {
        if self.busy != 0 {
            self.busy = self.busy.saturating_sub(ticks);
            if self.busy == 0 {
                self.execute();
            }
        }
    }

    fn busy_ticks(&self) -> u64 {
        self.busy
    }

    fn read_bytes(&mut self, out: &mut [u8]) -> usize {
        // DATA IN moves straight from the buffer.
        if self.phase == Phase::DataIn && self.busy == 0 {
            let n = (self.buffer.len() - self.pos).min(out.len());
            out[..n].copy_from_slice(&self.buffer[self.pos..self.pos + n]);
            self.pos += n.saturating_sub(1);
            if n > 0 {
                self.after_in_byte();
            }
            return n;
        }
        let phase = self.phase;
        let mut moved = 0;
        while moved < out.len() && phase.is_in() && self.req() && self.phase == phase {
            out[moved] = self.read_byte();
            moved += 1;
        }
        moved
    }
}

impl Stateful for CdRom {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"SCCD", 1, |io, _| {
            self.phase.state(io);
            self.atn.state(io);
            self.busy.state(io);
            io.bytes(&mut self.cdb);
            self.cdb_len.state(io);
            self.cdb_pos.state(io);
            io.blob(&mut self.buffer);
            self.pos.state(io);
            self.status.state(io);
            io.blob(&mut self.message_in);
            io.blob(&mut self.message_out);
            self.lun.state(io);
            io.bytes(&mut self.sense);
            self.unit_attention.state(io);
            self.block_bytes.state(io);
            self.expect_out.state(io);
            self.audio.state(io);
            self.audio_lba.state(io);
            self.audio_end.state(io);
            self.audio_frame.state(io);
            io.bytes(&mut self.port_select);
            io.bytes(&mut self.port_volume);
            if io.loading() {
                self.sector_lba = None;
                let bad = usize::from(self.cdb_pos) > self.cdb.len()
                    || usize::from(self.audio_frame) >= FRAMES_PER_SECTOR
                    || self.pos > self.buffer.len();
                if bad {
                    io.fail("the CD-ROM drive's state is out of its bounds");
                }
            }
        });
    }
}
