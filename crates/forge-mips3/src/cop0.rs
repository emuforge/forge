//! COP0: system control registers, address translation with the 48-pair joint TLB, and
//! exception entry (manual chapters 4 and 5).

use crate::{Config, Mips3, exc, status};

/// COP0 register numbers.
pub(crate) mod reg {
    pub const INDEX: usize = 0;
    pub const RANDOM: usize = 1;
    pub const ENTRY_LO0: usize = 2;
    pub const ENTRY_LO1: usize = 3;
    pub const CONTEXT: usize = 4;
    pub const PAGE_MASK: usize = 5;
    pub const WIRED: usize = 6;
    pub const BAD_VADDR: usize = 8;
    pub const COUNT: usize = 9;
    pub const ENTRY_HI: usize = 10;
    pub const COMPARE: usize = 11;
    pub const STATUS: usize = 12;
    pub const CAUSE: usize = 13;
    pub const EPC: usize = 14;
    pub const PRID: usize = 15;
    pub const CONFIG: usize = 16;
    pub const LL_ADDR: usize = 17;
    pub const XCONTEXT: usize = 20;
    pub const ECC: usize = 26;
    pub const CACHE_ERR: usize = 27;
    pub const TAG_LO: usize = 28;
    pub const TAG_HI: usize = 29;
    pub const ERROR_EPC: usize = 30;
}

/// `EntryHi` bits kept: region (63:62), `VPN2` (39:13), `ASID` (7:0).
const ENTRY_HI_MASK: u64 = 0xC000_00FF_FFFF_E0FF;
/// `EntryLo` bits kept: `PFN` (29:6), `C` (5:3), `D`, `V`, `G`.
const ENTRY_LO_MASK: u64 = 0x3FFF_FFFF;
/// `PageMask` bits kept (24:13).
const PAGE_MASK_MASK: u32 = 0x01FF_E000;

/// Kind of access being translated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Fetch,
    Load,
    Store,
}

/// The COP0 registers that are plain storage.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Cop0 {
    pub index: u32,
    pub entry_lo0: u64,
    pub entry_lo1: u64,
    pub context: u64,
    pub page_mask: u32,
    pub wired: u32,
    pub bad_vaddr: u64,
    pub entry_hi: u64,
    pub compare: u32,
    pub status: u32,
    /// `BD`, `CE`, `ExcCode` and the software interrupt bits; the pins and timer come from the
    /// processor.
    pub cause: u32,
    pub epc: u64,
    pub prid: u32,
    pub config: u32,
    pub ll_addr: u32,
    pub xcontext: u64,
    pub ecc: u32,
    pub cache_err: u32,
    pub tag_lo: u32,
    pub tag_hi: u32,
    pub error_epc: u64,
    /// Cycle Random was last set to 47.
    pub random_base: u64,
    /// Count value at `count_half`.
    pub count_base: u32,
    /// Half-cycle count (`cycles >> 1`) at which Count was `count_base`.
    pub count_half: u64,
}

/// One even/odd page pair of the joint TLB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TlbEntry {
    /// `PageMask` (bits 24:13).
    pub page_mask: u32,
    /// `EntryHi` (region, `VPN2`, `ASID`).
    pub entry_hi: u64,
    /// `EntryLo0` and `EntryLo1`, `G` cleared; the pair's global bit is `global`.
    pub entry_lo: [u64; 2],
    /// Global: matches any `ASID`.
    pub global: bool,
}

/// The Config register: what the pins set, `K0` from software (table 4.12).
pub(crate) const fn config_value(cfg: &Config, k0: u32) -> u32 {
    let ec = (cfg.ec as u32 & 7) << 28;
    let be = if cfg.big_endian { 1 << 15 } else { 0 };
    // IC = DC = 2 (16 KiB each), IB = DB = 1 (32-byte lines).
    ec | be | (2 << 9) | (2 << 6) | (1 << 5) | (1 << 4) | (k0 & 7)
}

/// Sign-extends the low 32 bits.
#[inline(always)]
pub(crate) const fn sext32(v: u64) -> u64 {
    v as u32 as i32 as i64 as u64
}

impl Mips3 {
    /// Random: counts down from 47 to `Wired` once per instruction cycle, then wraps.
    fn random_now(&self) -> u32 {
        let wired = self.cp0.wired.min(47);
        let span = u64::from(48 - wired);
        let steps = self.cycles.wrapping_sub(self.cp0.random_base) % span;
        47 - steps as u32
    }

    pub(crate) fn read_cp0(&self, n: usize) -> u64 {
        let c = &self.cp0;
        match n {
            reg::INDEX => u64::from(c.index),
            reg::RANDOM => u64::from(self.random_now()),
            reg::ENTRY_LO0 => c.entry_lo0,
            reg::ENTRY_LO1 => c.entry_lo1,
            reg::CONTEXT => c.context,
            reg::PAGE_MASK => u64::from(c.page_mask),
            reg::WIRED => u64::from(c.wired),
            reg::BAD_VADDR => c.bad_vaddr,
            reg::COUNT => u64::from(self.count_now()),
            reg::ENTRY_HI => c.entry_hi,
            reg::COMPARE => u64::from(c.compare),
            reg::STATUS => u64::from(c.status),
            reg::CAUSE => u64::from((c.cause & !0xFF00) | (self.ip_bits() << 8)),
            reg::EPC => c.epc,
            reg::PRID => u64::from(c.prid),
            reg::CONFIG => u64::from(c.config),
            reg::LL_ADDR => u64::from(c.ll_addr),
            reg::XCONTEXT => c.xcontext,
            reg::ECC => u64::from(c.ecc),
            reg::CACHE_ERR => u64::from(c.cache_err),
            reg::TAG_LO => u64::from(c.tag_lo),
            reg::TAG_HI => u64::from(c.tag_hi),
            reg::ERROR_EPC => c.error_epc,
            // Watch registers are not implemented on the R4600/R4700 (table 1.24).
            _ => 0,
        }
    }

    pub(crate) fn write_cp0(&mut self, n: usize, v: u64) {
        let v32 = v as u32;
        match n {
            reg::INDEX => self.cp0.index = (self.cp0.index & 0x8000_0000) | (v32 & 0x3F),
            reg::ENTRY_LO0 => self.cp0.entry_lo0 = v & ENTRY_LO_MASK,
            reg::ENTRY_LO1 => self.cp0.entry_lo1 = v & ENTRY_LO_MASK,
            reg::CONTEXT => {
                self.cp0.context = (v & !0x7F_FFFF) | (self.cp0.context & 0x7F_FFF0);
            }
            reg::PAGE_MASK => self.cp0.page_mask = v32 & PAGE_MASK_MASK,
            reg::WIRED => {
                self.cp0.wired = v32 & 0x3F;
                self.cp0.random_base = self.cycles;
            }
            reg::COUNT => {
                self.cp0.count_base = v32;
                self.cp0.count_half = self.cycles >> 1;
                self.schedule_timer();
            }
            reg::ENTRY_HI => self.cp0.entry_hi = v & ENTRY_HI_MASK,
            reg::COMPARE => {
                self.cp0.compare = v32;
                self.timer_irq = false;
                self.schedule_timer();
                self.update_int();
            }
            reg::STATUS => {
                self.cp0.status = (self.cp0.status & !status::WRITABLE) | (v32 & status::WRITABLE);
                self.update_int();
            }
            reg::CAUSE => {
                self.cp0.cause = (self.cp0.cause & !0x300) | (v32 & 0x300);
                self.update_int();
            }
            reg::EPC => self.cp0.epc = v,
            reg::CONFIG => self.cp0.config = config_value(&self.config, v32),
            reg::LL_ADDR => self.cp0.ll_addr = v32,
            reg::XCONTEXT => {
                self.cp0.xcontext = (v & !0x1_FFFF_FFFF) | (self.cp0.xcontext & 0x1_FFFF_FFF0);
            }
            reg::ECC => self.cp0.ecc = v32 & 0xFF,
            reg::CACHE_ERR => {}
            reg::TAG_LO => self.cp0.tag_lo = v32,
            reg::TAG_HI => self.cp0.tag_hi = v32,
            reg::ERROR_EPC => self.cp0.error_epc = v,
            _ => {}
        }
    }

    /// Enters the exception handler for `code` (not a TLB refill), at offset 0x180.
    #[cold]
    #[inline(never)]
    pub(crate) fn exception(&mut self, code: u32) {
        self.exception_at(code, 0x180);
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn exception_at(&mut self, code: u32, offset: u64) {
        let st = self.cp0.status;
        let mut offset = offset;
        if st & status::EXL == 0 {
            let (epc, bd) = if self.cur_delay {
                (self.cur_pc.wrapping_sub(4), true)
            } else {
                (self.cur_pc, false)
            };
            self.cp0.epc = epc;
            self.cp0.cause = (self.cp0.cause & !0x8000_0000) | (u32::from(bd) << 31);
        } else {
            // With EXL set a TLB refill goes to the general vector (manual chapter 5).
            offset = 0x180;
        }
        self.cp0.cause = (self.cp0.cause & !0x7C) | ((code & 0x1F) << 2);
        self.cp0.status |= status::EXL;
        let base =
            if st & status::BEV != 0 { 0xFFFF_FFFF_BFC0_0200 } else { 0xFFFF_FFFF_8000_0000 };
        self.forget_spin();
        let vector = base + offset;
        self.pc = vector;
        self.npc = vector.wrapping_add(4);
        self.next_delay = false;
        self.update_int();
    }

    /// Coprocessor unusable for coprocessor `cop`.
    #[cold]
    #[inline(never)]
    pub(crate) fn cop_unusable(&mut self, cop: u32) {
        self.cp0.cause = (self.cp0.cause & !(3 << 28)) | ((cop & 3) << 28);
        self.exception(exc::CPU);
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn address_error(&mut self, vaddr: u64, store: bool) {
        self.cp0.bad_vaddr = vaddr;
        self.exception(if store { exc::ADES } else { exc::ADEL });
    }

    /// `ERET`: back to `ErrorEPC` (when `ERL`) or `EPC`, without a delay slot.
    pub(crate) fn eret(&mut self) {
        let st = self.cp0.status;
        let target = if st & status::ERL != 0 {
            self.cp0.status &= !status::ERL;
            self.cp0.error_epc
        } else {
            self.cp0.status &= !status::EXL;
            self.cp0.epc
        };
        self.forget_spin();
        self.ll_bit = false;
        self.pc = target;
        self.npc = target.wrapping_add(4);
        self.next_delay = false;
        self.update_int();
    }

    /// Translates a data address. kseg0/kseg1 in kernel mode are the fast path.
    #[inline(always)]
    pub(crate) fn translate<const STORE: bool>(&mut self, vaddr: u64) -> Option<u32> {
        let off = vaddr.wrapping_sub(0xFFFF_FFFF_8000_0000);
        if off < 0x4000_0000 && self.kernel {
            return Some(off as u32 & 0x1FFF_FFFF);
        }
        self.translate_slow(vaddr, if STORE { Access::Store } else { Access::Load })
    }

    /// Full translation: the segments of the mode the processor is in, and the TLB.
    #[cold]
    #[inline(never)]
    pub(crate) fn translate_slow(&mut self, vaddr: u64, access: Access) -> Option<u32> {
        let st = self.cp0.status;
        let store = access == Access::Store;
        let kernel = self.kernel;
        let supervisor = !kernel && st & status::KSU == 0x08;
        let is32 = sext32(vaddr) == vaddr;
        let wide = if kernel {
            st & status::KX != 0
        } else if supervisor {
            st & status::SX != 0
        } else {
            st & status::UX != 0
        };
        if is32 {
            let a = vaddr as u32;
            if a < 0x8000_0000 {
                if kernel && st & status::ERL != 0 {
                    // kuseg is unmapped and uncached while ERL is set.
                    return Some(a);
                }
                return self.tlb_translate(vaddr, access, false);
            }
            if !kernel {
                let sseg = supervisor && (0xC000_0000..0xE000_0000).contains(&a);
                if !sseg {
                    self.address_error(vaddr, store);
                    return None;
                }
                return self.tlb_translate(vaddr, access, false);
            }
            if a < 0xC000_0000 {
                return Some(a & 0x1FFF_FFFF);
            }
            return self.tlb_translate(vaddr, access, false);
        }
        if !wide {
            self.address_error(vaddr, store);
            return None;
        }
        let region = vaddr >> 62;
        let low = vaddr & 0x3FFF_FFFF_FFFF_FFFF;
        match region {
            0 if low < 1 << 40 => {
                if kernel && st & status::ERL != 0 {
                    return Some(vaddr as u32);
                }
                self.tlb_translate(vaddr, access, true)
            }
            1 if (kernel || supervisor) && low < 1 << 40 => self.tlb_translate(vaddr, access, true),
            // xkphys: physical address bits 35:0, cache algorithm in bits 61:59.
            2 if kernel && vaddr & 0x07FF_FFF0_0000_0000 == 0 => Some(vaddr as u32),
            3 if kernel && low < (1 << 40) - (1 << 31) => self.tlb_translate(vaddr, access, true),
            _ => {
                self.address_error(vaddr, store);
                None
            }
        }
    }

    fn tlb_translate(&mut self, vaddr: u64, access: Access, wide: bool) -> Option<u32> {
        let asid = self.cp0.entry_hi & 0xFF;
        let store = access == Access::Store;
        for e in &self.tlb {
            let page = u64::from(e.page_mask | 0x1FFF);
            let vmask = 0xC000_00FF_FFFF_E000 & !page;
            if (e.entry_hi & vmask) == (vaddr & vmask) && (e.global || (e.entry_hi & 0xFF) == asid)
            {
                let half = (page + 1) >> 1;
                let lo = e.entry_lo[usize::from(vaddr & half != 0)];
                if lo & 2 == 0 {
                    self.tlb_exception(vaddr, if store { exc::TLBS } else { exc::TLBL }, 0x180);
                    return None;
                }
                if store && lo & 4 == 0 {
                    self.tlb_exception(vaddr, exc::MOD, 0x180);
                    return None;
                }
                let pfn = (lo >> 6) & 0xFF_FFFF;
                let phys = (pfn << 12) | (vaddr & (half - 1));
                return Some(phys as u32);
            }
        }
        let refill = if wide { 0x080 } else { 0x000 };
        self.tlb_exception(vaddr, if store { exc::TLBS } else { exc::TLBL }, refill);
        None
    }

    #[cold]
    fn tlb_exception(&mut self, vaddr: u64, code: u32, offset: u64) {
        self.cp0.bad_vaddr = vaddr;
        let vpn2 = (vaddr >> 13) & 0x7FF_FFFF;
        self.cp0.context = (self.cp0.context & !0x7F_FFF0) | ((vpn2 & 0x7_FFFF) << 4);
        self.cp0.xcontext = (self.cp0.xcontext & !0x1_FFFF_FFF0)
            | ((vaddr >> 62) << 31)
            | ((vpn2 & 0x7FF_FFFF) << 4);
        self.cp0.entry_hi = (vaddr & 0xC000_00FF_FFFF_E000) | (self.cp0.entry_hi & 0xFF);
        self.exception_at(code, offset);
    }

    fn tlb_write(&mut self, i: usize) {
        let c = &self.cp0;
        let mask = c.page_mask;
        self.tlb[i % 48] = TlbEntry {
            page_mask: mask,
            entry_hi: c.entry_hi & !u64::from(mask),
            entry_lo: [c.entry_lo0 & !1, c.entry_lo1 & !1],
            global: c.entry_lo0 & c.entry_lo1 & 1 != 0,
        };
    }

    /// `TLBWI`.
    pub(crate) fn tlbwi(&mut self) {
        self.tlb_write((self.cp0.index & 0x3F) as usize);
    }

    /// `TLBWR`.
    pub(crate) fn tlbwr(&mut self) {
        let i = self.random_now() as usize;
        self.tlb_write(i);
    }

    /// `TLBR`.
    pub(crate) fn tlbr(&mut self) {
        let e = self.tlb[(self.cp0.index & 0x3F) as usize % 48];
        let g = u64::from(e.global);
        self.cp0.page_mask = e.page_mask;
        self.cp0.entry_hi = e.entry_hi;
        self.cp0.entry_lo0 = e.entry_lo[0] | g;
        self.cp0.entry_lo1 = e.entry_lo[1] | g;
    }

    /// `TLBP`: Index of the entry matching EntryHi, or the probe-failure bit 31.
    pub(crate) fn tlbp(&mut self) {
        let hi = self.cp0.entry_hi;
        let asid = hi & 0xFF;
        let found = self.tlb.iter().position(|e| {
            let vmask = 0xC000_00FF_FFFF_E000 & !u64::from(e.page_mask | 0x1FFF);
            (e.entry_hi & vmask) == (hi & vmask) && (e.global || (e.entry_hi & 0xFF) == asid)
        });
        self.cp0.index = match found {
            Some(i) => i as u32,
            None => 0x8000_0000 | (self.cp0.index & 0x3F),
        };
    }
}
