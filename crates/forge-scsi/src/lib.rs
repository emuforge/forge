//! **SCSI targets** as a board's SCSI controller (the initiator) sees them: a phase at a time and
//! a byte at a time, the way the SCSI bus moves information with REQ and ACK. It knows no
//! controller chip and no console. A controller (an MB89352, a WD33C93, a 5380 ...) is written
//! over [`Target`]; a target, such as [`cdrom::CdRom`], answers it.
//!
//! It is written from the public SCSI-2 standard, *Small Computer System Interface - 2* (ANSI
//! X3.131-1994): the bus phases, the messages, the status bytes, sense data, the commands all
//! devices have, and the CD-ROM device model with its audio commands. Each rule names the
//! command, message or phase of the standard that it rests on.
//!
//! # How a controller drives a target
//!
//! The bus is modelled at the level of information transfer, not of single signals:
//!
//! 1. **Selection:** [`Target::select`] with ATN or not. It returns whether the target answered
//!    (asserted BSY); a controller that times out a selection uses `false`. With ATN the target
//!    goes to MESSAGE OUT, else straight to COMMAND.
//! 2. **Phases:** [`Target::phase`] is what the target drives on MSG, C/D and I/O
//!    ([`Phase::signals`]), and [`Target::req`] whether it asserts REQ, asking for a byte or
//!    offering one. A controller that compares the phase it expects (a "phase mismatch") reads
//!    these.
//! 3. **Bytes:** in an IN phase (DATA IN, STATUS, MESSAGE IN) [`Target::data`] is the byte on the
//!    data lines and [`Target::read_byte`] takes it (the ACK handshake). In an OUT phase (COMMAND,
//!    DATA OUT, MESSAGE OUT) [`Target::write_byte`] gives one. Each handshake may change the phase.
//! 4. **Blocks:** a DMA engine or a controller's FIFO moves many bytes at once with
//!    [`Target::read_bytes`] and [`Target::write_bytes`], which stop at the end of the phase.
//! 5. **ATN** ([`Target::set_atn`]) asks for MESSAGE OUT after the byte in hand. **RST**
//!    ([`Target::bus_reset`]) frees the bus.
//! 6. **Time:** a target that takes time keeps REQ off while it works; the board lets its time
//!    pass with [`Target::advance`], and [`Target::busy_ticks`] says when it will next change.
//!
//! A command ends with STATUS, then MESSAGE IN (COMMAND COMPLETE), then BUS FREE. These targets
//! never disconnect, so a controller needs no reselection.
#![forbid(unsafe_code)]

pub mod cdrom;
#[cfg(test)]
mod tests;

/// The information transfer phases, and BUS FREE.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Phase {
    /// No device uses the bus.
    #[default]
    BusFree,
    /// The initiator sends data.
    DataOut,
    /// The target sends data.
    DataIn,
    /// The initiator sends a command descriptor block.
    Command,
    /// The target sends a status byte.
    Status,
    /// The initiator sends messages.
    MessageOut,
    /// The target sends messages.
    MessageIn,
}

forge_state::state_enum!(Phase {
    BusFree,
    DataOut,
    DataIn,
    Command,
    Status,
    MessageOut,
    MessageIn
});

impl Phase {
    /// What the target drives on MSG (bit 2), C/D (bit 1) and I/O (bit 0). BUS FREE reads as 0.
    #[must_use]
    pub const fn signals(self) -> u8 {
        match self {
            Self::BusFree | Self::DataOut => 0,
            Self::DataIn => 1,
            Self::Command => 2,
            Self::Status => 3,
            Self::MessageOut => 6,
            Self::MessageIn => 7,
        }
    }

    /// Whether bytes go from the target to the initiator (I/O asserted).
    #[must_use]
    pub const fn is_in(self) -> bool {
        matches!(self, Self::DataIn | Self::Status | Self::MessageIn)
    }
}

/// Status bytes.
pub mod status {
    /// The command ended well.
    pub const GOOD: u8 = 0x00;
    /// The command failed: REQUEST SENSE says why.
    pub const CHECK_CONDITION: u8 = 0x02;
    /// The target is busy.
    pub const BUSY: u8 = 0x08;
}

/// Messages.
pub mod message {
    /// COMMAND COMPLETE.
    pub const COMMAND_COMPLETE: u8 = 0x00;
    /// EXTENDED MESSAGE: a length and the message follow.
    pub const EXTENDED: u8 = 0x01;
    /// ABORT.
    pub const ABORT: u8 = 0x06;
    /// MESSAGE REJECT.
    pub const MESSAGE_REJECT: u8 = 0x07;
    /// NO OPERATION.
    pub const NO_OPERATION: u8 = 0x08;
    /// BUS DEVICE RESET.
    pub const BUS_DEVICE_RESET: u8 = 0x0C;
    /// IDENTIFY, with the logical unit in bits 0 to 2.
    pub const IDENTIFY: u8 = 0x80;
}

/// Sense keys.
pub mod sense {
    /// No sense.
    pub const NO_SENSE: u8 = 0x00;
    /// The unit is not ready (no disc).
    pub const NOT_READY: u8 = 0x02;
    /// The medium could not be read.
    pub const MEDIUM_ERROR: u8 = 0x03;
    /// The command or its fields are not allowed.
    pub const ILLEGAL_REQUEST: u8 = 0x05;
    /// The target was reset or its medium changed.
    pub const UNIT_ATTENTION: u8 = 0x06;
}

/// A SCSI target, as its initiator moves information to and from it.
pub trait Target: Send {
    /// SELECTION of this target, with ATN or not. Returns whether it answered.
    fn select(&mut self, atn: bool) -> bool;

    /// The phase the target is in.
    fn phase(&self) -> Phase;

    /// Whether the target asserts REQ: it offers a byte (IN phases) or wants one (OUT phases).
    fn req(&self) -> bool;

    /// The byte on the data lines in an IN phase, before it is taken.
    fn data(&self) -> u8;

    /// Takes the byte the target offers (an IN phase's handshake). Out of an IN phase, 0.
    fn read_byte(&mut self) -> u8;

    /// Gives the target a byte (an OUT phase's handshake). Out of an OUT phase, it is dropped.
    fn write_byte(&mut self, byte: u8);

    /// The initiator asserts or releases ATN.
    fn set_atn(&mut self, atn: bool);

    /// RST: the bus is reset, and the target lets it go.
    fn bus_reset(&mut self);

    /// Lets `ticks` of the board's time pass.
    fn advance(&mut self, _ticks: u64) {}

    /// Ticks until the target next changes by itself, or 0.
    fn busy_ticks(&self) -> u64 {
        0
    }

    /// Takes bytes while the target offers them in the phase it is in now, as many as `out` has
    /// room for. Returns how many.
    fn read_bytes(&mut self, out: &mut [u8]) -> usize {
        let phase = self.phase();
        let mut moved = 0;
        while moved < out.len() && phase.is_in() && self.req() && self.phase() == phase {
            out[moved] = self.read_byte();
            moved += 1;
        }
        moved
    }

    /// Gives bytes while the target asks for them in the phase it is in now. Returns how many it
    /// took.
    fn write_bytes(&mut self, bytes: &[u8]) -> usize {
        let phase = self.phase();
        let mut moved = 0;
        while moved < bytes.len() && !phase.is_in() && self.req() && self.phase() == phase {
            self.write_byte(bytes[moved]);
            moved += 1;
        }
        moved
    }
}
