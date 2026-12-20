//! How long instructions take, in clocks. An instruction's time is its operation's, and what
//! the modes of its operands add.

/// Most operations, with their first fetch.
pub const BASE: u64 = 12;
/// A source operand, or a destination that is only read (`CMP`, `BIT`, `TST`), by its mode.
pub const READ: [u64; 8] = [0, 6, 6, 12, 9, 15, 15, 21];
/// A destination that is written.
pub const WRITE: [u64; 8] = [0, 9, 9, 15, 12, 18, 18, 24];
/// `JMP`, whole, by its mode. Mode 0 traps.
pub const JMP: [u64; 8] = [0, 15, 18, 18, 18, 21, 21, 27];
/// `JSR`, whole.
pub const JSR: [u64; 8] = [0, 27, 30, 30, 30, 33, 33, 39];
/// `RTS`.
pub const RTS: u64 = 21;
/// `RTI`.
pub const RTI: u64 = 24;
/// `RTT`.
pub const RTT: u64 = 33;
/// `SOB`.
pub const SOB: u64 = 18;
/// `NOP` and the other operators of the condition codes.
pub const FLAGS: u64 = 18;
/// `MTPS`, without its source.
pub const MTPS: u64 = 24;
/// `EMT`, `TRAP`, `BPT`, `IOT`, `HALT` and the traps of instructions that are none.
pub const TRAP: u64 = 48;
/// `RESET`.
pub const RESET: u64 = 110;
/// The entry into an interrupt.
pub const INTERRUPT: u64 = 114;
