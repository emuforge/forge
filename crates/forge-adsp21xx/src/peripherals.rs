//! On-chip peripherals (`DM 0x3FE0..=0x3FFF`), Programmable Timer, SPORT1/SPORT0 autobuffer
//! DMA, and interrupt controller for [`Adsp21xx`].

use crate::{Adsp21xx, Bus, icntl, imask, mmio, mstat};

/// `SYSCTRL` (`DM 0x3FFF`) bit enabling `SPORT1` (bit 11).
const SYSCTRL_SPORT1_EN: u16 = 1 << 11;
/// `SYSCTRL` (`DM 0x3FFF`) bit enabling `SPORT0` on 2101/2115 (bit 12).
const SYSCTRL_SPORT0_EN: u16 = 1 << 12;
/// `SPORTx_CTRL` bit enabling internal serial clock (`ISCLK`, bit 14).
const SPORT_ISCLK: u16 = 1 << 14;
/// `SPORTx_CTRL` bit enabling internal receive frame sync (`IRFS`, bit 9).
const SPORT_IRFS: u16 = 1 << 9;
/// `SPORTx_AUTOBUF` bit enabling receive autobuffer DMA (bit 0).
const AUTOBUF_RX_EN: u16 = 1 << 0;
/// `SPORTx_AUTOBUF` bit enabling transmit autobuffer DMA (bit 1).
const AUTOBUF_TX_EN: u16 = 1 << 1;

impl Adsp21xx {
    /// Read a 16-bit Data Memory word, intercepting on-chip control registers `0x3FE0..=0x3FFF`.
    #[inline]
    pub(crate) fn read_dm_mem<B: Bus>(&mut self, bus: &mut B, addr: u16) -> u16 {
        let a = addr & 0x3FFF;
        if a >= mmio::BASE {
            self.periph.ctrl_regs[(a - mmio::BASE) as usize]
        } else {
            bus.read_dm(a)
        }
    }

    /// Write a 16-bit Data Memory word, intercepting on-chip control registers `0x3FE0..=0x3FFF`.
    #[inline]
    pub(crate) fn write_dm_mem<B: Bus>(&mut self, bus: &mut B, addr: u16, val: u16) {
        let a = addr & 0x3FFF;
        if a >= mmio::BASE {
            let idx = (a - mmio::BASE) as usize;
            self.periph.ctrl_regs[idx] = val;
            match a {
                mmio::TSCALE => {
                    self.periph.timer_prescale = val & 0x00FF;
                }
                mmio::SPORT1_AUTOBUF => {
                    if (val & AUTOBUF_TX_EN) != 0 {
                        self.periph.tx1_active = true;
                    }
                }
                mmio::SPORT0_AUTOBUF if self.model.has_sport0() && (val & AUTOBUF_TX_EN) != 0 => {
                    self.periph.tx0_active = true;
                }
                mmio::SYSCTRL
                | mmio::SPORT1_CTRL
                | mmio::SPORT1_SCLKDIV
                | mmio::SPORT1_RFSDIV
                | mmio::SPORT0_CTRL
                | mmio::SPORT0_SCLKDIV
                | mmio::SPORT0_RFSDIV => {
                    self.recompute_sport_periods();
                }
                _ => {}
            }
        } else {
            bus.write_dm(a, val);
        }
    }

    /// Compute the serial word period in DSP cycles for a SPORT when `ISCLK == 1`.
    /// Returns `None` if the SPORT is disabled or uses an external serial clock (`ISCLK == 0`).
    #[inline]
    fn sport_word_cycles(
        &self,
        enable_bit: u16,
        ctrl_addr: u16,
        sclk_addr: u16,
        rfs_addr: u16,
    ) -> Option<u32> {
        let sysctrl = self.ctrl_reg(mmio::SYSCTRL);
        if (sysctrl & enable_bit) == 0 {
            return None;
        }
        let ctrl = self.ctrl_reg(ctrl_addr);
        if (ctrl & SPORT_ISCLK) == 0 {
            return None;
        }
        let slen = u32::from(ctrl & 0x000F) + 1;
        let sclkdiv = u32::from(self.ctrl_reg(sclk_addr)) + 1;
        let bit_cycles = sclkdiv.saturating_mul(2);
        let frame_bits = if (ctrl & SPORT_IRFS) != 0 {
            let rfs = u32::from(self.ctrl_reg(rfs_addr)) + 1;
            rfs.max(slen)
        } else {
            slen
        };
        Some(bit_cycles.saturating_mul(frame_bits).max(1))
    }

    /// Compute how many cycles until the next Timer or SPORT internal event (used for `IDLE`
    /// fast-forwarding in [`Adsp21xx::run`]).
    pub(crate) fn cycles_until_next_peripheral_event(&self) -> u32 {
        let mut min_cyc = u32::MAX;

        // Timer event.
        if (self.mstat & mstat::TIMER) != 0 {
            let tscale = u32::from(self.ctrl_reg(mmio::TSCALE) & 0x00FF) + 1;
            let tcount = u32::from(self.ctrl_reg(mmio::TCOUNT));
            let prescale = u32::from(self.periph.timer_prescale);
            // Cycles until prescale expires + remaining full TCOUNT ticks.
            let ticks_to_zero = if tcount == 0 { 0x1_0000u32 } else { tcount };
            let cyc = prescale + 1 + (ticks_to_zero - 1).saturating_mul(tscale);
            min_cyc = min_cyc.min(cyc.max(1));
        }

        // SPORT1 internal clock event.
        if let Some(period) = self.sport_word_cycles(
            SYSCTRL_SPORT1_EN,
            mmio::SPORT1_CTRL,
            mmio::SPORT1_SCLKDIV,
            mmio::SPORT1_RFSDIV,
        ) {
            let rem = period.saturating_sub(self.periph.sport1_accum).max(1);
            min_cyc = min_cyc.min(rem);
        }

        // SPORT0 internal clock event (2101/2115).
        if self.model.has_sport0()
            && let Some(period) = self.sport_word_cycles(
                SYSCTRL_SPORT0_EN,
                mmio::SPORT0_CTRL,
                mmio::SPORT0_SCLKDIV,
                mmio::SPORT0_RFSDIV,
            )
        {
            let rem = period.saturating_sub(self.periph.sport0_accum).max(1);
            min_cyc = min_cyc.min(rem);
        }

        min_cyc
    }

    /// Recomputes cached internal-clock SPORT word periods after MMIO writes or state load.
    #[inline]
    pub(crate) fn recompute_sport_periods(&mut self) {
        self.periph.sport1_period = self
            .sport_word_cycles(
                SYSCTRL_SPORT1_EN,
                mmio::SPORT1_CTRL,
                mmio::SPORT1_SCLKDIV,
                mmio::SPORT1_RFSDIV,
            )
            .unwrap_or(0);
        self.periph.sport0_period = if self.model.has_sport0() {
            self.sport_word_cycles(
                SYSCTRL_SPORT0_EN,
                mmio::SPORT0_CTRL,
                mmio::SPORT0_SCLKDIV,
                mmio::SPORT0_RFSDIV,
            )
            .unwrap_or(0)
        } else {
            0
        };
    }

    /// Single-cycle hot-path peripheral advance (identical to `tick_peripherals(bus, 1)`).
    #[inline(always)]
    pub(crate) fn tick_peripherals_one<B: Bus>(&mut self, bus: &mut B) {
        if (self.mstat & mstat::TIMER) != 0 {
            if self.periph.timer_prescale > 0 {
                self.periph.timer_prescale -= 1;
            } else {
                self.tick_timer(1);
            }
        }
        let p1 = self.periph.sport1_period;
        if p1 != 0 {
            let next = self.periph.sport1_accum + 1;
            if next < p1 {
                self.periph.sport1_accum = next;
            } else {
                self.periph.sport1_accum = 0;
                self.sport1_transfer_word(bus);
            }
        }
        let p0 = self.periph.sport0_period;
        if p0 != 0 {
            let next = self.periph.sport0_accum + 1;
            if next < p0 {
                self.periph.sport0_accum = next;
            } else {
                self.periph.sport0_accum = 0;
                self.sport0_transfer_word(bus);
            }
        }
    }

    #[cold]
    fn tick_sports<B: Bus>(&mut self, bus: &mut B, cycles: u32) {
        let p1 = self.periph.sport1_period;
        if p1 != 0 {
            self.periph.sport1_accum = self.periph.sport1_accum.saturating_add(cycles);
            while self.periph.sport1_accum >= p1 {
                self.periph.sport1_accum -= p1;
                self.sport1_transfer_word(bus);
            }
        }
        let p0 = self.periph.sport0_period;
        if p0 != 0 {
            self.periph.sport0_accum = self.periph.sport0_accum.saturating_add(cycles);
            while self.periph.sport0_accum >= p0 {
                self.periph.sport0_accum -= p0;
                self.sport0_transfer_word(bus);
            }
        }
    }

    /// Advance on-chip Timer and SPORT peripherals by `cycles` DSP clock cycles.
    pub(crate) fn tick_peripherals<B: Bus>(&mut self, bus: &mut B, cycles: u32) {
        if cycles == 0 {
            return;
        }

        // Programmable Timer.
        if (self.mstat & mstat::TIMER) != 0 {
            self.tick_timer(cycles);
        }

        if (self.periph.sport1_period | self.periph.sport0_period) != 0 {
            self.tick_sports(bus, cycles);
        }
    }

    /// Advance the Programmable Timer (`TSCALE`, `TCOUNT`, `TPERIOD`) by `cycles` clocks.
    #[cold]
    fn tick_timer(&mut self, mut cycles: u32) {
        let tscale = self.ctrl_reg(mmio::TSCALE) & 0x00FF;
        let tperiod = self.ctrl_reg(mmio::TPERIOD);
        let tcount_idx = (mmio::TCOUNT - mmio::BASE) as usize;

        while cycles > 0 {
            let pre = u32::from(self.periph.timer_prescale);
            if cycles <= pre {
                self.periph.timer_prescale -= cycles as u16;
                return;
            }
            cycles -= pre + 1;
            self.periph.timer_prescale = tscale;

            let tc = self.periph.ctrl_regs[tcount_idx];
            if tc <= 1 {
                self.periph.ctrl_regs[tcount_idx] = tperiod;
                self.irq_latch |= imask::TIMER;
            } else {
                self.periph.ctrl_regs[tcount_idx] = tc - 1;
            }
        }
    }

    /// Perform one `SPORT1` TX/RX serial word transfer (autobuffer DMA or direct TX1/RX1).
    #[cold]
    pub(crate) fn sport1_transfer_word<B: Bus>(&mut self, bus: &mut B) {
        let autobuf = self.ctrl_reg(mmio::SPORT1_AUTOBUF);

        // Transmit path.
        if (autobuf & AUTOBUF_TX_EN) != 0 {
            if self.periph.tx1_active {
                let i_idx = usize::from((autobuf >> 9) & 7);
                let dag_base = if i_idx < 4 { 0 } else { 4 };
                let m_idx = dag_base + usize::from((autobuf >> 7) & 3);
                let addr = self.dag_effective_addr(i_idx);
                let word = self.read_dm_mem(bus, addr);
                self.periph.tx1 = word;
                bus.sport1_tx(word);
                if self.dag_modify(i_idx, m_idx) {
                    self.irq_latch |= imask::SPORT1_TX_IRQ1;
                }
            }
        } else if self.periph.tx1_active {
            let word = self.periph.tx1;
            self.periph.tx1_active = false;
            bus.sport1_tx(word);
            self.irq_latch |= imask::SPORT1_TX_IRQ1;
        }

        // Receive path.
        if let Some(rx_word) = bus.sport1_rx() {
            self.periph.rx1 = rx_word;
            if (autobuf & AUTOBUF_RX_EN) != 0 {
                let i_idx = usize::from((autobuf >> 4) & 7);
                let dag_base = if i_idx < 4 { 0 } else { 4 };
                let m_idx = dag_base + usize::from((autobuf >> 2) & 3);
                let addr = self.dag_effective_addr(i_idx);
                self.write_dm_mem(bus, addr, rx_word);
                if self.dag_modify(i_idx, m_idx) {
                    self.irq_latch |= imask::SPORT1_RX_IRQ0;
                }
            } else {
                self.irq_latch |= imask::SPORT1_RX_IRQ0;
            }
        }
    }

    /// Perform one `SPORT0` TX/RX serial word transfer (ADSP-2101 / ADSP-2115).
    #[cold]
    fn sport0_transfer_word<B: Bus>(&mut self, bus: &mut B) {
        let autobuf = self.ctrl_reg(mmio::SPORT0_AUTOBUF);

        if (autobuf & AUTOBUF_TX_EN) != 0 {
            if self.periph.tx0_active {
                let i_idx = usize::from((autobuf >> 9) & 7);
                let dag_base = if i_idx < 4 { 0 } else { 4 };
                let m_idx = dag_base + usize::from((autobuf >> 7) & 3);
                let addr = self.dag_effective_addr(i_idx);
                let word = self.read_dm_mem(bus, addr);
                self.periph.tx0 = word;
                bus.sport0_tx(word);
                if self.dag_modify(i_idx, m_idx) {
                    self.irq_latch |= imask::SPORT0_TX;
                }
            }
        } else if self.periph.tx0_active {
            let word = self.periph.tx0;
            self.periph.tx0_active = false;
            bus.sport0_tx(word);
            self.irq_latch |= imask::SPORT0_TX;
        }

        if let Some(rx_word) = bus.sport0_rx() {
            self.periph.rx0 = rx_word;
            if (autobuf & AUTOBUF_RX_EN) != 0 {
                let i_idx = usize::from((autobuf >> 4) & 7);
                let dag_base = if i_idx < 4 { 0 } else { 4 };
                let m_idx = dag_base + usize::from((autobuf >> 2) & 3);
                let addr = self.dag_effective_addr(i_idx);
                self.write_dm_mem(bus, addr, rx_word);
                if self.dag_modify(i_idx, m_idx) {
                    self.irq_latch |= imask::SPORT0_RX;
                }
            } else {
                self.irq_latch |= imask::SPORT0_RX;
            }
        }
    }

    /// Returns `true` if any pending interrupt is currently unmasked in `IMASK`.
    #[inline]
    pub(crate) fn has_serviceable_irq(&self) -> bool {
        (self.effective_pending_irqs() & self.imask & imask::MASK) != 0
    }

    /// Combine latched interrupts with level-sensitive external IRQ lines.
    #[inline]
    fn effective_pending_irqs(&self) -> u8 {
        let mut p = self.irq_latch & imask::MASK;
        let sport1_en = (self.ctrl_reg(mmio::SYSCTRL) & SYSCTRL_SPORT1_EN) != 0;
        if !sport1_en {
            if (self.irq_lines & 1) != 0 && (self.icntl & icntl::IRQ0_EDGE) == 0 {
                p |= imask::SPORT1_RX_IRQ0;
            }
            if (self.irq_lines & 2) != 0 && (self.icntl & icntl::IRQ1_EDGE) == 0 {
                p |= imask::SPORT1_TX_IRQ1;
            }
        }
        if (self.irq_lines & 4) != 0 && (self.icntl & icntl::IRQ2_EDGE) == 0 {
            p |= imask::IRQ2;
        }
        p
    }

    /// Check for the highest-priority enabled pending interrupt and vector to it if present.
    #[cold]
    pub(crate) fn check_and_service_irq(&mut self) -> bool {
        let active = self.effective_pending_irqs() & self.imask & imask::MASK;
        if active == 0 {
            return false;
        }

        // Priority order: bit 5 (IRQ2, 0x0004) down to bit 0 (TIMER, 0x0018).
        let bit = 7 - active.leading_zeros() as u8;
        let mask_bit = 1u8 << bit;
        self.irq_latch &= !mask_bit;

        // Push current PC and status (ASTAT, MSTAT, IMASK).
        self.push_pc(self.pc);
        self.push_status();

        // Update IMASK per ICNTL.NEST.
        if (self.icntl & icntl::NEST) != 0 {
            // Nested: mask this bit and all lower-priority bits.
            let lower_and_self = (1u8 << (bit + 1)) - 1;
            self.imask &= !lower_and_self;
        } else {
            // Non-nested: disable all interrupts.
            self.imask = 0;
        }

        // Vector address: bit 5 -> 0x0004, bit 4 -> 0x0008, ..., bit 0 -> 0x0018.
        self.pc = 0x0004 + u16::from(5 - bit) * 4;
        true
    }
}
