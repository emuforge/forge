//! Hudson Soft HuC6280 microprocessor and 6-channel wavetable PSG core.
//!
//! Written from public HuC6280 / WDC 65C02 hardware documentation and verified against
//! `SingleStepTests/huc6280` (MIT). Includes the 8-bank MPR memory management unit,
//! high/low clock speed switching (7.16 MHz / 1.79 MHz), internal 7-bit countdown timer,
//! IRQ2/IRQ1/TIQ interrupt controller, and the built-in 6-channel wavetable/DDA/noise PSG
//! ([`psg::Psg`]) used in both the PC Engine / TurboGrafx-16 and Data East DEC0 / DECO16
//! arcade sound boards.
//!
//! Safe Rust (`#![forbid(unsafe_code)]`), zero per-step heap allocations, and full `forge-state`
//! serialization (`H628` v1, `TIMR` v1, `PSG0` v1).
#![forbid(unsafe_code)]

mod execute;
pub mod psg;
mod state;

pub use psg::Psg;

/// Status register (`P`) flag masks.
pub mod flag {
    /// Carry flag (bit 0).
    pub const C: u8 = 0x01;
    /// Zero flag (bit 1).
    pub const Z: u8 = 0x02;
    /// IRQ disable flag (bit 2).
    pub const I: u8 = 0x04;
    /// Decimal mode flag (bit 3).
    pub const D: u8 = 0x08;
    /// Break flag (bit 4; pushed as 1 by `PHP`/`BRK`, 0 by hardware interrupts).
    pub const B: u8 = 0x10;
    /// Memory operation (`T`) flag (bit 5; causes `ORA`/`AND`/`EOR`/`ADC` to target `ZP[X]`).
    pub const T: u8 = 0x20;
    /// Overflow flag (bit 6).
    pub const V: u8 = 0x40;
    /// Negative flag (bit 7).
    pub const N: u8 = 0x80;
}

/// Interrupt line bit masks matching `$1402` / `$1403`.
pub mod irq {
    /// External IRQ2 (CD-ROM2 / expansion), vector `$FFF6`.
    pub const IRQ2: u8 = 0x01;
    /// External IRQ1 (HuC6270 VDC / arcade host IRQ), vector `$FFF8`.
    pub const IRQ1: u8 = 0x02;
    /// Internal Timer IRQ, vector `$FFFA`.
    pub const TIQ: u8 = 0x04;
}

/// Vector addresses in logical page `$E000..=$FFFF` (`MPR[7]`).
pub mod vector {
    /// IRQ2 / `BRK` vector.
    pub const IRQ2: u16 = 0xFFF6;
    /// IRQ1 vector.
    pub const IRQ1: u16 = 0xFFF8;
    /// Timer IRQ vector.
    pub const TIQ: u16 = 0xFFFA;
    /// Non-maskable interrupt vector.
    pub const NMI: u16 = 0xFFFC;
    /// Reset vector.
    pub const RESET: u16 = 0xFFFE;
}

/// Master clock cycles (21.47727 MHz) per CPU cycle in high-speed mode (7.159 MHz).
pub const MASTER_PER_HIGH_CYCLE: u32 = 3;
/// Master clock cycles (21.47727 MHz) per CPU cycle in low-speed mode (1.790 MHz).
pub const MASTER_PER_LOW_CYCLE: u32 = 12;
/// Master clock cycles per internal timer tick (1024 ticks of 7.159 MHz = 3072 master cycles).
pub const MASTER_PER_TIMER_TICK: u32 = 3072;

/// Memory and peripheral bus seen by the HuC6280.
///
/// The CPU translates 16-bit logical addresses through its 8 MPR registers into 21-bit
/// physical addresses (`0x00_0000..=0x1F_FFFF`) before calling [`Bus::read`] or [`Bus::write`].
pub trait Bus {
    /// Read one byte from a 21-bit physical address (`0x00_0000..=0x1F_FFFF`).
    fn read(&mut self, phys: u32) -> u8;

    /// Write one byte to a 21-bit physical address (`0x00_0000..=0x1F_FFFF`).
    fn write(&mut self, phys: u32, val: u8);

    /// Direct VDC port write used by `ST0` (`port = 0`), `ST1` (`port = 2`), and `ST2` (`port = 3`).
    ///
    /// On real hardware these instructions bypass MPR translation and assert the VDC chip-select
    /// directly (equivalent to writing physical `$1FE000`, `$1FE002`, or `$1FE003`).
    fn write_vdc(&mut self, port: u8, val: u8) {
        self.write(0x1FE000 | u32::from(port), val);
    }

    /// Optional hook invoked on internal/dummy bus cycles (used by cycle-level test harnesses).
    #[inline(always)]
    fn dummy_read(&mut self, _phys: u32) {}

    /// Extra CPU cycles stalled by hardware (e.g. VDC/VCE wait states or DMA halt) since last query.
    #[inline(always)]
    fn take_stall_cycles(&mut self) -> u32 {
        0
    }

    /// External IRQ lines currently asserted: bit 0 = [`irq::IRQ2`], bit 1 = [`irq::IRQ1`].
    #[inline(always)]
    fn irq_lines(&self) -> u8 {
        0
    }

    /// Four contiguous bytes starting at 21-bit physical address `phys` when they reside in one
    /// bank of pure memory (ROM or RAM) with no read side effects.
    #[inline(always)]
    fn program_ahead(&self, _phys: u32) -> Option<&[u8; 4]> {
        None
    }

    /// Returns `true` if reading `phys` has no hardware side effects and returns stable memory
    /// (ROM or RAM) until written by the CPU. Used for bit-exact wait-loop skipping.
    #[inline(always)]
    fn read_is_pure(&self, _phys: u32) -> bool {
        false
    }

    /// Advances the host machine's master-clock timestamp by `delta` cycles (used for lazy device
    /// catch-up such as PSG writes during [`Huc6280::run_budget`]).
    #[inline(always)]
    fn advance_master(&mut self, _delta: u32) {}

    /// The CPU takes the interrupt whose vector is `vector`, as it reads that vector: a line held
    /// until the interrupt is taken drops here.
    #[inline(always)]
    fn acknowledge(&mut self, _vector: u16) {}
}

/// The bus a reference points to: with `dyn-bus`, the CPU runs on `&mut dyn Bus`, so
/// its code is built once rather than once for each bus.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read(&mut self, phys: u32) -> u8 {
        (**self).read(phys)
    }

    #[inline(always)]
    fn write(&mut self, phys: u32, val: u8) {
        (**self).write(phys, val)
    }

    #[inline(always)]
    fn write_vdc(&mut self, port: u8, val: u8) {
        (**self).write_vdc(port, val)
    }

    #[inline(always)]
    fn dummy_read(&mut self, phys: u32) {
        (**self).dummy_read(phys)
    }

    #[inline(always)]
    fn take_stall_cycles(&mut self) -> u32 {
        (**self).take_stall_cycles()
    }

    #[inline(always)]
    fn irq_lines(&self) -> u8 {
        (**self).irq_lines()
    }

    #[inline(always)]
    fn program_ahead(&self, phys: u32) -> Option<&[u8; 4]> {
        (**self).program_ahead(phys)
    }

    #[inline(always)]
    fn read_is_pure(&self, phys: u32) -> bool {
        (**self).read_is_pure(phys)
    }

    #[inline(always)]
    fn advance_master(&mut self, delta: u32) {
        (**self).advance_master(delta)
    }
    #[inline(always)]
    fn acknowledge(&mut self, vector: u16) {
        (**self).acknowledge(vector)
    }
}

/// Internal bus adapter enabling zero-overhead instruction-stream prefetch and wait-loop tracking
/// inside [`Huc6280::run_budget`] without changing the public [`Bus`] trait.
pub(crate) trait ExecBus: Sized {
    fn read(&mut self, phys: u32) -> u8;
    fn write(&mut self, phys: u32, val: u8);
    fn write_vdc(&mut self, port: u8, val: u8);
    fn irq_lines(&self) -> u8;
    fn acknowledge(&mut self, vector: u16);

    #[inline(always)]
    fn fetch_byte(&mut self, cpu: &mut Huc6280) -> u8 {
        let val = cpu.read_logical_exec(self, cpu.pc);
        cpu.pc = cpu.pc.wrapping_add(1);
        val
    }

    #[inline(always)]
    fn mark_stirred(&mut self) {}
}

struct Direct<'a, B>(&'a mut B);

impl<B: Bus> ExecBus for Direct<'_, B> {
    #[inline(always)]
    fn read(&mut self, phys: u32) -> u8 {
        self.0.read(phys)
    }
    #[inline(always)]
    fn write(&mut self, phys: u32, val: u8) {
        self.0.write(phys, val);
    }
    #[inline(always)]
    fn write_vdc(&mut self, port: u8, val: u8) {
        self.0.write_vdc(port, val);
    }
    #[inline(always)]
    fn irq_lines(&self) -> u8 {
        self.0.irq_lines()
    }
    #[inline(always)]
    fn acknowledge(&mut self, vector: u16) {
        self.0.acknowledge(vector);
    }
}

struct Ahead<'a, B> {
    bus: &'a mut B,
    at: u16,
    bytes: [u8; 4],
    stirred: &'a mut bool,
}

impl<B: Bus> ExecBus for Ahead<'_, B> {
    #[inline(always)]
    fn read(&mut self, phys: u32) -> u8 {
        if !self.bus.read_is_pure(phys) {
            *self.stirred = true;
        }
        self.bus.read(phys)
    }
    #[inline(always)]
    fn write(&mut self, phys: u32, val: u8) {
        *self.stirred = true;
        self.bus.write(phys, val);
    }
    #[inline(always)]
    fn write_vdc(&mut self, port: u8, val: u8) {
        *self.stirred = true;
        self.bus.write_vdc(port, val);
    }
    #[inline(always)]
    fn irq_lines(&self) -> u8 {
        self.bus.irq_lines()
    }
    #[inline(always)]
    fn acknowledge(&mut self, vector: u16) {
        *self.stirred = true;
        self.bus.acknowledge(vector);
    }
    #[inline(always)]
    fn fetch_byte(&mut self, cpu: &mut Huc6280) -> u8 {
        let d = cpu.pc.wrapping_sub(self.at);
        if d < 4 {
            cpu.pc = cpu.pc.wrapping_add(1);
            self.bytes[usize::from(d)]
        } else {
            let val = cpu.read_logical_exec(self, cpu.pc);
            cpu.pc = cpu.pc.wrapping_add(1);
            val
        }
    }
    #[inline(always)]
    fn mark_stirred(&mut self) {
        *self.stirred = true;
    }
}

struct Tracked<'a, B> {
    bus: &'a mut B,
    stirred: &'a mut bool,
}

impl<B: Bus> ExecBus for Tracked<'_, B> {
    #[inline(always)]
    fn read(&mut self, phys: u32) -> u8 {
        if !self.bus.read_is_pure(phys) {
            *self.stirred = true;
        }
        self.bus.read(phys)
    }
    #[inline(always)]
    fn write(&mut self, phys: u32, val: u8) {
        *self.stirred = true;
        self.bus.write(phys, val);
    }
    #[inline(always)]
    fn write_vdc(&mut self, port: u8, val: u8) {
        *self.stirred = true;
        self.bus.write_vdc(port, val);
    }
    #[inline(always)]
    fn irq_lines(&self) -> u8 {
        self.bus.irq_lines()
    }
    #[inline(always)]
    fn acknowledge(&mut self, vector: u16) {
        *self.stirred = true;
        self.bus.acknowledge(vector);
    }
    #[inline(always)]
    fn mark_stirred(&mut self) {
        *self.stirred = true;
    }
}

/// Internal 7-bit countdown timer (`$0C00`-`$0C01`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timer {
    /// Reload latch written to `$0C00` (0..=127).
    pub reload: u8,
    /// Current countdown value (0..=127).
    pub counter: u8,
    /// Enabled bit written to `$0C01` bit 0.
    pub enabled: bool,
    /// Master cycles remaining until the next counter decrement (1..=3072).
    pub prescaler: u32,
}

impl Default for Timer {
    fn default() -> Self {
        Self { reload: 0, counter: 0, enabled: false, prescaler: MASTER_PER_TIMER_TICK }
    }
}

/// Complete architectural state of a Hudson Soft HuC6280 CPU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Huc6280 {
    /// Accumulator.
    pub a: u8,
    /// X index register.
    pub x: u8,
    /// Y index register.
    pub y: u8,
    /// Stack pointer (indexes `$2100..=$21FF` via `MPR[1]`).
    pub s: u8,
    /// Processor status flags (`NVTBDIZC`).
    pub p: u8,
    /// Program counter.
    pub pc: u16,
    /// Eight 8-bit Memory Paging Registers mapping 8 KB logical pages to 21-bit physical banks.
    pub mpr: [u8; 8],
    /// Last non-zero MPR value latched by `TAM`/`TMA` (returned by `TMA #$00`).
    pub mpr_latch: u8,
    /// Clock speed mode: `false` = low speed (1.79 MHz), `true` = high speed (7.16 MHz).
    pub high_speed: bool,
    /// Internal timer state (`$0C00`-`$0C01`).
    pub timer: Timer,
    /// IRQ disable mask (`$1402` bits 0..=2: 1 = disabled).
    pub irq_disable: u8,
    /// Internal timer IRQ pending latch (`$1403` bit 2).
    pub tiq_pending: bool,
    /// Shared I/O data buffer for timer (`$0C00-$0FFF`) and IRQ (`$1400-$17FF`) reads/writes.
    pub io_buffer: u8,
    /// Pending edge-triggered NMI latch.
    pub nmi_pending: bool,
    /// One-instruction delay for IRQ recognition after `CLI` / `SEI` / `PLP` when needed.
    pub prev_irq_inhibit: bool,
    /// When `true`, physical bank `$FF` offsets `$0800..=$17FF` handle internal HuC6280 I/O
    /// (`$0C00..=$0FFF` timer, `$1400..=$17FF` IRQ, and the shared I/O latch).
    /// Left `false` for flat-RAM single-step CPU tests.
    pub internal_io: bool,
    /// CPU overclock percentage (`100` = exact stock hardware; not serialized).
    pub overclock_percent: u32,
    /// Fractional remainder when scaling CPU master cycles to 1x peripheral/timer time.
    overclock_rem: u32,
}

impl Default for Huc6280 {
    fn default() -> Self {
        Self::new()
    }
}

impl Huc6280 {
    /// Creates a HuC6280 in its power-on state prior to reset vector fetch.
    #[must_use]
    pub fn new() -> Self {
        Self {
            a: 0,
            x: 0,
            y: 0,
            s: 0,
            p: flag::I,
            pc: 0,
            mpr: [0xFF, 0xF8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
            mpr_latch: 0,
            high_speed: false,
            timer: Timer::default(),
            irq_disable: 0,
            tiq_pending: false,
            io_buffer: 0,
            nmi_pending: false,
            prev_irq_inhibit: true,
            internal_io: false,
            overclock_percent: 100,
            overclock_rem: 0,
        }
    }

    /// Sets the CPU overclock percentage (`100` = exact stock hardware).
    pub fn set_overclock_percent(&mut self, percent: u32) {
        let clamped = percent.max(100);
        self.overclock_percent = clamped;
        if clamped == 100 {
            self.overclock_rem = 0;
        }
    }

    /// Latches an edge-triggered non-maskable interrupt (NMI) to be serviced on the next step.
    #[inline]
    pub fn trigger_nmi(&mut self) {
        self.nmi_pending = true;
    }

    #[inline(always)]
    fn scale_master(&mut self, master: u32) -> u32 {
        if self.overclock_percent <= 100 {
            return master;
        }
        let num = u64::from(master) * 100 + u64::from(self.overclock_rem);
        let pct = u64::from(self.overclock_percent);
        self.overclock_rem = (num % pct) as u32;
        (num / pct) as u32
    }

    /// Resets the CPU and loads `PC` from the reset vector (`$FFFE`-`$FFFF` in bank `0x00`).
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.reset_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.reset_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn reset_body<B: Bus>(&mut self, bus: &mut B) {
        self.a = 0;
        self.x = 0;
        self.y = 0;
        self.s = 0xFF;
        self.p = flag::I;
        // Hardware reset sets MPR7 = 0x00 (bank 0 ROM) and leaves the rest cleared;
        // boot ROM/HuCard initializes MPR0..MPR6 before accessing I/O or RAM.
        self.mpr = [0x00; 8];
        self.mpr_latch = 0;
        self.high_speed = false;
        self.timer = Timer::default();
        self.irq_disable = 0;
        self.tiq_pending = false;
        self.io_buffer = 0;
        self.nmi_pending = false;
        self.prev_irq_inhibit = true;

        let lo = self.read_logical(bus, vector::RESET);
        let hi = self.read_logical(bus, vector::RESET.wrapping_add(1));
        self.pc = u16::from_le_bytes([lo, hi]);
    }

    /// Translates a 16-bit logical address to a 21-bit physical address using `MPR`.
    #[inline(always)]
    #[must_use]
    pub fn map_addr(&self, logical: u16) -> u32 {
        let bank = self.mpr[usize::from(logical >> 13)];
        (u32::from(bank) << 13) | u32::from(logical & 0x1FFF)
    }

    /// Reads one byte from a 16-bit logical address via `MPR`.
    #[inline(always)]
    pub fn read_logical<B: Bus>(&mut self, bus: &mut B, logical: u16) -> u8 {
        self.read_logical_exec(&mut Direct(bus), logical)
    }

    #[inline(always)]
    pub(crate) fn read_logical_exec<B: ExecBus>(&mut self, bus: &mut B, logical: u16) -> u8 {
        let phys = self.map_addr(logical);
        if self.internal_io && (phys >> 13) == 0xFF {
            bus.mark_stirred();
            let off = (phys & 0x1FFF) as u16;
            match off {
                0x0800..=0x0BFF => return self.io_buffer,
                0x0C00..=0x0FFF => return self.read_timer(),
                0x1400..=0x17FF => return self.read_irq(bus.irq_lines(), off),
                _ => {}
            }
        }
        bus.read(phys)
    }

    /// Writes one byte to a 16-bit logical address via `MPR`.
    #[inline(always)]
    pub fn write_logical<B: Bus>(&mut self, bus: &mut B, logical: u16, val: u8) {
        self.write_logical_exec(&mut Direct(bus), logical, val);
    }

    #[inline(always)]
    pub(crate) fn write_logical_exec<B: ExecBus>(&mut self, bus: &mut B, logical: u16, val: u8) {
        bus.mark_stirred();
        let phys = self.map_addr(logical);
        if self.internal_io && (phys >> 13) == 0xFF {
            let off = (phys & 0x1FFF) as u16;
            match off {
                0x0800..=0x0BFF => {
                    self.io_buffer = val;
                    bus.write(phys, val);
                    return;
                }
                0x0C00..=0x0FFF => {
                    self.write_timer(off, val);
                    return;
                }
                0x1000..=0x13FF => {
                    self.io_buffer = val;
                    bus.write(phys, val);
                    return;
                }
                0x1400..=0x17FF => {
                    self.write_irq(off, val);
                    return;
                }
                _ => {}
            }
        }
        bus.write(phys, val);
    }

    /// Master clock cycles per CPU cycle at the current clock speed.
    #[inline(always)]
    #[must_use]
    pub fn master_per_cycle(&self) -> u32 {
        if self.high_speed { MASTER_PER_HIGH_CYCLE } else { MASTER_PER_LOW_CYCLE }
    }

    /// Reads the internal timer register (`$0C00`-`$0FFF`, mirrored every 2 bytes).
    pub fn read_timer(&mut self) -> u8 {
        let val = (self.timer.counter & 0x7F) | (self.io_buffer & 0x80);
        self.io_buffer = val;
        val
    }

    /// Writes the internal timer registers (`$0C00`-`$0FFF`, bit 0 selects reload vs control).
    pub fn write_timer(&mut self, addr: u16, val: u8) {
        self.io_buffer = val;
        if addr & 1 == 0 {
            self.timer.reload = val & 0x7F;
        } else {
            let enable = val & 1 != 0;
            if enable && !self.timer.enabled {
                self.timer.counter = self.timer.reload;
                self.timer.prescaler = MASTER_PER_TIMER_TICK;
            }
            self.timer.enabled = enable;
        }
    }

    /// Reads the internal IRQ registers (`$1400`-`$17FF`, bits 0..=1 select register).
    pub fn read_irq(&mut self, external_irqs: u8, addr: u16) -> u8 {
        let val = match addr & 3 {
            2 => (self.irq_disable & 0x07) | (self.io_buffer & 0xF8),
            3 => {
                let pending = (external_irqs & (irq::IRQ2 | irq::IRQ1))
                    | if self.tiq_pending { irq::TIQ } else { 0 };
                pending | (self.io_buffer & 0xF8)
            }
            _ => self.io_buffer,
        };
        self.io_buffer = val;
        val
    }

    /// Writes the internal IRQ registers (`$1400`-`$17FF`, bits 0..=1 select register).
    pub fn write_irq(&mut self, addr: u16, val: u8) {
        self.io_buffer = val;
        match addr & 3 {
            2 => self.irq_disable = val & 0x07,
            3 => self.tiq_pending = false,
            _ => {}
        }
    }

    /// Advances the internal timer by `master_cycles` ticks of the 21.47727 MHz master clock.
    pub fn tick_timer(&mut self, master_cycles: u32) {
        if !self.timer.enabled {
            return;
        }
        let mut rem = master_cycles;
        while rem >= self.timer.prescaler {
            rem -= self.timer.prescaler;
            self.timer.prescaler = MASTER_PER_TIMER_TICK;
            if self.timer.counter == 0 {
                self.timer.counter = self.timer.reload;
                self.tiq_pending = true;
            } else {
                self.timer.counter -= 1;
            }
        }
        self.timer.prescaler -= rem;
    }

    /// Master cycles until the internal timer could next assert `TIQ`, or `u32::MAX` if disabled.
    #[inline(always)]
    #[must_use]
    pub fn next_timer_event(&self) -> u32 {
        if !self.timer.enabled {
            return u32::MAX;
        }
        self.timer.prescaler + u32::from(self.timer.counter) * MASTER_PER_TIMER_TICK
    }

    /// Executes one instruction (or services a pending NMI/IRQ) and returns the elapsed
    /// **master clock cycles** (21.47727 MHz), advancing the internal timer by that amount.
    #[inline(always)]
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_body<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let (cpu_cycles, master_per, _) = self.step_raw(&mut Direct(bus));
        let stall = bus.take_stall_cycles();
        let master = (cpu_cycles + stall) * master_per;
        self.tick_timer(master);
        master
    }

    /// Runs instructions until at least `budget` master cycles have elapsed, using instruction
    /// prefetch (`Bus::program_ahead`) and bit-exact wait-loop skipping. Calls
    /// [`Bus::advance_master`] in lockstep so lazy peripherals (such as the PSG) see exact times.
    pub fn run_budget<B: Bus>(&mut self, bus: &mut B, budget: u32) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_budget_body(&mut bus, budget)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_budget_body(bus, budget)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn run_budget_body<B: Bus>(&mut self, bus: &mut B, budget: u32) -> u32 {
        self.run_budget_inner::<false, _, _>(bus, budget, 0, |_, _, _| None)
    }

    /// Like [`Huc6280::run_budget`], but invokes `on_trap` before executing whenever `trap_max_phys`
    /// is non-zero and the physical address of `PC` is `<= trap_max_phys`. If `on_trap` returns
    /// `Some(master_cycles)`, the trap replaces instruction execution and advances the budget by
    /// that many master cycles (used for built-in CD System Card entry stubs).
    pub fn run_budget_with_trap<B: Bus, F>(
        &mut self,
        bus: &mut B,
        budget: u32,
        trap_max_phys: u32,
        on_trap: F,
    ) -> u32
    where
        F: FnMut(&mut Self, &mut B, u32) -> Option<u32>,
    {
        self.run_budget_inner::<true, _, _>(bus, budget, trap_max_phys, on_trap)
    }

    fn run_budget_inner<const HAS_TRAP: bool, B: Bus, F>(
        &mut self,
        bus: &mut B,
        budget: u32,
        trap_max_phys: u32,
        mut on_trap: F,
    ) -> u32
    where
        F: FnMut(&mut Self, &mut B, u32) -> Option<u32>,
    {
        let mut spent = 0u32;
        let mut stirred = true;
        let mut last_sig = u64::MAX;
        let mut last_spent = 0u32;

        while spent < budget {
            let old_pc = self.pc;
            let phys = self.map_addr(old_pc);
            if HAS_TRAP
                && trap_max_phys != 0
                && phys <= trap_max_phys
                && let Some(ran) = on_trap(self, bus, phys)
            {
                spent += ran;
                let real = self.scale_master(ran);
                bus.advance_master(real);
                stirred = true;
                last_sig = u64::MAX;
                continue;
            }
            let (cpu_cycles, master_per, opcode) = if let Some(&bytes) = bus.program_ahead(phys) {
                let mut ahead = Ahead { bus, at: old_pc, bytes, stirred: &mut stirred };
                self.step_raw(&mut ahead)
            } else {
                self.step_slow(bus, &mut stirred)
            };
            let stall = bus.take_stall_cycles();
            let master = (cpu_cycles + stall) * master_per;
            spent += master;
            let real = self.scale_master(master);
            bus.advance_master(real);
            self.tick_timer(real);

            if matches!(
                opcode,
                None | Some(0x00 | 0x28 | 0x40 | 0x43 | 0x53 | 0x54 | 0x58 | 0x78 | 0xD4)
            ) {
                stirred = true;
            }
            if self.pc <= old_pc {
                let irq_ready = !self.prev_irq_inhibit
                    && (((bus.irq_lines() & (irq::IRQ2 | irq::IRQ1))
                        | if self.tiq_pending { irq::TIQ } else { 0 })
                        & !self.irq_disable)
                        != 0;
                if !stirred && !self.nmi_pending && !irq_ready {
                    let regs = u32::from_le_bytes([self.a, self.x, self.y, self.s]);
                    let sig =
                        (u64::from(regs) << 24) | (u64::from(self.p) << 16) | u64::from(self.pc);
                    if sig == last_sig && spent < budget {
                        let loop_master = spent - last_spent;
                        let next_tiq = self.next_timer_event();
                        let timer_limit = if self.overclock_percent <= 100 || next_tiq == u32::MAX {
                            next_tiq
                        } else {
                            ((u64::from(next_tiq) * u64::from(self.overclock_percent)) / 100)
                                .min(u64::from(u32::MAX)) as u32
                        };
                        let limit = (budget - spent).min(timer_limit);
                        let skip = limit.saturating_sub(1) / loop_master;
                        if skip > 0 {
                            let advance = skip * loop_master;
                            spent += advance;
                            let real = self.scale_master(advance);
                            bus.advance_master(real);
                            self.tick_timer(real);
                        }
                    }
                    last_sig = sig;
                    last_spent = spent;
                } else {
                    last_sig = u64::MAX;
                }
                stirred = false;
            }
        }
        spent
    }

    #[cold]
    #[inline(never)]
    fn step_slow<B: Bus>(&mut self, bus: &mut B, stirred: &mut bool) -> (u32, u32, Option<u8>) {
        let mut tracked = Tracked { bus, stirred };
        self.step_raw(&mut tracked)
    }

    /// Executes a single opcode at `PC` without checking interrupts or advancing the timer,
    /// returning the CPU cycle count. Used by single-step instruction tests.
    pub fn step_instruction<B: Bus>(&mut self, bus: &mut B) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_instruction_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_instruction_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_instruction_body<B: Bus>(&mut self, bus: &mut B) -> u32 {
        self.execute_one(&mut Direct(bus)).0
    }

    /// Checks for pending interrupts and either dispatches an interrupt (8 cycles) or runs
    /// the next instruction, returning `(cpu_cycles, master_cycles_per_cpu_cycle, opcode)`.
    #[inline(always)]
    fn step_raw<B: ExecBus>(&mut self, bus: &mut B) -> (u32, u32, Option<u8>) {
        let master_per = self.master_per_cycle();
        if self.nmi_pending {
            self.nmi_pending = false;
            let cycles = self.service_interrupt(bus, vector::NMI);
            self.prev_irq_inhibit = true;
            return (cycles, master_per, None);
        }
        // HuC6280 / 65C02 samples the I flag BEFORE the previous instruction's CLI/SEI/PLP
        // takes effect (1-instruction delay), so `CLI; LDA $0000` executes `LDA $0000` before
        // servicing a pending IRQ1.
        let irq_inhibit = self.prev_irq_inhibit;
        if !irq_inhibit {
            let pending = ((bus.irq_lines() & (irq::IRQ2 | irq::IRQ1))
                | if self.tiq_pending { irq::TIQ } else { 0 })
                & !self.irq_disable;
            if pending != 0 {
                let vec = if pending & irq::TIQ != 0 {
                    vector::TIQ
                } else if pending & irq::IRQ1 != 0 {
                    vector::IRQ1
                } else {
                    vector::IRQ2
                };
                let cycles = self.service_interrupt(bus, vec);
                self.prev_irq_inhibit = true;
                return (cycles, master_per, None);
            }
        }
        let prev_i = (self.p & flag::I) != 0;
        let (cycles, opcode) = self.execute_one(bus);
        // CLI ($58), SEI ($78), and PLP ($28) delay their effect on IRQ recognition by one
        // instruction; RTI ($40) and all other instructions take effect immediately.
        self.prev_irq_inhibit = match opcode {
            0x28 | 0x58 | 0x78 => prev_i,
            _ => (self.p & flag::I) != 0,
        };
        (cycles, master_per, Some(opcode))
    }
}

#[cfg(test)]
mod tests {
    use forge_state::{StateIo, Stateful};

    use super::*;

    struct TestBus {
        mem: Vec<u8>,
        vdc_writes: Vec<(u8, u8)>,
        irqs: u8,
        taken: Vec<u16>,
    }

    impl TestBus {
        fn new() -> Self {
            Self { mem: vec![0; 0x20_0000], vdc_writes: Vec::new(), irqs: 0, taken: Vec::new() }
        }
    }

    impl Bus for TestBus {
        fn read(&mut self, phys: u32) -> u8 {
            self.mem[(phys & 0x1F_FFFF) as usize]
        }

        fn write(&mut self, phys: u32, val: u8) {
            self.mem[(phys & 0x1F_FFFF) as usize] = val;
        }

        fn write_vdc(&mut self, port: u8, val: u8) {
            self.vdc_writes.push((port, val));
        }

        fn irq_lines(&self) -> u8 {
            self.irqs
        }

        fn acknowledge(&mut self, vector: u16) {
            self.taken.push(vector);
        }
    }

    #[test]
    fn reset_loads_vector_from_bank_zero_in_low_speed_mode() {
        let mut bus = TestBus::new();
        bus.mem[0x1FFE] = 0x34;
        bus.mem[0x1FFF] = 0xE2;
        let mut cpu = Huc6280::new();
        cpu.reset(&mut bus);
        assert_eq!(cpu.pc, 0xE234);
        assert!(!cpu.high_speed);
        assert_eq!(cpu.mpr[7], 0x00);
        assert_eq!(cpu.p & flag::I, flag::I);
    }

    #[test]
    fn timer_ticks_at_3072_master_cycles_and_fires_tiq_on_underflow() {
        let mut cpu = Huc6280::new();
        cpu.write_timer(0, 2); // reload = 2 -> fires after 3 ticks (2 -> 1 -> 0 -> underflow)
        cpu.write_timer(1, 1); // enable
        assert_eq!(cpu.timer.counter, 2);
        assert_eq!(cpu.next_timer_event(), 3 * MASTER_PER_TIMER_TICK);

        cpu.tick_timer(3 * MASTER_PER_TIMER_TICK - 1);
        assert!(!cpu.tiq_pending);
        cpu.tick_timer(1);
        assert!(cpu.tiq_pending);
        assert_eq!(cpu.timer.counter, 2);

        // Reading $1403 reports TIQ; writing $1403 clears it.
        assert_eq!(cpu.read_irq(0, 3) & irq::TIQ, irq::TIQ);
        cpu.write_irq(3, 0);
        assert!(!cpu.tiq_pending);
    }

    #[test]
    fn interrupt_priority_prefers_tiq_over_irq1_over_irq2() {
        let mut bus = TestBus::new();
        // Vectors in bank 0 (MPR7 = 0):
        bus.mem[0x1FF6..0x1FF8].copy_from_slice(&0xE200u16.to_le_bytes()); // IRQ2
        bus.mem[0x1FF8..0x1FFA].copy_from_slice(&0xE100u16.to_le_bytes()); // IRQ1
        bus.mem[0x1FFA..0x1FFC].copy_from_slice(&0xE000u16.to_le_bytes()); // TIQ

        let mut cpu = Huc6280::new();
        cpu.mpr[1] = 0xF8;
        cpu.mpr[7] = 0x00;
        cpu.s = 0xFF;
        cpu.p = 0; // I = 0
        cpu.prev_irq_inhibit = false;
        cpu.pc = 0xE500;
        cpu.tiq_pending = true;
        bus.irqs = irq::IRQ1 | irq::IRQ2;

        // All three pending -> TIQ wins.
        let master = cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0xE000);
        assert_eq!(master, 8 * MASTER_PER_LOW_CYCLE);
        assert_eq!(cpu.p & flag::I, flag::I);

        // Mask TIQ -> IRQ1 wins.
        cpu.p = 0;
        cpu.prev_irq_inhibit = false;
        cpu.irq_disable = irq::TIQ;
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0xE100);

        // Mask TIQ and IRQ1 -> IRQ2 wins.
        cpu.p = 0;
        cpu.prev_irq_inhibit = false;
        cpu.irq_disable = irq::TIQ | irq::IRQ1;
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0xE200);
        assert_eq!(bus.taken, [vector::TIQ, vector::IRQ1, vector::IRQ2]);
    }

    #[test]
    fn cli_delays_irq_by_one_instruction_so_irq_ack_runs() {
        let mut bus = TestBus::new();
        bus.mem[0x1FF8..0x1FFA].copy_from_slice(&0xE100u16.to_le_bytes()); // IRQ1 vector
        // $E000: CLI ($58), NOP ($EA), NOP ($EA)
        bus.mem[0x0000..0x0003].copy_from_slice(&[0x58, 0xEA, 0xEA]);

        let mut cpu = Huc6280::new();
        cpu.mpr[1] = 0xF8;
        cpu.mpr[7] = 0x00;
        cpu.s = 0xFF;
        cpu.p = flag::I;
        cpu.prev_irq_inhibit = true;
        cpu.pc = 0xE000;
        bus.irqs = irq::IRQ1;

        // Step 1 executes CLI (clears P.I, but prev_irq_inhibit only updates AFTER this step).
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0xE001);
        assert_eq!(cpu.p & flag::I, 0);

        // After CLI executes, the NEXT instruction ($E001 NOP) must STILL run before IRQ1.
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0xE002);

        // Now IRQ1 fires before $E002.
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0xE100);
    }

    #[test]
    fn st0_st1_st2_bypass_mpr_and_write_vdc_ports_directly() {
        let mut bus = TestBus::new();
        bus.mem[0x0000..0x0006].copy_from_slice(&[0x03, 0x05, 0x13, 0xAA, 0x23, 0x55]);
        let mut cpu = Huc6280::new();
        cpu.mpr = [0x00; 8];
        cpu.pc = 0x0000;
        cpu.high_speed = true;
        assert_eq!(cpu.step(&mut bus), 4 * MASTER_PER_HIGH_CYCLE);
        assert_eq!(cpu.step(&mut bus), 4 * MASTER_PER_HIGH_CYCLE);
        assert_eq!(cpu.step(&mut bus), 4 * MASTER_PER_HIGH_CYCLE);
        assert_eq!(bus.vdc_writes, vec![(0, 0x05), (2, 0xAA), (3, 0x55)]);
    }

    #[test]
    fn tam_tma_block_transfers_t_flag_and_bcd_work() {
        let mut bus = TestBus::new();
        // Bank 0 at $E000:
        //   LDA #$F8; TAM #$02 (MPR1 = $F8)
        //   TMA #$02           (A = $F8)
        //   TII $2010, $2020, $0004
        //   SET; ADC #$05      (ZP[X] += 5)
        //   SED; LDA #$28; CLC; ADC #$15; CLD (BCD 28 + 15 = 43)
        let code: &[u8] = &[
            0xA9, 0xF8, // LDA #$F8
            0x53, 0x02, // TAM #$02
            0x62, // CLA
            0x43, 0x02, // TMA #$02
            0x73, 0x10, 0x20, 0x20, 0x20, 0x04, 0x00, // TII $2010, $2020, 4
            0xF4, // SET
            0x69, 0x05, // ADC #$05 (with T-flag -> ZP[X] += 5)
            0xF8, // SED
            0xA9, 0x28, // LDA #$28
            0x18, // CLC
            0x69, 0x15, // ADC #$15
            0xD8, // CLD
        ];
        bus.mem[0x0000..code.len()].copy_from_slice(code);
        // Physical bank $F8 starts at 0xF8 << 13 = 0x1F_0000.
        bus.mem[0x1F_0010..0x1F_0014].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        bus.mem[0x1F_0030] = 0x10;

        let mut cpu = Huc6280::new();
        cpu.mpr = [0xFF, 0x00, 0, 0, 0, 0, 0, 0x00];
        cpu.pc = 0xE000;
        cpu.s = 0xFF;
        cpu.x = 0x30;
        cpu.p = flag::I;

        cpu.step(&mut bus); // LDA #$F8
        cpu.step(&mut bus); // TAM #$02
        assert_eq!(cpu.mpr[1], 0xF8);
        cpu.step(&mut bus); // CLA
        assert_eq!(cpu.a, 0);
        cpu.step(&mut bus); // TMA #$02
        assert_eq!(cpu.a, 0xF8);
        cpu.step(&mut bus); // TII
        assert_eq!(&bus.mem[0x1F_0020..0x1F_0024], &[0xDE, 0xAD, 0xBE, 0xEF]);
        cpu.step(&mut bus); // SET
        assert_ne!(cpu.p & flag::T, 0);
        cpu.step(&mut bus); // ADC #$05 into ZP[$30]
        assert_eq!(cpu.p & flag::T, 0);
        assert_eq!(bus.mem[0x1F_0030], 0x15);
        assert_eq!(cpu.a, 0xF8); // A untouched in T-mode
        cpu.step(&mut bus); // SED
        cpu.step(&mut bus); // LDA #$28
        cpu.step(&mut bus); // CLC
        cpu.step(&mut bus); // ADC #$15 -> BCD 0x43
        assert_eq!(cpu.a, 0x43);
        cpu.step(&mut bus); // CLD
        assert_eq!(cpu.p & flag::D, 0);
    }

    #[test]
    fn internal_io_routes_psg_timer_and_irq_in_bank_ff() {
        let mut bus = TestBus::new();
        let mut cpu = Huc6280::new();
        cpu.internal_io = true;
        cpu.mpr[0] = 0xFF;

        // Write timer reload via logical $0C00 (bank $FF) and enable via $0C01.
        cpu.write_logical(&mut bus, 0x0C00, 0x12);
        cpu.write_logical(&mut bus, 0x0C01, 0x01);
        assert_eq!(cpu.timer.reload, 0x12);
        assert!(cpu.timer.enabled);
        assert_eq!(cpu.read_logical(&mut bus, 0x0C00) & 0x7F, 0x12);

        // Write PSG register via logical $0801 (bank $FF) forwards to bus physical $1FE801.
        cpu.write_logical(&mut bus, 0x0801, 0xAB);
        assert_eq!(bus.mem[0x1F_E801], 0xAB);
        assert_eq!(cpu.read_logical(&mut bus, 0x0801), 0xAB); // io_buffer readback
    }

    #[test]
    fn bit_branch_swap_speed_nmi_and_all_block_transfer_modes_work() {
        let mut bus = TestBus::new();
        // Vectors in bank 0: NMI -> $E200
        bus.mem[0x1FFC..0x1FFE].copy_from_slice(&0xE200u16.to_le_bytes());

        // Bank 0 at $E000:
        //   SMB3 $10 ($B7 $10) -> ZP[$10] |= 0x08
        //   BBS3 $10, +1 ($BF $10 $01) -> skips 1 byte ($EA)
        //   NOP ($EA)
        //   RMB3 $10 ($37 $10) -> ZP[$10] &= !0x08
        //   TST #$08, $10 ($83 $08 $10) -> Z=1
        //   CSH ($D4) -> high_speed = true
        //   CSL ($54) -> high_speed = false
        //   TDD $2003, $2013, $0004 ($C3 ...)
        //   TIN $2000, $2020, $0003 ($D3 ...)
        //   TIA $2000, $2030, $0004 ($E3 ...)
        //   TAI $2030, $2040, $0004 ($F3 ...)
        let code: &[u8] = &[
            0xB7, 0x10, // SMB3 $10
            0xBF, 0x10, 0x01, // BBS3 $10, +1
            0xEA, // skipped NOP
            0x37, 0x10, // RMB3 $10
            0x83, 0x08, 0x10, // TST #$08, $10
            0xD4, // CSH
            0x54, // CSL
            0xC3, 0x03, 0x20, 0x13, 0x20, 0x04, 0x00, // TDD
            0xD3, 0x00, 0x20, 0x20, 0x20, 0x03, 0x00, // TIN
            0xE3, 0x00, 0x20, 0x30, 0x20, 0x04, 0x00, // TIA
            0xF3, 0x30, 0x20, 0x40, 0x20, 0x04, 0x00, // TAI
        ];
        bus.mem[0x0000..code.len()].copy_from_slice(code);
        // ZP bank $F8 at phys 0x1F_0000: seed [1, 2, 3, 4] at $2000..$2004
        bus.mem[0x1F_0000..0x1F_0004].copy_from_slice(&[1, 2, 3, 4]);

        let mut cpu = Huc6280::new();
        cpu.mpr = [0xFF, 0xF8, 0, 0, 0, 0, 0, 0x00];
        cpu.pc = 0xE000;
        cpu.s = 0xFF;

        cpu.step(&mut bus); // SMB3
        assert_eq!(bus.mem[0x1F_0010], 0x08);
        cpu.step(&mut bus); // BBS3 taken
        assert_eq!(cpu.pc, 0xE006);
        cpu.step(&mut bus); // RMB3
        assert_eq!(bus.mem[0x1F_0010], 0x00);
        cpu.step(&mut bus); // TST #$08, $10 -> Z=1
        assert_ne!(cpu.p & flag::Z, 0);
        cpu.step(&mut bus); // CSH
        assert!(cpu.high_speed);
        cpu.step(&mut bus); // CSL
        assert!(!cpu.high_speed);
        cpu.step(&mut bus); // TDD $2003 -> $2013 len 4 copies [1,2,3,4] to $2010..$2014
        assert_eq!(&bus.mem[0x1F_0010..0x1F_0014], &[1, 2, 3, 4]);
        cpu.step(&mut bus); // TIN writes 1, 2, 3 to fixed $2020 -> final value 3
        assert_eq!(bus.mem[0x1F_0020], 3);
        cpu.step(&mut bus); // TIA writes 1->$2030, 2->$2031, 3->$2030, 4->$2031
        assert_eq!(&bus.mem[0x1F_0030..0x1F_0032], &[3, 4]);
        cpu.step(&mut bus); // TAI reads alternating $2030/$2031 -> [3, 4, 3, 4]
        assert_eq!(&bus.mem[0x1F_0040..0x1F_0044], &[3, 4, 3, 4]);

        // NMI preempts even when I=1.
        cpu.p |= flag::I;
        cpu.trigger_nmi();
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0xE200);
    }

    #[test]
    fn savestate_roundtrips_all_cpu_fields_and_pins_layout() {
        let mut cpu = Huc6280::new();
        cpu.a = 0x12;
        cpu.x = 0x34;
        cpu.y = 0x56;
        cpu.s = 0x78;
        cpu.p = flag::N | flag::C;
        cpu.pc = 0xE123;
        cpu.mpr = [0xFF, 0xF8, 1, 2, 3, 4, 5, 0];
        cpu.high_speed = true;
        cpu.write_timer(0, 42);
        cpu.write_timer(1, 1);
        cpu.irq_disable = irq::IRQ2;

        let mut io = StateIo::save();
        cpu.state(&mut io);
        let bytes = io.into_bytes();

        let mut loaded = Huc6280::new();
        let mut rd = StateIo::load(bytes);
        loaded.state(&mut rd);
        assert!(rd.failed().is_none());
        assert_eq!(loaded, cpu);

        let mut probe = StateIo::probe();
        cpu.state(&mut probe);
        assert!(!probe.shape().is_empty());
    }

    #[test]
    fn run_budget_wait_loop_skipping_matches_single_step_across_timer_irq() {
        struct PureBus {
            mem: Vec<u8>,
            master: u32,
        }
        impl Bus for PureBus {
            fn read(&mut self, phys: u32) -> u8 {
                self.mem[(phys as usize) & (self.mem.len() - 1)]
            }
            fn write(&mut self, phys: u32, val: u8) {
                let len = self.mem.len();
                self.mem[(phys as usize) & (len - 1)] = val;
            }
            fn program_ahead(&self, phys: u32) -> Option<&[u8; 4]> {
                let idx = (phys as usize) & (self.mem.len() - 1);
                if (idx & 0x1FFF) > 0x2000 - 4 {
                    return None;
                }
                self.mem.get(idx..)?.first_chunk()
            }
            fn read_is_pure(&self, _phys: u32) -> bool {
                true
            }
            fn advance_master(&mut self, delta: u32) {
                self.master += delta;
            }
        }

        // Loop at $E000: LDA $2000; BEQ $E000 (4 + 4 = 8 cycles = 24 master cycles).
        // Timer IRQ handler at $E100 increments $2000 and returns via RTI.
        let mut bus_a = PureBus { mem: vec![0; 0x20_0000], master: 0 };
        bus_a.mem[0x0000..0x0005].copy_from_slice(&[0xAD, 0x00, 0x20, 0xF0, 0xFB]);
        bus_a.mem[0x0005] = 0xEA; // NOP after exit
        bus_a.mem[0x0100..0x0104].copy_from_slice(&[0xEE, 0x00, 0x20, 0x40]); // INC $2000; RTI
        bus_a.mem[0x1FFA..0x1FFC].copy_from_slice(&0xE100u16.to_le_bytes());

        let mut cpu_a = Huc6280::new();
        cpu_a.mpr = [0xFF, 0xF8, 0, 0, 0, 0, 0, 0];
        cpu_a.pc = 0xE000;
        cpu_a.p = 0;
        cpu_a.prev_irq_inhibit = false;
        cpu_a.high_speed = true;
        cpu_a.write_timer(0, 0);
        cpu_a.write_timer(1, 1);

        // Sweep initial prescaler values spanning exact and non-exact multiples of 24.
        for prescaler in [12u32, 23, 24, 25, 48, 71, 72, 73, 500, 1400] {
            let mut b1 = PureBus { mem: bus_a.mem.clone(), master: 0 };
            let mut b2 = PureBus { mem: bus_a.mem.clone(), master: 0 };
            let mut c1 = cpu_a.clone();
            let mut c2 = cpu_a.clone();
            c1.timer.prescaler = prescaler;
            c2.timer.prescaler = prescaler;

            let budget = 1365;
            let mut spent1 = 0;
            while spent1 < budget {
                let ran = c1.step(&mut b1);
                spent1 += ran;
                b1.master += ran;
            }
            let spent2 = c2.run_budget(&mut b2, budget);

            assert_eq!(spent2, spent1, "prescaler={prescaler}");
            assert_eq!(b2.master, b1.master, "prescaler={prescaler}");
            assert_eq!(c2, c1, "prescaler={prescaler}");
            assert_eq!(b2.mem[0x1F_0000..0x1F_0200], b1.mem[0x1F_0000..0x1F_0200]);
        }
    }

    #[test]
    fn run_budget_with_trap_intercepts_low_phys_stubs_and_resumes_execution() {
        struct FlatBus {
            mem: Vec<u8>,
            master: u32,
        }
        impl Bus for FlatBus {
            fn read(&mut self, phys: u32) -> u8 {
                self.mem[(phys as usize) & (self.mem.len() - 1)]
            }
            fn write(&mut self, phys: u32, val: u8) {
                let len = self.mem.len();
                self.mem[(phys as usize) & (len - 1)] = val;
            }
            fn program_ahead(&self, phys: u32) -> Option<&[u8; 4]> {
                let idx = (phys as usize) & (self.mem.len() - 1);
                if (idx & 0x1FFF) > 0x2000 - 4 {
                    return None;
                }
                self.mem.get(idx..)?.first_chunk()
            }
            fn read_is_pure(&self, _phys: u32) -> bool {
                true
            }
            fn advance_master(&mut self, delta: u32) {
                self.master += delta;
            }
        }

        // $E300: JSR $E100 (stub trap); INX; BRA -2 (spin)
        let mut bus = FlatBus { mem: vec![0xEA; 0x20_0000], master: 0 };
        bus.mem[0x0300..0x0306].copy_from_slice(&[0x20, 0x00, 0xE1, 0xE8, 0x80, 0xFE]);

        let mut cpu = Huc6280::new();
        cpu.mpr = [0xFF, 0xF8, 0, 0, 0, 0, 0, 0];
        cpu.pc = 0xE300;
        cpu.s = 0xFF;
        cpu.high_speed = true;

        let mut traps = 0u32;
        let spent = cpu.run_budget_with_trap(&mut bus, 200, 0x0200, |cpu, bus, phys| {
            if phys == 0x0100 {
                traps += 1;
                cpu.a = 0x42;
                // Simulate RTS from stub: pop return address + 1.
                cpu.s = cpu.s.wrapping_add(1);
                let lo = bus.read(0x1F_0100 | cpu.s as u32) as u16;
                cpu.s = cpu.s.wrapping_add(1);
                let hi = bus.read(0x1F_0100 | cpu.s as u32) as u16;
                cpu.pc = ((hi << 8) | lo).wrapping_add(1);
                Some(18)
            } else {
                None
            }
        });

        assert_eq!(traps, 1);
        assert_eq!(cpu.a, 0x42);
        assert_eq!(cpu.x, 1);
        assert_eq!(cpu.pc, 0xE304);
        assert!(spent >= 200);
        assert_eq!(bus.master, spent);
    }
}
