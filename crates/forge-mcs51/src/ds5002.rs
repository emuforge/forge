//! What the Dallas Semiconductor DS5002FP Secure Microprocessor adds to the 8051: the memory
//! map over its byte-wide bus, the registers that set it, timed access, the random number
//! generator and the watchdog.
//!
//! The program and its data share one battery-backed static RAM (32 KiB in the boards that use
//! it) on the byte-wide bus. `MCON` splits it: the program lies below the partition address and
//! is read only for `MOVX`, the data from the partition up to the range is read and written by
//! `MOVX`, and every other `MOVX` goes out on ports 0 and 2, the expanded bus. The chip encrypts
//! that RAM with a key of its own; a machine gives the program as the processor sees it, so
//! nothing here decrypts.
//!
//! Not modelled: the peripheral enables (`MCON.PES`), the RPC mode, the bootstrap loader, the
//! power-fail interrupt (power never fails) and the CRC check at power on.

use forge_state::{StateIo, Stateful};

use crate::{Bus, Cpu, Model};

/// Special Function Registers that the DS5002FP adds.
pub mod sfr {
    /// CRC control: the range checked at power on, and its enable.
    pub const CRCR: u8 = 0xC1;
    /// CRC-16 result, low byte.
    pub const CRCL: u8 = 0xC2;
    /// CRC-16 result, high byte.
    pub const CRCH: u8 = 0xC3;
    /// Memory control ([`super::mcon`]).
    pub const MCON: u8 = 0xC6;
    /// Timed access.
    pub const TA: u8 = 0xC7;
    /// Random number.
    pub const RNR: u8 = 0xCF;
    /// RPC control ([`super::rpctl`], bit-addressable).
    pub const RPCTL: u8 = 0xD8;
    /// RPC status.
    pub const RPS: u8 = 0xDA;
}

/// Bits of [`sfr::MCON`].
pub mod mcon {
    /// Partition address, in steps of 4 KiB (timed access).
    pub const PA: u8 = 0xF0;
    /// Range, high bit: with [`super::rpctl::RG0`], 8, 16, 32 or 64 KiB.
    pub const RG1: u8 = 0x08;
    /// Peripheral enable select.
    pub const PES: u8 = 0x04;
    /// Partition mode: clear when program and data share the range.
    pub const PM: u8 = 0x02;
    /// Security lock.
    pub const SL: u8 = 0x01;
}

/// Bits of [`sfr::RPCTL`].
pub mod rpctl {
    /// A random number is ready (read only).
    pub const RNR: u8 = 0x80;
    /// Every `MOVX` goes to the expanded bus.
    pub const EXBS: u8 = 0x20;
    /// Access enable (timed access).
    pub const AE: u8 = 0x10;
    /// Range, low bit.
    pub const RG0: u8 = 0x01;
}

/// Bits that the DS5002FP adds to `PCON`.
pub mod pcon {
    /// Cleared by a power-on reset, set by the program (timed access).
    pub const POR: u8 = 0x40;
    /// Power-fail warning: set while the supply is too low, which it never is here.
    pub const PFW: u8 = 0x20;
    /// The last reset came from the watchdog.
    pub const WTR: u8 = 0x10;
    /// Watchdog reset enable (timed access).
    pub const EWT: u8 = 0x04;
    /// Stop mode (timed access).
    pub const STOP: u8 = 0x02;
}

/// Bit that the DS5002FP adds to `IP`: restarts the watchdog (timed access, reads 0).
pub const IP_RWT: u8 = 0x80;

/// Machine cycles of the watchdog's period.
const WATCHDOG: u64 = 122_880;
/// Machine cycles the random number generator takes for a byte.
const RANDOM_CYCLES: u64 = 160;

/// The DS5002FP's own registers. They are kept through a reset, as its battery does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ds5002 {
    /// Memory control (`MCON`).
    pub mcon: u8,
    /// RPC control (`RPCTL`), without its read-only ready bit.
    pub rpctl: u8,
    /// RPC status (`RPS`).
    pub rps: u8,
    /// CRC control (`CRCR`).
    pub crcr: u8,
    /// CRC-16 result (`CRCL`, `CRCH`).
    pub crc: [u8; 2],
    /// Start of the data in the byte-wide RAM, from `MCON.PA`; at most `range`.
    partition: u32,
    /// Size of the byte-wide RAM in use.
    range: u32,
    /// Last cycle at which `55` completes the timed access that `AA` began.
    half_open: u64,
    /// Last cycle at which a timed-access bit may change.
    open: u64,
    /// Random number generator's shift register.
    random: u32,
    /// Cycle from which a random number is ready.
    random_at: u64,
    /// Cycle the watchdog was restarted at.
    watchdog_at: u64,
}

impl Default for Ds5002 {
    fn default() -> Self {
        Self::NONE
    }
}

impl Ds5002 {
    /// Everything on the byte-wide bus is program: the registers of a chip never set up.
    pub(crate) const NONE: Self = Self {
        mcon: mcon::PA | mcon::RG1,
        rpctl: 0,
        rps: 0,
        crcr: 0,
        crc: [0; 2],
        partition: 0x8000,
        range: 0x8000,
        half_open: 0,
        open: 0,
        random: 0x5002_1234,
        random_at: 0,
        watchdog_at: 0,
    };

    /// Registers as the battery kept them: `MCON`, `RPCTL` and `CRCR`.
    #[must_use]
    pub fn new(mcon: u8, rpctl: u8, crcr: u8) -> Self {
        let mut s = Self { mcon, rpctl: rpctl & !rpctl::RNR, crcr, ..Self::default() };
        s.map();
        s
    }

    /// Works out the memory map from `MCON` and `RPCTL`.
    fn map(&mut self) {
        let rg = (self.mcon & mcon::RG1) >> 2 | (self.rpctl & rpctl::RG0);
        self.range = 0x2000 << rg;
        let pa = u32::from(self.mcon >> 4);
        self.partition = if pa == 0xF { self.range } else { (pa << 12).min(self.range) };
    }

    /// Whether `MOVX` at `address` goes out on the expanded bus.
    #[inline(always)]
    #[must_use]
    pub const fn is_external(&self, address: u16) -> bool {
        let a = address as u32;
        a < self.partition || a >= self.range || self.rpctl & rpctl::EXBS != 0
    }

    /// A write of `value` over `old` at cycle `at`, whose `timed` bits change only in a timed
    /// access.
    fn guard(&self, old: u8, value: u8, timed: u8, at: u64) -> u8 {
        if at <= self.open && self.open != 0 { value } else { (old & timed) | (value & !timed) }
    }
}

impl Stateful for Ds5002 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"5002", 1, |io, _| {
            self.mcon.state(io);
            self.rpctl.state(io);
            self.rps.state(io);
            self.crcr.state(io);
            io.bytes(&mut self.crc);
            self.half_open.state(io);
            self.open.state(io);
            self.random.state(io);
            self.random_at.state(io);
            self.watchdog_at.state(io);
            if io.loading() {
                self.map();
            }
        });
    }
}

impl Cpu {
    /// A DS5002FP at power on, its battery having kept `mcon`, `rpctl` and `crcr`.
    #[must_use]
    pub fn new_ds5002(mcon: u8, rpctl: u8, crcr: u8) -> Self {
        let mut cpu = Self::new(Model::Ds5002);
        cpu.ds5002 = Ds5002::new(mcon, rpctl, crcr);
        cpu
    }

    /// Whether the instruction at `PC`, whose opcode is `op`, is a `MOVX` that goes to the
    /// expanded bus. A board that shares memory there runs the chip up to such an instruction
    /// and lets the other side catch up before it.
    #[inline(always)]
    #[must_use]
    pub const fn is_external_movx(&self, op: u8) -> bool {
        let address = match op {
            0xE0 | 0xF0 => self.dptr(),
            0xE2 | 0xE3 | 0xF2 | 0xF3 => self.movx_ri_address(self.reg(op & 1)),
            _ => return false,
        };
        !matches!(self.model, Model::Ds5002) || self.ds5002.is_external(address)
    }

    /// The address of `MOVX @Ri`: port 2's latch above `low`.
    #[inline(always)]
    pub(crate) const fn movx_ri_address(&self, low: u8) -> u16 {
        ((self.ports[2] as u16) << 8) | low as u16
    }

    pub(crate) fn ds5002_read(&mut self, addr: u8) -> u8 {
        let at = self.cycles();
        let ds = &mut self.ds5002;
        match addr {
            sfr::CRCR => ds.crcr,
            sfr::CRCL => ds.crc[0],
            sfr::CRCH => ds.crc[1],
            sfr::MCON => ds.mcon,
            sfr::RPCTL => ds.rpctl | if at >= ds.random_at { rpctl::RNR } else { 0 },
            sfr::RPS => ds.rps,
            sfr::RNR => {
                // A 32-bit xorshift stands in for the chip's noise.
                let mut x = ds.random ^ (at as u32).rotate_left(7) | 1;
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                ds.random = x;
                ds.random_at = at + RANDOM_CYCLES;
                (x >> 16) as u8
            }
            _ => 0xFF,
        }
    }

    pub(crate) fn ds5002_write(&mut self, addr: u8, value: u8) {
        let at = self.cycles();
        let ds = &mut self.ds5002;
        match addr {
            sfr::CRCR => ds.crcr = value,
            sfr::CRCL => ds.crc[0] = value,
            sfr::CRCH => ds.crc[1] = value,
            // The range and the lock change only from the bootstrap loader.
            sfr::MCON => {
                let next = ds.guard(ds.mcon, value, mcon::PA, at);
                let fixed = mcon::RG1 | mcon::SL;
                ds.mcon = (ds.mcon & fixed) | (next & !fixed);
                ds.map();
            }
            sfr::RPCTL => {
                let next = ds.guard(ds.rpctl, value, rpctl::AE, at);
                let fixed = rpctl::RNR | rpctl::RG0;
                ds.rpctl = (ds.rpctl & fixed) | (next & !fixed);
            }
            sfr::RPS => ds.rps = value,
            sfr::TA => match value {
                0xAA => ds.half_open = at + 3,
                0x55 if at <= ds.half_open && ds.half_open != 0 => {
                    ds.half_open = 0;
                    ds.open = at + 4;
                }
                _ => ds.half_open = 0,
            },
            _ => {}
        }
    }

    /// `PCON` with its timed-access bits, which the DS5002FP alone has.
    pub(crate) fn ds5002_write_pcon(&mut self, value: u8) {
        let timed = pcon::POR | pcon::EWT | pcon::STOP;
        let at = self.cycles();
        let next = self.ds5002.guard(self.pcon, value, timed, at);
        if next & !self.pcon & pcon::EWT != 0 {
            self.ds5002.watchdog_at = at;
        }
        self.pcon = next & !pcon::PFW;
    }

    /// `IP`, whose top bit restarts the watchdog.
    pub(crate) fn ds5002_write_ip(&mut self, value: u8) {
        let at = self.cycles();
        if value & IP_RWT != 0 && at <= self.ds5002.open && self.ds5002.open != 0 {
            self.ds5002.watchdog_at = at;
        }
        self.ip = value & !IP_RWT;
    }

    /// Resets the chip when its watchdog is enabled and was not restarted in time.
    #[inline(always)]
    pub(crate) fn ds5002_watchdog(&mut self) {
        if self.pcon & pcon::EWT != 0 && self.cycles() - self.ds5002.watchdog_at >= WATCHDOG {
            let kept = self.pcon & (pcon::POR | pcon::EWT);
            self.ds5002.watchdog_at = self.cycles();
            self.reset();
            self.pcon = kept | pcon::WTR;
        }
    }

    /// `MOVX` read at `address`: byte-wide RAM or the expanded bus.
    #[inline(always)]
    pub(crate) fn ds5002_movx_read(&self, bus: &mut impl Bus, address: u16, at: u64) -> u8 {
        if self.ds5002.is_external(address) {
            bus.read_external(address, at)
        } else {
            bus.read_byte_wide(address, at)
        }
    }

    /// `MOVX` write at `address`: byte-wide RAM or the expanded bus.
    #[inline(always)]
    pub(crate) fn ds5002_movx_write(&self, bus: &mut impl Bus, address: u16, value: u8, at: u64) {
        if self.ds5002.is_external(address) {
            bus.write_external(address, value, at);
        } else {
            bus.write_byte_wide(address, value, at);
        }
    }
}
