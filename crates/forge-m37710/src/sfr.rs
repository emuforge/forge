//! Internal Special Function Registers (SFRs `0x000000..=0x00007F`), timers, ports, ADC, UART,
//! and Interrupt Control Registers for the Mitsubishi M37710 / M37702.

use crate::{Bus, IrqSource, sfr_addr as sfr, vector};

/// Number of hardware timers (`TA0..TA4` = `0..5`, `TB0..TB2` = `5..8`).
pub const NUM_TIMERS: usize = 8;

/// Number of maskable interrupt sources / ICR registers (`0x0070..=0x007F`).
pub const NUM_ICRS: usize = 16;

/// Number of parallel I/O ports (`P0..P8`).
pub const NUM_PORTS: usize = 9;

/// Number of ADC analog input channels (`AD0..AD7`).
pub const NUM_ADC_CHANNELS: usize = 8;

/// Sentinel cycle count indicating no running timer has an upcoming underflow event.
pub const NO_TIMER_EVENT: u32 = u32::MAX;

/// Single M37710 / M37702 16-bit timer channel (`TA0..TA4` or `TB0..TB2`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Timer {
    /// 16-bit reload latch written by software.
    pub reload: u16,
    /// Current 16-bit down-counter value.
    pub counter: u16,
    /// Timer mode register (`TA0MR..TA4MR`, `TB0MR..TB2MR`).
    pub mode: u8,
    /// Sub-prescaler cycle remainder (`0..prescaler`).
    pub prescale_acc: u16,
    /// Whether this timer is currently counting.
    pub running: bool,
}

impl Timer {
    /// Returns the clock prescaler divisor configured in bits `7..6` of the mode register
    /// (relative to the internal `f2` timer clock):
    /// - `00`: `f2` (`/1`)
    /// - `01`: `f16` (`/8`)
    /// - `10`: `f64` (`/32`)
    /// - `11`: `f512` (`/256`)
    #[inline]
    #[must_use]
    pub const fn prescaler(&self) -> u32 {
        match (self.mode >> 6) & 0x03 {
            0 => 1,
            1 => 8,
            2 => 32,
            _ => 256,
        }
    }

    /// Returns `true` if this timer counts the internal clock (`TMOD1..0` is `0b00` timer mode
    /// or `0b10` one-shot/pulse-period mode), as opposed to external event-counter (`0b01`) or
    /// PWM (`0b11`) modes.
    #[inline]
    #[must_use]
    pub const fn counts_internal_clock(&self) -> bool {
        (self.mode & 0x01) == 0
    }

    /// Returns `true` if this timer is configured in one-shot mode (`TMOD1..0 == 0b10`).
    #[inline]
    #[must_use]
    pub const fn is_one_shot(&self) -> bool {
        (self.mode & 0x03) == 0x02
    }

    /// Cycles remaining until the next underflow, or [`NO_TIMER_EVENT`] if stopped or not driven
    /// by the internal clock.
    #[inline]
    #[must_use]
    pub const fn cycles_until_underflow(&self) -> u32 {
        if !self.running || !self.counts_internal_clock() {
            return NO_TIMER_EVENT;
        }
        let pre = self.prescaler();
        let rem_in_tick = pre.saturating_sub(self.prescale_acc as u32);
        let ticks = (self.counter as u32).saturating_mul(pre);
        ticks.saturating_add(rem_in_tick)
    }

    /// Advances this timer by `elapsed` CPU cycles. Returns `true` if at least one underflow
    /// occurred (generating a timer interrupt request).
    pub fn advance(&mut self, elapsed: u32) -> bool {
        if !self.running || !self.counts_internal_clock() || elapsed == 0 {
            return false;
        }
        let pre = self.prescaler();
        let total = u64::from(self.prescale_acc) + u64::from(elapsed);
        let ticks = total / u64::from(pre);
        self.prescale_acc = (total % u64::from(pre)) as u16;

        if ticks == 0 {
            return false;
        }

        let cur = u64::from(self.counter);
        if ticks <= cur {
            self.counter = (cur - ticks) as u16;
            return false;
        }

        // Underflow occurred!
        if self.is_one_shot() {
            self.counter = 0;
            self.running = false;
            self.prescale_acc = 0;
            return true;
        }

        // Periodic timer mode: auto-reload on every underflow.
        let period = u64::from(self.reload) + 1;
        let after_first = ticks - cur - 1;
        let offset = after_first % period;
        self.counter = (u64::from(self.reload) - offset) as u16;
        true
    }
}

/// Internal SFR peripheral state mapped to Bank 0 `0x000000..=0x00007F`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SfrState {
    /// Parallel port output latches (`P0..P8`).
    pub port_latch: [u8; NUM_PORTS],
    /// Parallel port direction registers (`P0D..P8D`; `1` = output, `0` = input).
    pub port_dir: [u8; NUM_PORTS],
    /// A/D converter control registers (`ADCON0` at `0x1E`, `ADCON1` at `0x1F`).
    pub adcon: [u8; 2],
    /// Latched 10-bit/8-bit A/D conversion results (`AD0..AD7`).
    pub ad_result: [u16; NUM_ADC_CHANNELS],
    /// UART0 register block (`0x30..=0x37`).
    pub uart0: [u8; 8],
    /// UART1 register block (`0x38..=0x3F`).
    pub uart1: [u8; 8],
    /// Count start flag (`TABSR`, `0x40`).
    pub tabsr: u8,
    /// One-shot start flag (`ONSF`, `0x42`).
    pub onsf: u8,
    /// Trigger select register (`TRGSR`, `0x44`).
    pub trgsr: u8,
    /// Up-down count flag (`UDF`, `0x46`).
    pub udf: u8,
    /// 8 hardware timers (`0..5` = `TA0..TA4`, `5..8` = `TB0..TB2`).
    pub timers: [Timer; NUM_TIMERS],
    /// Deferred CPU cycles not yet flushed into [`SfrState::timers`].
    pub timer_cycles_acc: u32,
    /// Cached minimum cycles until any running timer underflows (`NO_TIMER_EVENT` if none).
    pub next_timer_event: u32,
    /// Watchdog timer register (`WDT`, `0x60`).
    pub wdt: u8,
    /// Watchdog timer frequency register (`WDCF`, `0x61`).
    pub wdcf: u8,
    /// Processor mode registers (`PM0` at `0x62`, `PM1` at `0x63`).
    pub pm: [u8; 2],
    /// Interrupt Control Registers (`0x70..=0x7F`: `ADIC` .. `INT0IC`).
    pub icr: [u8; NUM_ICRS],
    /// Cached bitmask of ICR indices (`0..16`) whose `IR` request bit (bit 3) is currently set.
    pub(crate) pending_irq_mask: u16,
    /// Backing storage for reserved/auxiliary SFR addresses in `0x00..=0x7F`.
    pub raw: [u8; 128],
}

impl Default for SfrState {
    fn default() -> Self {
        Self::new()
    }
}

impl SfrState {
    /// Creates freshly reset SFR state.
    #[must_use]
    pub fn new() -> Self {
        let mut s = Self {
            port_latch: [0; NUM_PORTS],
            port_dir: [0; NUM_PORTS],
            adcon: [0; 2],
            ad_result: [0; NUM_ADC_CHANNELS],
            uart0: [0; 8],
            uart1: [0; 8],
            tabsr: 0,
            onsf: 0,
            trgsr: 0,
            udf: 0,
            timers: core::array::from_fn(|_| Timer::default()),
            timer_cycles_acc: 0,
            next_timer_event: NO_TIMER_EVENT,
            wdt: 0,
            wdcf: 0,
            pm: [0; 2],
            icr: [0; NUM_ICRS],
            pending_irq_mask: 0,
            raw: [0; 128],
        };
        // UART transmit buffer empty flags default ready (bit 1 of U0C1/U1C1).
        s.uart0[5] = 0x02;
        s.uart1[5] = 0x02;
        s
    }

    /// Accumulates elapsed CPU cycles into deferred timer accounting and flushes only when a
    /// scheduled timer underflow threshold is reached.
    #[inline(always)]
    pub fn add_cycles(&mut self, cycles: u32) {
        if self.next_timer_event == NO_TIMER_EVENT {
            return;
        }
        self.timer_cycles_acc = self.timer_cycles_acc.saturating_add(cycles);
        if self.timer_cycles_acc >= self.next_timer_event {
            self.flush_timers();
        }
    }

    /// Returns the remaining cycles until the next timer underflow (accounting for any already
    /// accumulated deferred cycles), or [`NO_TIMER_EVENT`] if no timer is running.
    #[inline]
    #[must_use]
    pub fn cycles_to_next_timer(&self) -> u32 {
        if self.next_timer_event == NO_TIMER_EVENT {
            NO_TIMER_EVENT
        } else {
            self.next_timer_event.saturating_sub(self.timer_cycles_acc)
        }
    }

    /// Flushes all deferred cycles into the 8 hardware timers, latches timer interrupt request
    /// (`IR`) flags in `icr`, and recomputes `next_timer_event`.
    pub fn flush_timers(&mut self) {
        let elapsed = self.timer_cycles_acc;
        self.timer_cycles_acc = 0;

        let mut next = NO_TIMER_EVENT;
        for idx in 0..NUM_TIMERS {
            if elapsed > 0 && self.timers[idx].advance(elapsed) {
                // Timer ICR index: TA0=5 (0x75), TA1=6 (0x76), ..., TB2=12 (0x7C).
                let icr_idx = timer_to_icr_index(idx);
                self.icr[icr_idx] |= 0x08;
                self.pending_irq_mask |= 1u16 << icr_idx;
                if !self.timers[idx].running {
                    // One-shot timer completed: clear its TABSR start bit.
                    self.tabsr &= !(1u8 << idx);
                    if idx < 5 {
                        self.onsf &= !(1u8 << idx);
                    }
                }
            }
            let rem = self.timers[idx].cycles_until_underflow();
            if rem < next {
                next = rem;
            }
        }
        self.next_timer_event = next;
    }

    /// Recomputes `next_timer_event` after timer configuration changes (must be called after
    /// `flush_timers`).
    pub fn recompute_next_event(&mut self) {
        let mut next = NO_TIMER_EVENT;
        for t in &self.timers {
            let rem = t.cycles_until_underflow();
            if rem < next {
                next = rem;
            }
        }
        self.next_timer_event = next;
    }

    /// Sets the `IR` request flag (bit 3) for `source`.
    #[inline]
    pub fn assert_irq(&mut self, source: IrqSource) {
        let idx = source.icr_index();
        self.icr[idx] |= 0x08;
        self.pending_irq_mask |= 1u16 << idx;
    }

    /// Clears the `IR` request flag (bit 3) for `source`.
    #[inline]
    pub fn clear_irq(&mut self, source: IrqSource) {
        let idx = source.icr_index();
        self.icr[idx] &= !0x08;
        self.pending_irq_mask &= !(1u16 << idx);
    }

    /// Clears the `IR` request flag (bit 3) by ICR index (`0..16`).
    #[inline(always)]
    pub(crate) fn clear_irq_idx(&mut self, idx: usize) {
        self.icr[idx] &= !0x08;
        self.pending_irq_mask &= !(1u16 << idx);
    }

    /// Recomputes `pending_irq_mask` from `self.icr` (called after savestate load).
    pub(crate) fn recompute_pending_irq_mask(&mut self) {
        let mut mask = 0u16;
        for (idx, &reg) in self.icr.iter().enumerate() {
            if (reg & 0x08) != 0 {
                mask |= 1u16 << idx;
            }
        }
        self.pending_irq_mask = mask;
    }

    /// Finds the highest-priority pending maskable interrupt whose priority level (`ILVL`) is
    /// strictly greater than `ipl`. Returns `Some((icr_index, ilvl))`.
    ///
    /// Hardware tie-breaking favors higher vector address (`INT0` `0xFFF4` highest down to `AD`
    /// `0xFFD6` lowest).
    #[inline(always)]
    #[must_use]
    pub fn highest_pending_irq(&self, ipl: u8) -> Option<(usize, u8)> {
        let mut mask = self.pending_irq_mask;
        if mask == 0 {
            return None;
        }
        let mut best: Option<(usize, u8, u16)> = None;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let lvl = self.icr[idx] & 0x07;
            if lvl > ipl {
                let vec = icr_index_to_vector(idx);
                match best {
                    None => best = Some((idx, lvl, vec)),
                    Some((_, best_lvl, best_vec))
                        if lvl > best_lvl || (lvl == best_lvl && vec > best_vec) =>
                    {
                        best = Some((idx, lvl, vec));
                    }
                    _ => {}
                }
            }
        }
        best.map(|(idx, lvl, _)| (idx, lvl))
    }

    /// Performs an immediate A/D conversion on the configured channel(s) via [`Bus::read_adc`].
    fn trigger_adc(&mut self, bus: &mut impl Bus) {
        let adcon0 = self.adcon[0];
        let adcon1 = self.adcon[1];
        let bits10 = (adcon1 & 0x08) != 0;
        let mask: u16 = if bits10 { 0x03FF } else { 0x00FF };
        let mode = (adcon0 >> 3) & 0x03;

        if mode >= 2 {
            // Sweep mode: sample channels 0..=max_ch.
            let count = match adcon1 & 0x03 {
                0 => 2,
                1 => 4,
                2 => 6,
                _ => 8,
            };
            for (ch, slot) in self.ad_result.iter_mut().enumerate().take(count) {
                *slot = bus.read_adc(ch as u8) & mask;
            }
        } else {
            let ch = usize::from(adcon0 & 0x07);
            self.ad_result[ch] = bus.read_adc(ch as u8) & mask;
        }

        // Clear ADST busy bit in one-shot modes and latch ADC interrupt request (ADIC = 0).
        if (mode & 1) == 0 {
            self.adcon[0] &= !0x40;
        }
        let ad_idx = IrqSource::Adc.icr_index();
        self.icr[ad_idx] |= 0x08;
        self.pending_irq_mask |= 1u16 << ad_idx;
    }

    /// Reads a byte from the internal SFR area (`addr: 0x00..=0x7F`).
    pub fn read(&mut self, bus: &mut impl Bus, addr: u8) -> u8 {
        match addr {
            // Parallel I/O ports P0..P8 and direction registers P0D..P8D.
            sfr::P0 => self.read_port_reg(bus, 0),
            sfr::P1 => self.read_port_reg(bus, 1),
            sfr::P0D => self.port_dir[0],
            sfr::P1D => self.port_dir[1],
            sfr::P2 => self.read_port_reg(bus, 2),
            sfr::P3 => self.read_port_reg(bus, 3),
            sfr::P2D => self.port_dir[2],
            sfr::P3D => self.port_dir[3],
            sfr::P4 => self.read_port_reg(bus, 4),
            sfr::P5 => self.read_port_reg(bus, 5),
            sfr::P4D => self.port_dir[4],
            sfr::P5D => self.port_dir[5],
            sfr::P6 => self.read_port_reg(bus, 6),
            sfr::P7 => self.read_port_reg(bus, 7),
            sfr::P6D => self.port_dir[6],
            sfr::P7D => self.port_dir[7],
            sfr::P8 => self.read_port_reg(bus, 8),
            sfr::P8D => self.port_dir[8],

            // A/D converter control and result registers.
            sfr::ADCON0 => self.adcon[0],
            sfr::ADCON1 => self.adcon[1],
            0x20..=0x2F => {
                let ch = usize::from((addr - 0x20) >> 1);
                let val = self.ad_result[ch];
                if (addr & 1) == 0 { (val & 0xFF) as u8 } else { (val >> 8) as u8 }
            }

            // UART0 & UART1 stubs.
            0x30..=0x37 => self.uart0[usize::from(addr - 0x30)],
            0x38..=0x3F => self.uart1[usize::from(addr - 0x38)],

            // Timer control & counter registers.
            sfr::TABSR => {
                self.flush_timers();
                self.tabsr
            }
            sfr::ONSF => {
                self.flush_timers();
                self.onsf
            }
            sfr::UDF => self.udf,
            0x46..=0x55 => {
                self.flush_timers();
                let idx = usize::from((addr - 0x46) >> 1);
                let val = self.timers[idx].counter;
                if (addr & 1) == 0 { (val & 0xFF) as u8 } else { (val >> 8) as u8 }
            }
            0x56..=0x5D => self.timers[usize::from(addr - 0x56)].mode,

            // Processor mode & watchdog.
            sfr::PM0 => self.pm[0],
            sfr::PM1 => self.pm[1],
            sfr::WDT => self.wdt,
            sfr::WDCF => self.wdcf,

            // Interrupt Control Registers (0x70..=0x7F).
            0x70..=0x7F => {
                if (0x75..=0x7C).contains(&addr) {
                    self.flush_timers();
                }
                self.icr[usize::from(addr - 0x70)]
            }

            _ => self.raw[usize::from(addr)],
        }
    }

    /// Writes a byte to the internal SFR area (`addr: 0x00..=0x7F`).
    pub fn write(&mut self, bus: &mut impl Bus, addr: u8, val: u8) {
        match addr {
            // Parallel I/O ports & direction registers.
            sfr::P0 => self.write_port_reg(bus, 0, val),
            sfr::P1 => self.write_port_reg(bus, 1, val),
            sfr::P0D => self.write_port_dir(bus, 0, val),
            sfr::P1D => self.write_port_dir(bus, 1, val),
            sfr::P2 => self.write_port_reg(bus, 2, val),
            sfr::P3 => self.write_port_reg(bus, 3, val),
            sfr::P2D => self.write_port_dir(bus, 2, val),
            sfr::P3D => self.write_port_dir(bus, 3, val),
            sfr::P4 => self.write_port_reg(bus, 4, val),
            sfr::P5 => self.write_port_reg(bus, 5, val),
            sfr::P4D => self.write_port_dir(bus, 4, val),
            sfr::P5D => self.write_port_dir(bus, 5, val),
            sfr::P6 => self.write_port_reg(bus, 6, val),
            sfr::P7 => self.write_port_reg(bus, 7, val),
            sfr::P6D => self.write_port_dir(bus, 6, val),
            sfr::P7D => self.write_port_dir(bus, 7, val),
            sfr::P8 => self.write_port_reg(bus, 8, val),
            sfr::P8D => self.write_port_dir(bus, 8, val),

            // A/D converter control.
            sfr::ADCON0 => {
                self.adcon[0] = val;
                if (val & 0x40) != 0 {
                    self.trigger_adc(bus);
                }
            }
            sfr::ADCON1 => {
                self.adcon[1] = val;
            }
            0x20..=0x2F => {
                let ch = usize::from((addr - 0x20) >> 1);
                if (addr & 1) == 0 {
                    self.ad_result[ch] = (self.ad_result[ch] & 0xFF00) | u16::from(val);
                } else {
                    self.ad_result[ch] = (self.ad_result[ch] & 0x00FF) | (u16::from(val) << 8);
                }
            }

            // UART0 & UART1 stubs.
            0x30..=0x37 => {
                let off = usize::from(addr - 0x30);
                self.uart0[off] = val;
                if off == 2 {
                    // Transmit buffer write: mark ready & raise UART0 Tx IRQ flag.
                    self.uart0[5] |= 0x02;
                    let idx = IrqSource::Uart0Tx.icr_index();
                    self.icr[idx] |= 0x08;
                    self.pending_irq_mask |= 1u16 << idx;
                }
            }
            0x38..=0x3F => {
                let off = usize::from(addr - 0x38);
                self.uart1[off] = val;
                if off == 2 {
                    self.uart1[5] |= 0x02;
                    let idx = IrqSource::Uart1Tx.icr_index();
                    self.icr[idx] |= 0x08;
                    self.pending_irq_mask |= 1u16 << idx;
                }
            }

            // Timer control & reload registers.
            sfr::TABSR => {
                self.flush_timers();
                let prev = self.tabsr;
                self.tabsr = val;
                for (idx, timer) in self.timers.iter_mut().enumerate() {
                    let bit = 1u8 << idx;
                    let now_on = (val & bit) != 0;
                    let was_on = (prev & bit) != 0;
                    if now_on && !was_on {
                        timer.counter = timer.reload;
                        timer.prescale_acc = 0;
                        timer.running = true;
                    } else if !now_on {
                        timer.running = false;
                    }
                }
                self.recompute_next_event();
            }
            sfr::ONSF => {
                self.flush_timers();
                self.onsf = val;
                for idx in 0..5 {
                    if (val & (1u8 << idx)) != 0 {
                        self.timers[idx].counter = self.timers[idx].reload;
                        self.timers[idx].prescale_acc = 0;
                        self.timers[idx].running = true;
                        self.tabsr |= 1u8 << idx;
                    }
                }
                self.recompute_next_event();
            }
            sfr::UDF => self.udf = val,
            0x46..=0x55 => {
                self.flush_timers();
                let idx = usize::from((addr - 0x46) >> 1);
                let t = &mut self.timers[idx];
                if (addr & 1) == 0 {
                    t.reload = (t.reload & 0xFF00) | u16::from(val);
                } else {
                    t.reload = (t.reload & 0x00FF) | (u16::from(val) << 8);
                }
                if !t.running {
                    t.counter = t.reload;
                }
                self.recompute_next_event();
            }
            0x56..=0x5D => {
                self.flush_timers();
                let idx = usize::from(addr - 0x56);
                self.timers[idx].mode = val;
                self.recompute_next_event();
            }

            // Processor mode & watchdog.
            sfr::PM0 => self.pm[0] = val,
            sfr::PM1 => self.pm[1] = val,
            sfr::WDT => self.wdt = val,
            sfr::WDCF => self.wdcf = val,

            // Interrupt Control Registers (0x70..=0x7F).
            0x70..=0x7F => {
                if (0x75..=0x7C).contains(&addr) {
                    self.flush_timers();
                }
                let idx = usize::from(addr - 0x70);
                // Bits 4..0 writable (polarity, IR request, 3-bit priority level).
                let v = val & 0x1F;
                self.icr[idx] = v;
                if (v & 0x08) != 0 {
                    self.pending_irq_mask |= 1u16 << idx;
                } else {
                    self.pending_irq_mask &= !(1u16 << idx);
                }
            }

            _ => self.raw[usize::from(addr)] = val,
        }
    }

    #[inline]
    fn read_port_reg(&self, bus: &mut impl Bus, port: usize) -> u8 {
        let dir = self.port_dir[port];
        let ext = bus.read_port(port as u8);
        (self.port_latch[port] & dir) | (ext & !dir)
    }

    #[inline]
    fn write_port_reg(&mut self, bus: &mut impl Bus, port: usize, val: u8) {
        self.port_latch[port] = val;
        bus.write_port(port as u8, val & self.port_dir[port]);
    }

    #[inline]
    fn write_port_dir(&mut self, bus: &mut impl Bus, port: usize, val: u8) {
        self.port_dir[port] = val;
        if val != 0 {
            bus.write_port(port as u8, self.port_latch[port] & val);
        }
    }
}

/// Maps timer index (`0..5` = `TA0..TA4`, `5..8` = `TB0..TB2`) to its ICR index in `0..16`.
#[inline]
#[must_use]
pub const fn timer_to_icr_index(timer_idx: usize) -> usize {
    // TA0=0 -> ICR 5 (0x75), TA1=1 -> 6 (0x76), ..., TB2=7 -> 12 (0x7C).
    5 + timer_idx
}

/// Maps an ICR index (`0..16`, corresponding to `0x0070..=0x007F`) to its Bank 0 interrupt
/// vector address (`0xFFD6..=0xFFF4`).
#[inline]
#[must_use]
pub const fn icr_index_to_vector(icr_idx: usize) -> u16 {
    const TABLE: [u16; NUM_ICRS] = [
        vector::AD,       // 0x70: ADIC
        vector::UART0_TX, // 0x71: S0TIC
        vector::UART0_RX, // 0x72: S0RIC
        vector::UART1_TX, // 0x73: S1TIC
        vector::UART1_RX, // 0x74: S1RIC
        vector::TIMER_A0, // 0x75: TA0IC
        vector::TIMER_A1, // 0x76: TA1IC
        vector::TIMER_A2, // 0x77: TA2IC
        vector::TIMER_A3, // 0x78: TA3IC
        vector::TIMER_A4, // 0x79: TA4IC
        vector::TIMER_B0, // 0x7A: TB0IC
        vector::TIMER_B1, // 0x7B: TB1IC
        vector::TIMER_B2, // 0x7C: TB2IC
        vector::INT0,     // 0x7D: INT0IC
        vector::INT1,     // 0x7E: INT1IC
        vector::INT2,     // 0x7F: INT2IC
    ];
    TABLE[icr_idx]
}
