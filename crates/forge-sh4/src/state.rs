//! Versioned `forge-state` serialization (`SH4\0`, version 3 with v1/v2 load
//! support) for [`Sh4`].

use forge_state::{StateIo, Stateful};

use crate::Sh4;
use crate::cache::{CacheState, StoreQueues};
use crate::mmu::{ItlbEntry, MmuState, UtlbEntry};
use crate::onchip::{DmacChannel, OnChip, ScifState, TmuChannel};

impl Stateful for StoreQueues {
    fn state(&mut self, io: &mut StateIo) {
        self.sq0.state(io);
        self.sq1.state(io);
        self.qacr0.state(io);
        self.qacr1.state(io);
    }
}

impl Stateful for CacheState {
    fn state(&mut self, io: &mut StateIo) {
        self.ccr.state(io);
        self.sq.state(io);
        self.ocram.state(io);
        if io.loading() {
            self.code_pages.clear();
            self.code_lines.clear();
        }
    }
}

impl Stateful for UtlbEntry {
    fn state(&mut self, io: &mut StateIo) {
        self.vpn.state(io);
        self.asid.state(io);
        self.valid.state(io);
        self.shared.state(io);
        self.dirty.state(io);
        self.ppn.state(io);
        self.size.state(io);
        self.pr.state(io);
        self.cacheable.state(io);
        self.write_through.state(io);
        self.ptea.state(io);
    }
}

impl Stateful for ItlbEntry {
    fn state(&mut self, io: &mut StateIo) {
        self.vpn.state(io);
        self.asid.state(io);
        self.valid.state(io);
        self.shared.state(io);
        self.ppn.state(io);
        self.size.state(io);
        self.pr.state(io);
        self.cacheable.state(io);
    }
}

impl Stateful for MmuState {
    fn state(&mut self, io: &mut StateIo) {
        self.pteh.state(io);
        self.ptel.state(io);
        self.ttb.state(io);
        self.tea.state(io);
        self.mmucr.state(io);
        self.ptea.state(io);
        for entry in &mut self.utlb {
            entry.state(io);
        }
        for entry in &mut self.itlb {
            entry.state(io);
        }
        if io.loading() {
            self.epoch = self.epoch.wrapping_add(1);
            self.full_epoch = self.full_epoch.wrapping_add(1);
            self.ldtlb_old = (0, 0);
            self.ldtlb_new = (0, 0);
            self.last_utlb_hit = 0;
        }
    }
}

impl Stateful for DmacChannel {
    fn state(&mut self, io: &mut StateIo) {
        self.sar.state(io);
        self.dar.state(io);
        self.dmatcr.state(io);
        self.chcr.state(io);
    }
}

impl Stateful for TmuChannel {
    fn state(&mut self, io: &mut StateIo) {
        self.tcor.state(io);
        self.tcnt.state(io);
        self.tcr.state(io);
        self.cycle_accum.state(io);
    }
}

impl Stateful for ScifState {
    fn state(&mut self, io: &mut StateIo) {
        self.scsmr2.state(io);
        self.scbrr2.state(io);
        self.scscr2.state(io);
        self.scfsr2.state(io);
        self.scfcr2.state(io);
        self.scsptr2.state(io);
        self.sclsr2.state(io);
        self.rx_fifo.state(io);
        self.tx_fifo.state(io);
    }
}

impl Stateful for OnChip {
    fn state(&mut self, io: &mut StateIo) {
        self.tra.state(io);
        self.expevt.state(io);
        self.intevt.state(io);
        self.bcr1.state(io);
        self.bcr2.state(io);
        self.wcr1.state(io);
        self.wcr2.state(io);
        self.wcr3.state(io);
        self.mcr.state(io);
        self.pctra.state(io);
        self.pdtra.state(io);
        self.pctrb.state(io);
        self.pdtrb.state(io);
        self.rfcr.state(io);
        for ch in &mut self.dmac {
            ch.state(io);
        }
        self.dmaor.state(io);
        self.icr.state(io);
        self.ipra.state(io);
        self.iprb.state(io);
        self.iprc.state(io);
        self.tmu_tocr.state(io);
        self.tmu_tstr.state(io);
        for ch in &mut self.tmu {
            ch.state(io);
        }
        self.tmu_tcpr2.state(io);
        self.scif.state(io);
    }
}

impl Stateful for Sh4 {
    fn state(&mut self, io: &mut StateIo) {
        if !io.loading() {
            self.onchip.sync_tmu(self.cycles);
        }
        io.section(*b"SH4\0", 3, |io, version| {
            self.r.state(io);
            self.r_bank.state(io);
            self.pc.state(io);
            self.delayed_pc.state(io);
            self.in_delay_slot.state(io);
            self.sr.state(io);
            self.ssr.state(io);
            self.spc.state(io);
            self.sgr.state(io);
            self.dbr.state(io);
            self.gbr.state(io);
            self.vbr.state(io);
            self.mach.state(io);
            self.macl.state(io);
            self.pr.state(io);
            self.fr.state(io);
            self.xf.state(io);
            self.fpscr.state(io);
            self.fpul.state(io);
            self.mmu.state(io);
            self.cache.state(io);
            self.onchip.state(io);
            self.cycles.state(io);
            self.halted.state(io);
            if version >= 2 {
                self.mmu.itlb_ptea.state(io);
                self.mmu.itlb_next.state(io);
                self.onchip.frqcr.state(io);
                self.onchip.stbcr.state(io);
                self.onchip.stbcr2.state(io);
                self.onchip.wtcnt.state(io);
                self.onchip.wtcsr.state(io);
                self.onchip.pcr.state(io);
                self.onchip.rtcsr.state(io);
                self.onchip.rtcnt.state(io);
                self.onchip.rtcor.state(io);
                self.onchip.gpioic.state(io);
                self.onchip.basra.state(io);
                self.onchip.basrb.state(io);
                self.onchip.ubc_bara.state(io);
                self.onchip.ubc_bamra.state(io);
                self.onchip.ubc_bbra.state(io);
                self.onchip.ubc_barb.state(io);
                self.onchip.ubc_bamrb.state(io);
                self.onchip.ubc_bbrb.state(io);
                self.onchip.ubc_bdrb.state(io);
                self.onchip.ubc_bdmrb.state(io);
                self.onchip.ubc_brcr.state(io);
                self.onchip.rtc_regs.state(io);
            }
            if version >= 3 {
                self.rte_delay_slot.state(io);
            } else if io.loading() {
                self.rte_delay_slot = false;
            }
        });
        if io.loading() {
            self.latch = 0;
            self.code.clear();
            self.cache.code_pages.clear();
            self.cache.code_lines.clear();
            self.spin.reset();
            self.onchip.update_pclk_div();
            self.onchip.tmu_last_sync = self.cycles;
            self.onchip.recompute_next_event(self.cycles);
            self.code_stale = false;
            self.irq_check = true;
            self.attention = true;
        }
    }
}
