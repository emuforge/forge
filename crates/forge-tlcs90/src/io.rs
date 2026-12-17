//! Integrated TMP90840 / TMP90841 / TMP90844 MCU peripherals:
//! internal I/O SFRs (`0xFFC0..=0xFFFF`), 8-bit timers `T0..T3`, 16-bit timer `T4`,
//! watchdog timer, interrupt controller, I/O ports `P0..P8`, bank registers `BX`/`BY`,
//! serial interface, and A/D converter registers.

use crate::{Bank, Bus, Cpu, Irq, inteh, intel, sfr, t4mod, tmod, trun, vector};

impl Cpu {
    /// Reads an internal Special Function Register at `0xFFC0..=0xFFFF`.
    pub(crate) fn read_sfr(&mut self, addr: u16, bus: &mut impl Bus) -> u8 {
        match addr {
            sfr::P0 => bus.read_port(0),
            sfr::P1 => bus.read_port(1),
            // 0xFFC2 is P01CR on write, IRFL on read.
            sfr::IRFL => self.irfl,
            // 0xFFC3 is IRFH on read (top 3 interrupt sources in bits 2..=0).
            sfr::IRFH => self.irfh & 0x07,
            sfr::P2 => bus.read_port(2),
            sfr::P2CR => self.p2cr,
            sfr::P3 => bus.read_port(3),
            sfr::P3CR => self.p3cr,
            sfr::P4 => bus.read_port(4),
            sfr::P4CR => self.p4cr,
            sfr::P5 => bus.read_port(5),
            sfr::SMMOD => self.smmod,
            sfr::P6 => bus.read_port(6),
            sfr::P7 => bus.read_port(7),
            sfr::P67CR => self.p67cr,
            sfr::SMCR => self.smcr,
            sfr::P8 => bus.read_port(8),
            sfr::P8CR => self.p8cr,
            sfr::WDMOD => self.wdmod,
            sfr::WDCR => 0xFF,
            // TREG0..TREG3 are write-only on silicon; return stored value for observability.
            sfr::TREG0 => self.treg[0],
            sfr::TREG1 => self.treg[1],
            sfr::TREG2 => self.treg[2],
            sfr::TREG3 => self.treg[3],
            sfr::TCLK => self.tclk,
            sfr::TFFCR => self.tffcr,
            sfr::TMOD => self.tmod,
            sfr::TRUN => self.trun,
            sfr::CAP1L => self.cap1 as u8,
            sfr::CAP1H => (self.cap1 >> 8) as u8,
            sfr::CAP2L => self.cap2 as u8,
            sfr::CAP2H => (self.cap2 >> 8) as u8,
            sfr::TREG4L => self.treg4 as u8,
            sfr::TREG4H => (self.treg4 >> 8) as u8,
            sfr::TREG5L => self.treg5 as u8,
            sfr::TREG5H => (self.treg5 >> 8) as u8,
            sfr::T4MOD => self.t4mod,
            sfr::T4FFCR => self.t4ffcr,
            sfr::INTEL => self.intel,
            sfr::INTEH => self.inteh,
            sfr::DMAEH => self.dmaeh,
            sfr::SCMOD => self.scmod,
            sfr::SCCR => self.sccr,
            sfr::SCBUF => {
                // Reading SCBUF returns the received serial byte and clears rx-ready.
                self.sccr &= !0x01;
                self.scbuf_rx
            }
            sfr::BX => self.bx,
            sfr::BY => self.by,
            sfr::ADREG => self.adreg,
            sfr::ADMOD => self.admod,
            _ => 0xFF,
        }
    }

    /// Writes an internal Special Function Register at `0xFFC0..=0xFFFF`.
    pub(crate) fn write_sfr(&mut self, addr: u16, val: u8, bus: &mut impl Bus) {
        match addr {
            sfr::P0 => {
                self.port_latch[0] = val;
                bus.write_port(0, val);
            }
            sfr::P1 => {
                self.port_latch[1] = val;
                bus.write_port(1, val);
            }
            // 0xFFC2 is P01CR on write.
            sfr::P01CR => {
                self.p01cr = val;
            }
            sfr::IRFH => {
                // Read-only on hardware; ignore writes.
            }
            sfr::P2 => {
                self.port_latch[2] = val;
                bus.write_port(2, val);
            }
            sfr::P2CR => self.p2cr = val,
            sfr::P3 => {
                self.port_latch[3] = val;
                bus.write_port(3, val);
            }
            sfr::P3CR => self.p3cr = val,
            sfr::P4 => {
                self.port_latch[4] = val;
                bus.write_port(4, val);
            }
            sfr::P4CR => self.p4cr = val,
            sfr::P5 => {
                // Port 5 is input-only on TMP90840/841/844; still notify bus for completeness.
                self.port_latch[5] = val;
                bus.write_port(5, val);
            }
            sfr::SMMOD => self.smmod = val,
            sfr::P6 => {
                self.port_latch[6] = val;
                bus.write_port(6, val);
            }
            sfr::P7 => {
                self.port_latch[7] = val;
                bus.write_port(7, val);
            }
            sfr::P67CR => self.p67cr = val,
            sfr::SMCR => self.smcr = val,
            sfr::P8 => {
                self.port_latch[8] = val;
                bus.write_port(8, val);
            }
            sfr::P8CR => self.p8cr = val,
            sfr::WDMOD => {
                self.wdmod = val;
                if (val & 0x80) != 0 {
                    self.wdt_enabled = true;
                }
            }
            sfr::WDCR => {
                if val == 0x4E {
                    // Clear watchdog counter.
                    self.wdt_cnt = 0;
                    self.wdt_pending = false;
                } else if val == 0xB1 && (self.wdmod & 0x80) == 0 {
                    // Disable watchdog timer (only permitted when WDMOD.WDTE == 0).
                    self.wdt_enabled = false;
                    self.wdt_cnt = 0;
                    self.wdt_pending = false;
                }
            }
            sfr::TREG0 => self.treg[0] = val,
            sfr::TREG1 => self.treg[1] = val,
            sfr::TREG2 => self.treg[2] = val,
            sfr::TREG3 => self.treg[3] = val,
            sfr::TCLK => self.tclk = val,
            sfr::TFFCR => {
                self.tffcr = val;
                match (val >> 2) & 0x03 {
                    0x00 => self.tff1 = !self.tff1,
                    0x01 => self.tff1 = true,
                    0x02 => self.tff1 = false,
                    _ => {}
                }
                match (val >> 6) & 0x03 {
                    0x00 => self.tff3 = !self.tff3,
                    0x01 => self.tff3 = true,
                    0x02 => self.tff3 = false,
                    _ => {}
                }
            }
            sfr::TMOD => self.tmod = val,
            sfr::TRUN => {
                self.trun = val;
                if (val & trun::T0RUN) == 0 {
                    self.t_cnt[0] = 0;
                    if (self.tmod & tmod::T01M_MASK) == tmod::T01_16BIT {
                        self.t_cnt[1] = 0;
                    }
                }
                if (val & trun::T1RUN) == 0 {
                    self.t_cnt[1] = 0;
                }
                if (val & trun::T2RUN) == 0 {
                    self.t_cnt[2] = 0;
                    if (self.tmod & tmod::T23M_MASK) == tmod::T23_16BIT {
                        self.t_cnt[3] = 0;
                    }
                }
                if (val & trun::T3RUN) == 0 {
                    self.t_cnt[3] = 0;
                }
                if (val & trun::T4RUN) == 0 {
                    self.t4_cnt = 0;
                }
                if (val & trun::PRRUN) == 0 {
                    self.prescaler = 0;
                }
            }
            sfr::CAP1L | sfr::CAP1H | sfr::CAP2L | sfr::CAP2H => {
                // Capture registers are read-only.
            }
            sfr::TREG4L => self.treg4 = (self.treg4 & 0xFF00) | u16::from(val),
            sfr::TREG4H => self.treg4 = (self.treg4 & 0x00FF) | (u16::from(val) << 8),
            sfr::TREG5L => self.treg5 = (self.treg5 & 0xFF00) | u16::from(val),
            sfr::TREG5H => self.treg5 = (self.treg5 & 0x00FF) | (u16::from(val) << 8),
            sfr::T4MOD => {
                self.t4mod = val;
                // Bit 5 == 0 triggers a software capture into CAP1 on TMP90840/841.
                if (val & t4mod::CAP1IN) == 0 {
                    self.cap1 = self.t4_cnt;
                }
            }
            sfr::T4FFCR => {
                self.t4ffcr = val;
                match val & 0x03 {
                    0x00 => self.tff4 = !self.tff4,
                    0x01 => self.tff4 = true,
                    0x02 => self.tff4 = false,
                    _ => {}
                }
                match (val >> 4) & 0x03 {
                    0x00 => self.tff5 = !self.tff5,
                    0x01 => self.tff5 = true,
                    0x02 => self.tff5 = false,
                    _ => {}
                }
            }
            sfr::INTEL => {
                self.intel = val;
                // Clearing an enable bit clears the corresponding request latch.
                self.irfl &= self.intel;
            }
            sfr::INTEH => {
                self.inteh = val;
                // Clearing an enable bit clears the corresponding request latch.
                self.irfh &= self.inteh & 0x07;
            }
            sfr::DMAEH => self.dmaeh = val,
            sfr::SCMOD => self.scmod = val,
            sfr::SCCR => self.sccr = val,
            sfr::SCBUF => {
                self.scbuf_tx = val;
                bus.serial_tx(val);
                self.raise_irq(Irq::IntTx);
            }
            sfr::BX => {
                self.bx = val & 0x0F;
                bus.write_bank(Bank::Bx, self.bx);
            }
            sfr::BY => {
                self.by = val & 0x0F;
                bus.write_bank(Bank::By, self.by);
            }
            sfr::ADREG => {
                // Read-only A/D conversion result.
            }
            sfr::ADMOD => {
                self.admod = val;
                // Bit 2 (ADCS) starts A/D conversion; complete immediately and latch INTAD.
                if (val & 0x04) != 0 {
                    let ch = val & 0x03;
                    self.adreg = bus.read_adc(ch);
                    // Clear BUSY (bit 6), set EOCF (bit 7), clear ADCS (bit 2).
                    self.admod = (val & !0x44) | 0x80;
                    self.raise_irq(Irq::IntAd);
                }
            }
            _ => {}
        }
    }

    /// Latches a maskable interrupt request into `IRFH` or `IRFL` if its enable bit
    /// in `INTEH` or `INTEL` is set.
    #[inline]
    pub(crate) fn raise_irq(&mut self, irq: Irq) {
        match irq {
            Irq::Int0 => self.irfh |= self.inteh & inteh::INT0,
            Irq::IntT0 => self.irfh |= self.inteh & inteh::INTT0,
            Irq::IntT1 => self.irfh |= self.inteh & inteh::INTT1,
            // INTAD and INTT2 share one request, `INTEH` `ADIS` (bit 3) choosing the source.
            Irq::IntAd if self.inteh & 0x08 != 0 => self.irfl |= self.intel & intel::INTAD,
            Irq::IntT2 if self.inteh & 0x08 == 0 => self.irfl |= self.intel & intel::INTT2,
            Irq::IntAd | Irq::IntT2 => {}
            Irq::IntT3 => self.irfl |= self.intel & intel::INTT3,
            Irq::Int1 => self.irfl |= self.intel & intel::INT1,
            Irq::IntT4 => self.irfl |= self.intel & intel::INTT4,
            Irq::IntT5 => self.irfl |= self.intel & intel::INTT5,
            Irq::Int2 => self.irfl |= self.intel & intel::INT2,
            Irq::IntRx => self.irfl |= self.intel & intel::INTRX,
            Irq::IntTx => self.irfl |= self.intel & intel::INTTX,
        }
    }

    /// Returns the vector address of the highest-priority pending maskable interrupt
    /// and clears its request flag, or `None` if no enabled maskable interrupt is pending.
    pub(crate) fn take_pending_maskable_irq(&mut self) -> Option<u16> {
        // Re-assert INT0 if configured as level-sensitive and line is still active.
        if self.int0_level_triggered && self.int0_line {
            self.raise_irq(Irq::Int0);
        }
        let pending =
            (u16::from(self.irfh & self.inteh & 0x07) << 8) | u16::from(self.irfl & self.intel);
        if pending == 0 {
            return None;
        }
        let idx = (pending.leading_zeros() as u16) - 5;
        let bit_mask = 0x0400u16 >> idx;
        if idx < 3 {
            self.irfh &= !((bit_mask >> 8) as u8);
        } else {
            self.irfl &= !(bit_mask as u8);
        }
        Some(vector::INT0 + idx * 8)
    }

    /// Returns `true` if any enabled maskable interrupt is currently pending.
    #[inline]
    pub(crate) fn has_pending_maskable_irq(&self) -> bool {
        if self.int0_level_triggered && self.int0_line && (self.inteh & inteh::INT0) != 0 {
            return true;
        }
        (self.irfh & self.inteh & 0x07) != 0 || (self.irfl & self.intel) != 0
    }

    /// Advances internal prescaler, 8-bit timers `T0..T3`, 16-bit timer `T4`, and the
    /// watchdog timer by `states` TLCS-90 CPU states (`1 state = 2 oscillator clocks`).
    pub(crate) fn tick_peripherals(&mut self, states: u32) {
        // Watchdog timer runs off the main state clock independently of PRRUN.
        if self.wdt_enabled {
            let period: u32 = match (self.wdmod >> 5) & 0x03 {
                0 => 1 << 14,
                1 => 1 << 16,
                2 => 1 << 18,
                _ => 1 << 20,
            };
            self.wdt_cnt = self.wdt_cnt.saturating_add(states);
            if self.wdt_cnt >= period {
                self.wdt_cnt -= period;
                self.wdt_pending = true;
            }
        }

        // Prescaler ticks:
        // phiT1   = fc/16   = 1 tick per 8 states    (>> 3)
        // phiT4   = fc/64   = 1 tick per 32 states   (>> 5)
        // phiT16  = fc/256  = 1 tick per 128 states  (>> 7)
        // phiT256 = fc/4096 = 1 tick per 2048 states (>> 11)
        let (phi_t1, phi_t4, phi_t16) = if (self.trun & trun::PRRUN) != 0 {
            let old = u32::from(self.prescaler);
            let new = old + states;
            let t1 = (new >> 3) - (old >> 3);
            let t4 = (new >> 5) - (old >> 5);
            let t16 = (new >> 7) - (old >> 7);
            self.prescaler = (new & 0x07FF) as u16;
            (t1, t4, t16)
        } else {
            (0, 0, 0)
        };

        if phi_t1 == 0 && phi_t4 == 0 && phi_t16 == 0 {
            return;
        }

        let pick = |sel: u8| -> u32 {
            match sel & 0x03 {
                1 => phi_t1,
                2 => phi_t4,
                3 => phi_t16,
                _ => 0,
            }
        };

        // --- Timers 0 and 1 ---
        let t01_mode = (self.tmod >> 2) & 0x03;
        if t01_mode == 0x01 {
            // 16-bit cascaded mode: T0 = low byte, T1 = high byte, clocked by T0CLK.
            if (self.trun & trun::T0RUN) != 0 {
                let ticks = pick(self.tclk & 0x03);
                self.clock_timer01_16bit(ticks);
            }
        } else {
            // Independent 8-bit mode (or PPG/PWM): T0 runs on T0CLK, T1 on T1CLK (00 = T0 match).
            let mut t0_matches = 0u32;
            if (self.trun & trun::T0RUN) != 0 {
                let ticks = pick(self.tclk & 0x03);
                t0_matches = self.clock_timer0_8bit(ticks);
            }
            if (self.trun & trun::T1RUN) != 0 {
                let t1_sel = (self.tclk >> 2) & 0x03;
                let ticks = if t1_sel == 0 { t0_matches } else { pick(t1_sel) };
                self.clock_timer1_8bit(ticks);
            }
        }

        // --- Timers 2 and 3 ---
        let t23_mode = (self.tmod >> 4) & 0x03;
        if t23_mode == 0x01 {
            // 16-bit cascaded mode: T2 = low byte, T3 = high byte, clocked by T2CLK.
            if (self.trun & trun::T2RUN) != 0 {
                let ticks = pick((self.tclk >> 4) & 0x03);
                self.clock_timer23_16bit(ticks);
            }
        } else {
            let mut t2_matches = 0u32;
            if (self.trun & trun::T2RUN) != 0 {
                let ticks = pick((self.tclk >> 4) & 0x03);
                t2_matches = self.clock_timer2_8bit(ticks);
            }
            if (self.trun & trun::T3RUN) != 0 {
                let t3_sel = (self.tclk >> 6) & 0x03;
                let ticks = if t3_sel == 0 { t2_matches } else { pick(t3_sel) };
                self.clock_timer3_8bit(ticks);
            }
        }

        // --- 16-bit Timer 4 ---
        if (self.trun & trun::T4RUN) != 0 {
            let ticks = pick(self.t4mod & 0x03);
            self.clock_timer4(ticks);
        }
    }

    /// Clocks Timer 0 in 8-bit mode for `ticks` pulses; returns the number of compare matches.
    pub(crate) fn clock_timer0_8bit(&mut self, ticks: u32) -> u32 {
        let mut matches = 0u32;
        for _ in 0..ticks {
            self.t_cnt[0] = self.t_cnt[0].wrapping_add(1);
            if self.t_cnt[0] == self.treg[0] {
                self.t_cnt[0] = 0;
                matches += 1;
                self.raise_irq(Irq::IntT0);
                // TFF1 invert on T0 match if TFF1IE=1 and TFF1IS=0.
                if (self.tffcr & 0x03) == 0x01 {
                    self.tff1 = !self.tff1;
                }
            }
        }
        matches
    }

    /// Clocks Timer 1 in 8-bit mode for `ticks` pulses.
    pub(crate) fn clock_timer1_8bit(&mut self, ticks: u32) {
        for _ in 0..ticks {
            self.t_cnt[1] = self.t_cnt[1].wrapping_add(1);
            if self.t_cnt[1] == self.treg[1] {
                self.t_cnt[1] = 0;
                self.raise_irq(Irq::IntT1);
                // TFF1 invert on T1 match if TFF1IE=1 and TFF1IS=1.
                if (self.tffcr & 0x03) == 0x03 {
                    self.tff1 = !self.tff1;
                }
            }
        }
    }

    /// Clocks Timers 0 and 1 combined in 16-bit mode for `ticks` pulses.
    pub(crate) fn clock_timer01_16bit(&mut self, ticks: u32) {
        let target = u16::from_le_bytes([self.treg[0], self.treg[1]]);
        let mut cnt = u16::from_le_bytes([self.t_cnt[0], self.t_cnt[1]]);
        for _ in 0..ticks {
            cnt = cnt.wrapping_add(1);
            if cnt == target {
                cnt = 0;
                self.raise_irq(Irq::IntT1);
                if (self.tffcr & 0x01) != 0 {
                    self.tff1 = !self.tff1;
                }
            }
        }
        let bytes = cnt.to_le_bytes();
        self.t_cnt[0] = bytes[0];
        self.t_cnt[1] = bytes[1];
    }

    /// Clocks Timer 2 in 8-bit mode for `ticks` pulses; returns the number of compare matches.
    pub(crate) fn clock_timer2_8bit(&mut self, ticks: u32) -> u32 {
        let mut matches = 0u32;
        for _ in 0..ticks {
            self.t_cnt[2] = self.t_cnt[2].wrapping_add(1);
            if self.t_cnt[2] == self.treg[2] {
                self.t_cnt[2] = 0;
                matches += 1;
                self.raise_irq(Irq::IntT2);
                // TFF3 invert on T2 match if TFF3IE=1 and TFF3IS=0.
                if (self.tffcr & 0x30) == 0x10 {
                    self.tff3 = !self.tff3;
                }
            }
        }
        matches
    }

    /// Clocks Timer 3 in 8-bit mode for `ticks` pulses.
    pub(crate) fn clock_timer3_8bit(&mut self, ticks: u32) {
        for _ in 0..ticks {
            self.t_cnt[3] = self.t_cnt[3].wrapping_add(1);
            if self.t_cnt[3] == self.treg[3] {
                self.t_cnt[3] = 0;
                self.raise_irq(Irq::IntT3);
                // TFF3 invert on T3 match if TFF3IE=1 and TFF3IS=1.
                if (self.tffcr & 0x30) == 0x30 {
                    self.tff3 = !self.tff3;
                }
            }
        }
    }

    /// Clocks Timers 2 and 3 combined in 16-bit mode for `ticks` pulses.
    pub(crate) fn clock_timer23_16bit(&mut self, ticks: u32) {
        let target = u16::from_le_bytes([self.treg[2], self.treg[3]]);
        let mut cnt = u16::from_le_bytes([self.t_cnt[2], self.t_cnt[3]]);
        for _ in 0..ticks {
            cnt = cnt.wrapping_add(1);
            if cnt == target {
                cnt = 0;
                self.raise_irq(Irq::IntT3);
                if (self.tffcr & 0x10) != 0 {
                    self.tff3 = !self.tff3;
                }
            }
        }
        let bytes = cnt.to_le_bytes();
        self.t_cnt[2] = bytes[0];
        self.t_cnt[3] = bytes[1];
    }

    /// Clocks 16-bit Timer 4 for `ticks` pulses.
    pub(crate) fn clock_timer4(&mut self, ticks: u32) {
        for _ in 0..ticks {
            self.t4_cnt = self.t4_cnt.wrapping_add(1);
            if self.t4_cnt == self.treg4 {
                self.raise_irq(Irq::IntT4);
                if (self.t4ffcr & 0x04) != 0 {
                    self.tff4 = !self.tff4;
                }
                if (self.t4ffcr & 0x40) != 0 {
                    self.tff5 = !self.tff5;
                }
            }
            if self.t4_cnt == self.treg5 {
                self.raise_irq(Irq::IntT5);
                if (self.t4ffcr & 0x08) != 0 {
                    self.tff4 = !self.tff4;
                }
                if (self.t4ffcr & 0x80) != 0 {
                    self.tff5 = !self.tff5;
                }
                if (self.t4mod & t4mod::CLE) != 0 {
                    self.t4_cnt = 0;
                }
            }
        }
    }
}
