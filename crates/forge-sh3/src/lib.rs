//! Hitachi SH-3 (SH7709S) 32-bit RISC CPU core with on-chip peripherals.
//!
//! Written from Hitachi's *SH-3/SH-3E/SH3-DSP Programming Manual* and *SH7709S Hardware Manual*.
//!
//! # Implemented features
//! - The SH-3 instruction set without DSP: register banks, delay slots, `SHAD`/`SHLD`, `PREF`,
//!   64-bit and saturating `MAC`, exceptions through `SSR`/`SPC`/`VBR`.
//! - Decoded blocks of straight-line code ([`code`]), thrown away when the memory under them is
//!   written, run by one loop ([`exec`]).
//! - The 16 KiB unified 4-way cache as a timing model ([`cache`]): which lines are in it, so that
//!   misses, write-backs and uncached accesses cost what the bus state controller is set to.
//! - INTC, TMU, DMAC, I/O ports, and the registers of the other on-chip modules ([`onchip`]).
//! - An exact skip of loops that only wait ([`spin`]).
//! - Versioned `forge-state` serialization (`SH3\0`).
#![forbid(unsafe_code)]

pub mod cache;
pub mod code;
pub mod exec;
pub mod onchip;
pub mod spin;
mod state;

use cache::Cache;
use code::Code;
use onchip::OnChip;
use spin::Spin;

/// Status register (`SR`) bits.
pub mod sr {
    /// Condition and carry bit.
    pub const T: u32 = 1;
    /// `MAC` saturation.
    pub const S: u32 = 1 << 1;
    /// Interrupt mask level.
    pub const I_MASK: u32 = 0xF0;
    /// Divide step state `Q`.
    pub const Q: u32 = 1 << 8;
    /// Divide step state `M`.
    pub const M: u32 = 1 << 9;
    /// Interrupts and exceptions blocked.
    pub const BL: u32 = 1 << 28;
    /// Register bank 1 in use (privileged mode).
    pub const RB: u32 = 1 << 29;
    /// Privileged mode.
    pub const MD: u32 = 1 << 30;
    /// Every bit that can be set.
    pub const VALID: u32 = MD | RB | BL | M | Q | I_MASK | S | T;
}

/// The board around an [`Sh3`]: main RAM as a slice, everything else through calls.
///
/// Addresses passed to the calls are physical (29 bits); on-chip registers never reach them.
pub trait Bus {
    /// Physical address of the first byte of main RAM.
    fn ram_base(&self) -> u32;

    /// Main RAM, big-endian bytes, a whole number of longwords. Only the CPU and its DMA
    /// controller write it while the CPU runs.
    fn ram(&self) -> &[u8];

    /// Main RAM to write.
    fn ram_mut(&mut self) -> &mut [u8];

    /// Reads `size` (1, 2 or 4) bytes at `addr`, outside main RAM, at CPU cycle `at`.
    fn read(&mut self, addr: u32, size: u32, at: u64) -> u32;

    /// Writes the low `size` (1, 2 or 4) bytes of `val` at `addr`, outside main RAM.
    fn write(&mut self, addr: u32, size: u32, val: u32, at: u64);

    /// Whether `addr`, outside main RAM, is program ROM: reading it has no effect and always
    /// gives the same bytes.
    fn is_rom(&self, addr: u32) -> bool;

    /// The cycle up to which reading `addr` (outside main RAM) again has no effect and gives what
    /// it gave at cycle `at`, if nothing is written. `at` or less (the default) promises nothing.
    fn stable_until(&self, _addr: u32, _at: u64) -> u64 {
        0
    }

    /// The input pins of I/O port `port` (0 = A .. 11 = SC).
    fn port_read(&mut self, _port: usize, _at: u64) -> u8 {
        0xFF
    }

    /// The CPU wrote `val` to the data register of I/O port `port`.
    fn port_write(&mut self, _port: usize, _val: u8, _at: u64) {}
}

impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn ram_base(&self) -> u32 {
        (**self).ram_base()
    }
    #[inline(always)]
    fn ram(&self) -> &[u8] {
        (**self).ram()
    }
    #[inline(always)]
    fn ram_mut(&mut self) -> &mut [u8] {
        (**self).ram_mut()
    }
    #[inline(always)]
    fn read(&mut self, addr: u32, size: u32, at: u64) -> u32 {
        (**self).read(addr, size, at)
    }
    #[inline(always)]
    fn write(&mut self, addr: u32, size: u32, val: u32, at: u64) {
        (**self).write(addr, size, val, at);
    }
    #[inline(always)]
    fn is_rom(&self, addr: u32) -> bool {
        (**self).is_rom(addr)
    }
    #[inline(always)]
    fn stable_until(&self, addr: u32, at: u64) -> u64 {
        (**self).stable_until(addr, at)
    }
    #[inline(always)]
    fn port_read(&mut self, port: usize, at: u64) -> u8 {
        (**self).port_read(port, at)
    }
    #[inline(always)]
    fn port_write(&mut self, port: usize, val: u8, at: u64) {
        (**self).port_write(port, val, at);
    }
}

/// The registers before one instruction, for an instruction trace ([`Sh3::run_traced`]).
#[derive(Clone, Copy, Debug)]
pub struct TraceLine {
    /// Its address.
    pub pc: u32,
    /// The status register.
    pub sr: u32,
    /// `R0` to `R15`.
    pub r: [u32; 16],
    /// Cycles before it.
    pub cycles: u64,
}

/// Hitachi SH-3 processor state.
#[derive(Clone, Debug)]
pub struct Sh3 {
    /// `R0` to `R15` as the program sees them.
    pub r: [u32; 16],
    /// `R0` to `R7` of the register bank not in use.
    pub bank: [u32; 8],
    /// Program counter.
    pub pc: u32,
    /// Procedure register.
    pub pr: u32,
    /// Global base register.
    pub gbr: u32,
    /// Vector base register.
    pub vbr: u32,
    /// Saved status register.
    pub ssr: u32,
    /// Saved program counter.
    pub spc: u32,
    /// Multiply and accumulate, high.
    pub mach: u32,
    /// Multiply and accumulate, low.
    pub macl: u32,
    /// The `T` bit (0 or 1).
    pub(crate) t: u32,
    /// `SR` without `T`.
    pub(crate) srx: u32,
    /// Asleep until an interrupt.
    pub sleeping: bool,
    /// Elapsed CPU cycles.
    pub(crate) cycles: u64,
    /// A branch target held while its delay slot changes the register it came from.
    pub(crate) latch: u32,
    /// On-chip modules.
    pub on: OnChip,
    /// What the cache holds, for timing.
    pub cache: Cache,
    /// An interrupt may have become pending since the last look (derived).
    pub(crate) irq_check: bool,
    /// The decoded code was written over, or its timing changed (derived).
    pub(crate) code_stale: bool,
    /// One of the two above is set: the run loop tests only this (derived).
    pub(crate) attention: bool,
    /// Decoded blocks (derived).
    pub(crate) code: Code,
    /// Waiting loops (derived).
    pub(crate) spin: Spin,
}

impl Default for Sh3 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sh3 {
    /// A CPU at power-on: `PC` at the start of area 0 (uncached), interrupts masked and blocked.
    #[must_use]
    pub fn new() -> Self {
        let mut s = Self {
            r: [0; 16],
            bank: [0; 8],
            pc: 0xA000_0000,
            pr: 0,
            gbr: 0,
            vbr: 0,
            ssr: 0,
            spc: 0,
            mach: 0,
            macl: 0,
            t: 0,
            srx: sr::MD | sr::RB | sr::BL | sr::I_MASK,
            sleeping: false,
            cycles: 0,
            latch: 0,
            on: OnChip::new(),
            cache: Cache::new(),
            irq_check: true,
            code_stale: false,
            attention: true,
            code: Code::new(),
            spin: Spin::new(),
        };
        s.refresh();
        s
    }

    /// Elapsed CPU cycles.
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// The status register.
    #[inline]
    #[must_use]
    pub const fn sr(&self) -> u32 {
        self.srx | self.t
    }

    /// Writes the status register, swapping the register banks when the one in use changes.
    pub fn set_sr(&mut self, val: u32) {
        let bank = |sr: u32| sr & (sr::MD | sr::RB) == sr::MD | sr::RB;
        if bank(self.srx) != bank(val) {
            for (a, b) in self.r.iter_mut().zip(self.bank.iter_mut()) {
                std::mem::swap(a, b);
            }
        }
        self.srx = val & sr::VALID & !sr::T;
        self.t = val & sr::T;
        self.check_interrupts();
    }

    /// Skips loops that only wait (on by default); the results are the same either way.
    pub fn set_idle_skip(&mut self, on: bool) {
        self.spin.enabled = on;
    }

    /// The width of area 0, the boot memory, in bytes (1, 2 or 4; 4 at first): pins `MD3` and `MD4`
    /// of the chip. A property of the board, not kept in savestates.
    pub fn set_boot_width(&mut self, bytes: u32) {
        self.on.boot_width = bytes;
        self.refresh();
    }

    /// A falling edge on external interrupt pin `IRQn` (0 to 5).
    pub fn raise_irq(&mut self, n: usize) {
        self.on.irr0 |= 1 << n;
        self.check_interrupts();
    }

    /// Runs until `self.cycles() >= until`. Interrupts are taken between blocks of straight-line
    /// code, so a run may pass `until` by the length of one.
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, until);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until);
    }

    #[inline(never)]
    fn run_body<B: Bus>(&mut self, bus: &mut B, until: u64) {
        let mut code = std::mem::take(&mut self.code);
        self.irq_check = true;
        while self.cycles < until {
            if !self.prepare(&mut code, until) {
                continue;
            }
            let limit = until.min(self.on.next_event);
            while self.cycles < limit && !self.attention {
                let pc = self.pc;
                let exit = self.run_block::<B, exec::Plain>(bus, &mut code, &mut |_| {});
                if exit == exec::Exit::Loop && self.pc <= pc && self.spin.enabled {
                    self.try_spin(bus, &mut code, until);
                }
            }
        }
        self.code = code;
    }

    /// What has to be looked at before the next block: timers and DMA, interrupts, sleep, and code
    /// that was written over. `false` when that took time or changed `PC`.
    #[inline(never)]
    pub(crate) fn prepare(&mut self, code: &mut Code, until: u64) -> bool {
        if self.cycles >= self.on.next_event {
            self.on.sync(self.cycles);
            self.irq_check = true;
        }
        if self.irq_check && self.take_interrupt() {
            return false;
        }
        if self.sleeping {
            self.cycles = until.min(self.on.next_event).max(self.cycles + 1);
            return false;
        }
        if self.code_stale {
            self.code_stale = false;
            code.clear();
            self.cache.code_lines.fill(0);
        }
        self.attention = false;
        true
    }

    /// Has interrupts looked at before the next block.
    #[inline]
    pub(crate) fn check_interrupts(&mut self) {
        self.irq_check = true;
        self.attention = true;
    }

    /// Has the decoded code thrown away before the next block.
    #[inline]
    pub(crate) fn drop_code(&mut self) {
        self.code_stale = true;
        self.attention = true;
    }

    /// Looks up (or decodes) the block at `PC`, charges its instruction fetches and runs it.
    #[inline(always)]
    pub(crate) fn run_block<B: Bus, M: exec::Mode>(
        &mut self,
        bus: &mut B,
        code: &mut Code,
        line: &mut dyn FnMut(TraceLine),
    ) -> exec::Exit {
        let block = match code.find(self.pc) {
            Some(b) => b,
            None => self.translate(bus, code),
        };
        let first = self.pc >> 4;
        for line in first..first + u32::from(block.lines) {
            if self.cache.mru[(line & 0xFF) as usize] != line {
                self.fetch_line(line, 0);
            }
        }
        if M::TRACE || M::TRIAL {
            self.exec_apart::<B, M>(bus, code, block, line)
        } else {
            self.exec::<B, M>(bus, code, block, line)
        }
    }

    /// As [`Sh3::run`] without the idle skip, calling `line` before each instruction.
    pub fn run_traced<B: Bus>(&mut self, bus: &mut B, until: u64, line: &mut dyn FnMut(TraceLine)) {
        let mut bus: &mut dyn Bus = bus;
        // Decoded apart from the code that runs: every instruction is kept by itself.
        let mut code = Code::new();
        code.apart = true;
        self.irq_check = true;
        while self.cycles < until {
            if self.prepare(&mut code, until) {
                self.run_block::<_, exec::Trace>(&mut bus, &mut code, line);
            }
        }
        self.drop_code();
    }

    /// Takes the highest pending interrupt above the mask; `false` (and nothing to look at until
    /// something changes) when there is none.
    #[cold]
    #[inline(never)]
    fn take_interrupt(&mut self) -> bool {
        let Some((level, event, event2)) = self.on.pending() else {
            self.irq_check = false;
            return false;
        };
        if self.srx & sr::BL != 0 && !self.sleeping || level <= (self.srx & sr::I_MASK) >> 4 {
            // `SR` writes set the flag again.
            self.irq_check = false;
            return false;
        }
        self.sleeping = false;
        self.on.intevt = event;
        self.on.intevt2 = event2;
        self.enter(0x600, self.pc);
        true
    }

    /// Enters the handler at `VBR + offset`, which returns to `pc`.
    pub(crate) fn enter(&mut self, offset: u32, pc: u32) {
        self.spc = pc;
        self.ssr = self.sr();
        self.set_sr(self.ssr | sr::MD | sr::RB | sr::BL);
        self.pc = self.vbr.wrapping_add(offset);
        self.cycles += 7;
    }

    /// A general exception with code `event` whose handler returns to `pc`.
    #[cold]
    #[inline(never)]
    pub(crate) fn exception(&mut self, event: u32, pc: u32) {
        self.on.expevt = event;
        self.enter(0x100, pc);
    }
}

#[cfg(test)]
mod tests;
