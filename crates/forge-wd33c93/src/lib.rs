//! Western Digital WD33C93A SCSI bus interface controller (SBIC), in the initiator role.
//!
//! Written from Western Digital's public *WD33C93A SCSI Bus Interface Controller* data sheet
//! (12-12-90): the register map (6.1), the register descriptions (6.2), the reset
//! conditions (6.3), the command list and command descriptions (7), and the SCSI Status
//! codes (6.2.19). Section numbers below are the data sheet's.
//!
//! What is modelled:
//! - Indirect register access: a write with `A0 = 0` loads the Address register, accesses
//!   with `A0 = 1` reach the addressed register and step the address on, except at the
//!   SCSI Status, Command and Data registers (6.2.2). A read with `A0 = 0` returns the
//!   Auxiliary Status register.
//! - Reset, Abort, Assert ATN, Negate ACK, Disconnect and Set IDI (7.4); Select with and
//!   without ATN and Transfer Info (7.5); Select-And-Transfer (08/09 hex, 7.6.1), with the
//!   Command Phase register's values.
//! - Programmed I/O through the Data register, paced by the DBR bit (control register DMA
//!   mode 000). DMA and WD-bus modes move data the same way.
//! - The interrupt and its SCSI Status codes; a second condition waits until the host has
//!   read the SCSI Status register.
//!
//! Not modelled: target-role commands (they end in "invalid command"), reselection and
//! disconnection by a target, parity, synchronous offsets and bus timing. Every command
//! completes at once: the time a real bus takes is not counted.
//!
//! The devices on the bus are the board's, behind [`ScsiBus`]: it is told the command
//! descriptor block and answers with the target's data and status.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// What a target answers to a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// No data phase; then this status byte.
    Status(u8),
    /// A Data In phase with these bytes, then this status byte.
    DataIn(Vec<u8>, u8),
    /// A Data Out phase of this many bytes; [`ScsiBus::data_out`] gives the status.
    DataOut(usize),
}

/// The SCSI bus seen from the controller: the targets on it.
pub trait ScsiBus {
    /// Whether a device answers selection at bus ID `id`.
    fn select(&mut self, id: u8) -> bool;
    /// The target at `id` receives command `cdb` for logical unit `lun`.
    fn command(&mut self, id: u8, lun: u8, cdb: &[u8]) -> Reply;
    /// The data of a [`Reply::DataOut`] phase, once sent; returns the status byte.
    fn data_out(&mut self, id: u8, lun: u8, cdb: &[u8], data: &[u8]) -> u8;
}

/// A bus with nothing on it: every selection times out.
pub struct EmptyBus;

impl ScsiBus for EmptyBus {
    fn select(&mut self, _id: u8) -> bool {
        false
    }
    fn command(&mut self, _id: u8, _lun: u8, _cdb: &[u8]) -> Reply {
        Reply::Status(0)
    }
    fn data_out(&mut self, _id: u8, _lun: u8, _cdb: &[u8], _data: &[u8]) -> u8 {
        0
    }
}

/// Register addresses (6.1).
pub mod reg {
    /// Own ID / CDB size.
    pub const OWN_ID: u8 = 0x00;
    /// Control.
    pub const CONTROL: u8 = 0x01;
    /// Timeout period.
    pub const TIMEOUT: u8 = 0x02;
    /// CDB 1st byte (CDB bytes 1..=12 at `0x03..=0x0E`).
    pub const CDB1: u8 = 0x03;
    /// Target LUN (and the status byte after Select-And-Transfer).
    pub const TARGET_LUN: u8 = 0x0F;
    /// Command phase.
    pub const COMMAND_PHASE: u8 = 0x10;
    /// Synchronous transfer.
    pub const SYNC: u8 = 0x11;
    /// Transfer count, most significant byte (`0x12..=0x14`).
    pub const COUNT_MSB: u8 = 0x12;
    /// Destination ID.
    pub const DEST_ID: u8 = 0x15;
    /// Source ID.
    pub const SOURCE_ID: u8 = 0x16;
    /// SCSI status (read only).
    pub const SCSI_STATUS: u8 = 0x17;
    /// Command.
    pub const COMMAND: u8 = 0x18;
    /// Data.
    pub const DATA: u8 = 0x19;
    /// Auxiliary status, direct addressing.
    pub const AUX_STATUS: u8 = 0x1F;
}

/// Auxiliary Status register bits (6.2.1).
pub mod aux {
    /// Interrupt pending.
    pub const INT: u8 = 0x80;
    /// Last command ignored.
    pub const LCI: u8 = 0x40;
    /// A level II command is executing.
    pub const BSY: u8 = 0x20;
    /// Command in progress.
    pub const CIP: u8 = 0x10;
    /// Parity error.
    pub const PE: u8 = 0x02;
    /// Data buffer ready.
    pub const DBR: u8 = 0x01;
}

/// The SCSI information phase a connected target asks for (the MCI field of 6.2.19).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Phase {
    DataOut = 0,
    DataIn = 1,
    Command = 2,
    Status = 3,
    MessageOut = 6,
    MessageIn = 7,
}

impl Phase {
    const fn from_u8(v: u8) -> Self {
        match v & 7 {
            0 => Self::DataOut,
            1 => Self::DataIn,
            2 => Self::Command,
            3 => Self::Status,
            6 => Self::MessageOut,
            _ => Self::MessageIn,
        }
    }
}

/// What the host is moving bytes for, through the Data register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Busy {
    /// No transfer.
    Idle = 0,
    /// The data phase of a Select-And-Transfer.
    Sat = 1,
    /// A Transfer Info command (`remaining` bytes, or one with the counter disabled).
    Transfer = 2,
}

/// Command Phase register values during Select-And-Transfer (7.6.1).
mod cphase {
    pub const SELECTED: u8 = 0x10;
    pub const IDENTIFY_SENT: u8 = 0x20;
    pub const COMMAND_START: u8 = 0x30;
    pub const DATA_DONE: u8 = 0x46;
    pub const STATUS_START: u8 = 0x47;
    pub const STATUS_DONE: u8 = 0x50;
    pub const COMPLETE: u8 = 0x60;
}

/// The WD33C93A.
#[derive(Clone, Debug)]
pub struct Wd33c93 {
    /// Registers `0x00..=0x16`.
    regs: [u8; 0x17],
    addr: u8,
    status: u8,
    int: bool,
    lci: bool,
    /// An interrupt condition waiting for the SCSI Status register to be read.
    queued: Option<u8>,
    advanced: bool,
    connected: bool,
    phase: Phase,
    busy: Busy,
    /// Data In bytes from the target, or Data Out / command bytes from the host.
    buf: Vec<u8>,
    pos: usize,
    /// Bytes the current Data Out phase takes.
    out_len: usize,
    /// The command being executed, for [`ScsiBus::data_out`].
    cdb: Vec<u8>,
    target_status: u8,
    /// Bytes left in a Transfer Info command with the counter disabled (single byte).
    single: bool,
    /// ACK left asserted after a Message In byte; Negate ACK frees the bus.
    ack: bool,
    id: u8,
    lun: u8,
    /// The Command register (readable, 6.2.20).
    last_command: u8,
}

impl Default for Wd33c93 {
    fn default() -> Self {
        Self::new()
    }
}

/// CDB length from the group code in bits 7..5 of the operation code (7.3.2).
const fn cdb_len_for(opcode: u8) -> Option<usize> {
    match opcode >> 5 {
        0 => Some(6),
        1 | 2 => Some(10),
        5 => Some(12),
        _ => None,
    }
}

impl Wd33c93 {
    /// A controller after a hardware reset (6.3.1): disconnected, interrupt asserted with
    /// status 00 hex.
    #[must_use]
    pub fn new() -> Self {
        Self {
            regs: [0; 0x17],
            addr: 0,
            status: 0x00,
            int: true,
            lci: false,
            queued: None,
            advanced: false,
            connected: false,
            phase: Phase::MessageIn,
            busy: Busy::Idle,
            buf: Vec::new(),
            pos: 0,
            out_len: 0,
            cdb: Vec::new(),
            target_status: 0,
            single: false,
            ack: false,
            id: 0,
            lun: 0,
            last_command: 0,
        }
    }

    /// Hardware reset (the MR- pin, 6.3.1). Registers `0x01..=0x15` are kept.
    pub fn reset(&mut self) {
        let keep = self.regs;
        *self = Self::new();
        self.regs[1..=0x15].copy_from_slice(&keep[1..=0x15]);
        self.regs[0] = 0;
    }

    /// Whether the INTRQ pin is asserted.
    #[must_use]
    pub const fn irq(&self) -> bool {
        self.int
    }

    /// The Auxiliary Status register (6.2.1).
    #[must_use]
    pub fn aux_status(&self) -> u8 {
        let mut v = 0;
        if self.int {
            v |= aux::INT;
        }
        if self.lci {
            v |= aux::LCI;
        }
        if self.busy != Busy::Idle {
            v |= aux::BSY;
        }
        if self.dbr() {
            v |= aux::DBR;
        }
        v
    }

    fn dbr(&self) -> bool {
        match (self.busy, self.phase) {
            (Busy::Idle, _) => false,
            (_, Phase::DataIn) => self.pos < self.buf.len(),
            (_, Phase::Status | Phase::MessageIn) => true,
            (_, Phase::DataOut | Phase::Command | Phase::MessageOut) => true,
        }
    }

    /// A host read: `a0 == false` is the Auxiliary Status register, `a0 == true` the
    /// register the Address register points at.
    pub fn read(&mut self, a0: bool, bus: &mut dyn ScsiBus) -> u8 {
        if !a0 {
            return self.aux_status();
        }
        let a = self.addr;
        let v = match a {
            reg::SCSI_STATUS => self.read_status(),
            reg::COMMAND => self.last_command,
            reg::DATA => self.read_data(bus),
            reg::AUX_STATUS => self.aux_status(),
            0..=0x16 => self.regs[a as usize],
            _ => 0xFF,
        };
        self.step_addr();
        v
    }

    /// A host write: `a0 == false` loads the Address register.
    pub fn write(&mut self, a0: bool, val: u8, bus: &mut dyn ScsiBus) {
        if !a0 {
            self.addr = val & 0x1F;
            return;
        }
        let a = self.addr;
        match a {
            reg::COMMAND => self.command(val, bus),
            reg::DATA => self.write_data(val, bus),
            0..=0x16 => self.regs[a as usize] = val,
            _ => {}
        }
        self.step_addr();
    }

    /// The address steps on after an access, except at status, command, data (6.2.2).
    fn step_addr(&mut self) {
        if !matches!(self.addr, reg::COMMAND | reg::DATA | reg::AUX_STATUS) {
            self.addr = (self.addr + 1) & 0x1F;
        }
    }

    fn read_status(&mut self) -> u8 {
        let v = self.status;
        self.int = false;
        if let Some(next) = self.queued.take() {
            self.raise(next);
        }
        v
    }

    fn raise(&mut self, code: u8) {
        if self.int {
            self.queued = Some(code);
        } else {
            self.status = code;
            self.int = true;
        }
    }

    fn count(&self) -> u32 {
        u32::from_be_bytes([0, self.regs[0x12], self.regs[0x13], self.regs[0x14]])
    }

    fn set_count(&mut self, n: u32) {
        let b = n.to_be_bytes();
        self.regs[0x12..=0x14].copy_from_slice(&b[1..]);
    }

    /// One byte moved: the transfer counter steps down; whether the transfer is done.
    fn byte_moved(&mut self) -> bool {
        if self.single {
            return true;
        }
        let c = self.count().saturating_sub(1);
        self.set_count(c);
        c == 0
    }

    fn read_data(&mut self, bus: &mut dyn ScsiBus) -> u8 {
        if self.busy == Busy::Idle {
            return 0;
        }
        let v = match self.phase {
            Phase::DataIn if self.pos < self.buf.len() => {
                let v = self.buf[self.pos];
                self.pos += 1;
                v
            }
            Phase::Status => self.target_status,
            Phase::MessageIn => 0x00,
            _ => return 0,
        };
        match (self.busy, self.phase) {
            (Busy::Sat, Phase::DataIn) => {
                if self.byte_moved() {
                    self.sat_data_done(bus);
                } else if self.pos >= self.buf.len() {
                    // The target goes on to Status before the count is reached.
                    self.unexpected_phase(Phase::Status);
                }
            }
            (Busy::Transfer, Phase::DataIn) => {
                let done = self.byte_moved();
                if self.pos >= self.buf.len() {
                    self.busy = Busy::Idle;
                    self.phase = Phase::Status;
                    if done {
                        self.raise(0x18 | Phase::Status as u8);
                    } else {
                        self.unexpected_phase(Phase::Status);
                    }
                } else if done {
                    self.busy = Busy::Idle;
                    self.raise(0x18 | Phase::DataIn as u8);
                }
            }
            (Busy::Transfer, Phase::Status) => {
                self.byte_moved();
                self.busy = Busy::Idle;
                self.phase = Phase::MessageIn;
                self.raise(0x18 | Phase::MessageIn as u8);
            }
            (Busy::Transfer, Phase::MessageIn) => {
                // Command Complete; paused with ACK asserted (status 20 hex).
                self.byte_moved();
                self.busy = Busy::Idle;
                self.ack = true;
                self.raise(0x20);
            }
            _ => {}
        }
        v
    }

    fn write_data(&mut self, val: u8, bus: &mut dyn ScsiBus) {
        if self.busy == Busy::Idle {
            return;
        }
        match self.phase {
            Phase::DataOut => {
                self.buf.push(val);
                let done = self.byte_moved();
                let all = self.buf.len() >= self.out_len;
                if all {
                    self.target_status = bus.data_out(self.id, self.lun, &self.cdb, &self.buf);
                    self.buf.clear();
                }
                match self.busy {
                    Busy::Sat if done && all => self.sat_status(),
                    Busy::Sat if all => self.unexpected_phase(Phase::Status),
                    Busy::Sat if done => self.unexpected_phase(Phase::DataOut),
                    Busy::Transfer if all => {
                        self.busy = Busy::Idle;
                        self.phase = Phase::Status;
                        if done {
                            self.raise(0x18 | Phase::Status as u8);
                        } else {
                            self.unexpected_phase(Phase::Status);
                        }
                    }
                    Busy::Transfer if done => {
                        self.busy = Busy::Idle;
                        self.raise(0x18 | Phase::DataOut as u8);
                    }
                    _ => {}
                }
            }
            Phase::MessageOut => {
                // The Identify message; the target asks for the command next.
                self.lun = val & 7;
                self.byte_moved();
                self.busy = Busy::Idle;
                self.phase = Phase::Command;
                self.cdb.clear();
                self.raise(0x18 | Phase::Command as u8);
            }
            Phase::Command => {
                self.cdb.push(val);
                let want = cdb_len_for(self.cdb[0]).unwrap_or(6);
                if self.cdb.len() >= want {
                    self.busy = Busy::Idle;
                    let cdb = std::mem::take(&mut self.cdb);
                    let reply = bus.command(self.id, self.lun, &cdb);
                    self.cdb = cdb;
                    let next = self.accept_reply(reply);
                    self.raise(0x18 | next as u8);
                } else {
                    self.byte_moved();
                }
            }
            _ => {}
        }
    }

    /// Takes a target's reply to a command; returns the phase it asks for next.
    fn accept_reply(&mut self, reply: Reply) -> Phase {
        self.pos = 0;
        self.buf.clear();
        match reply {
            Reply::Status(s) => {
                self.target_status = s;
                self.phase = Phase::Status;
            }
            Reply::DataIn(data, s) => {
                self.buf = data;
                self.target_status = s;
                self.phase = if self.buf.is_empty() { Phase::Status } else { Phase::DataIn };
            }
            Reply::DataOut(n) => {
                self.out_len = n;
                self.phase = if n == 0 { Phase::Status } else { Phase::DataOut };
            }
        }
        self.phase
    }

    /// "Terminated: unexpected information phase" (4x hex with MCI), still connected.
    fn unexpected_phase(&mut self, phase: Phase) {
        self.busy = Busy::Idle;
        self.phase = phase;
        self.raise(0x48 | phase as u8);
    }

    fn command(&mut self, val: u8, bus: &mut dyn ScsiBus) {
        let code = val & 0x7F;
        self.last_command = val;
        if self.int && code != 0x00 {
            self.lci = true;
            return;
        }
        self.lci = false;
        self.single = val & 0x80 != 0;
        match code {
            0x00 => self.cmd_reset(),
            0x01 => self.cmd_abort(),
            0x02 => {}
            0x03 => {
                if self.ack {
                    self.ack = false;
                    self.connected = false;
                    self.raise(0x85);
                }
            }
            0x04 => {
                self.busy = Busy::Idle;
                self.connected = false;
            }
            0x06 | 0x07 if !self.connected => self.cmd_select(code == 0x06, bus),
            0x08 | 0x09 => self.cmd_select_and_transfer(code == 0x08, bus),
            0x0F => self.regs[reg::CONTROL as usize] |= 0x04,
            0x20 if self.connected => self.cmd_transfer_info(),
            _ => self.raise(0x40),
        }
    }

    fn cmd_reset(&mut self) {
        let own = self.regs[0];
        let addr = self.addr;
        *self = Self::new();
        self.int = false;
        self.addr = addr;
        self.regs[0] = own;
        self.advanced = own & 0x08 != 0;
        self.raise(u8::from(self.advanced));
    }

    fn cmd_abort(&mut self) {
        self.busy = Busy::Idle;
        if self.connected {
            self.raise(0x28 | self.phase as u8);
        } else {
            self.raise(0x22);
        }
    }

    fn cmd_select(&mut self, atn: bool, bus: &mut dyn ScsiBus) {
        self.id = self.regs[reg::DEST_ID as usize] & 7;
        if !bus.select(self.id) {
            self.raise(0x42);
            return;
        }
        self.connected = true;
        self.ack = false;
        self.cdb.clear();
        self.phase = if atn { Phase::MessageOut } else { Phase::Command };
        self.raise(0x11);
        // The target's first REQ is a "service required" interrupt of its own.
        self.queued = Some(0x88 | self.phase as u8);
    }

    fn cmd_transfer_info(&mut self) {
        self.busy = Busy::Transfer;
        if self.count() == 0 {
            self.single = true;
        }
    }

    fn cmd_select_and_transfer(&mut self, atn: bool, bus: &mut dyn ScsiBus) {
        if self.connected {
            self.resume_select_and_transfer();
            return;
        }
        self.regs[reg::COMMAND_PHASE as usize] = 0;
        self.id = self.regs[reg::DEST_ID as usize] & 7;
        self.lun = self.regs[reg::TARGET_LUN as usize] & 7;
        if !bus.select(self.id) {
            self.connected = false;
            self.raise(0x42);
            return;
        }
        self.connected = true;
        self.regs[reg::COMMAND_PHASE as usize] = cphase::SELECTED;
        if atn {
            self.regs[reg::COMMAND_PHASE as usize] = cphase::IDENTIFY_SENT;
        }
        let first = self.regs[reg::CDB1 as usize];
        let len = cdb_len_for(first).unwrap_or(if self.advanced {
            usize::from(self.regs[reg::OWN_ID as usize] & 0x0F).clamp(1, 12)
        } else {
            6
        });
        let start = reg::CDB1 as usize;
        self.cdb = self.regs[start..start + len].to_vec();
        self.regs[reg::COMMAND_PHASE as usize] = cphase::COMMAND_START + len as u8;
        let reply = bus.command(self.id, self.lun, &self.cdb);
        let next = self.accept_reply(reply);
        let dpd_in = self.regs[reg::DEST_ID as usize] & 0x40 != 0;
        match next {
            Phase::DataIn | Phase::DataOut => {
                let wrong_dir = self.advanced && dpd_in != (next == Phase::DataIn);
                if self.count() == 0 || wrong_dir {
                    self.unexpected_phase(next);
                } else {
                    self.busy = Busy::Sat;
                }
            }
            _ => self.sat_status(),
        }
    }

    /// Select-And-Transfer issued while connected resumes where the Command Phase register
    /// says (the resume table of 7.6.1). The command is not sent again past 3x hex: what
    /// comes next is the phase the target asks for.
    fn resume_select_and_transfer(&mut self) {
        let resume = self.regs[reg::COMMAND_PHASE as usize];
        match self.phase {
            Phase::DataIn | Phase::DataOut if resume < cphase::DATA_DONE => {
                if self.count() == 0 {
                    self.unexpected_phase(self.phase);
                } else {
                    self.busy = Busy::Sat;
                }
            }
            Phase::Status | Phase::MessageIn => self.sat_status(),
            phase => self.unexpected_phase(phase),
        }
    }

    /// The data phase of a Select-And-Transfer reached its count.
    fn sat_data_done(&mut self, _bus: &mut dyn ScsiBus) {
        self.regs[reg::COMMAND_PHASE as usize] = cphase::DATA_DONE;
        if self.pos < self.buf.len() {
            self.unexpected_phase(Phase::DataIn);
        } else {
            self.sat_status();
        }
    }

    /// Status and Command Complete: the status byte goes to the Target LUN register and the
    /// command completes (16 hex). The target then frees the bus, a second interrupt (85
    /// hex) unless EDI is set, which holds the 16 hex until then instead (7.6.1, 6.2.4).
    fn sat_status(&mut self) {
        self.regs[reg::COMMAND_PHASE as usize] = cphase::STATUS_START;
        self.regs[reg::TARGET_LUN as usize] = self.target_status;
        self.regs[reg::COMMAND_PHASE as usize] = cphase::STATUS_DONE;
        self.regs[reg::COMMAND_PHASE as usize] = cphase::COMPLETE;
        self.busy = Busy::Idle;
        self.connected = false;
        self.buf.clear();
        self.pos = 0;
        self.raise(0x16);
        if self.regs[reg::CONTROL as usize] & 0x08 == 0 {
            self.raise(0x85);
        }
    }
}

impl Stateful for Wd33c93 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"WD33", 1, |io, _ver| {
            io.bytes(&mut self.regs);
            self.addr.state(io);
            self.status.state(io);
            self.int.state(io);
            self.lci.state(io);
            let mut q = self.queued.map_or(0u16, |c| 0x100 | u16::from(c));
            q.state(io);
            self.advanced.state(io);
            self.connected.state(io);
            let mut phase = self.phase as u8;
            phase.state(io);
            let mut busy = self.busy as u8;
            busy.state(io);
            io.blob(&mut self.buf);
            self.pos.state(io);
            self.out_len.state(io);
            io.blob(&mut self.cdb);
            self.target_status.state(io);
            self.single.state(io);
            self.ack.state(io);
            self.id.state(io);
            self.lun.state(io);
            self.last_command.state(io);
            if io.loading() {
                self.queued = (q & 0x100 != 0).then_some(q as u8);
                self.phase = Phase::from_u8(phase);
                self.busy = match busy {
                    1 => Busy::Sat,
                    2 => Busy::Transfer,
                    _ => Busy::Idle,
                };
                self.pos = self.pos.min(self.buf.len());
            }
        });
    }
}

#[cfg(test)]
mod tests;
