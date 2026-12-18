//! Savestate serialization for [`Cpu`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{CACR_VALID_MASK, Cpu, Model, SR_VALID_MASK};

impl Stateful for Cpu {
    /// Section `M020`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"M020", 1, |io, _v| {
            let Self {
                model,
                addr_mask,
                d,
                a,
                usp,
                isp,
                msp,
                pc,
                sr,
                vbr,
                sfc,
                dfc,
                cacr,
                caar,
                stopped,
                prev_ipl,
                nmi_pending,
                cycles,
                next_irq_check,
                current_ir,
                instr_pc,
                spin: _,
            } = self;

            let mut model_tag = *model as u8;
            model_tag.state(io);
            d.state(io);
            a.state(io);
            usp.state(io);
            isp.state(io);
            msp.state(io);
            pc.state(io);
            sr.state(io);
            vbr.state(io);
            sfc.state(io);
            dfc.state(io);
            cacr.state(io);
            caar.state(io);
            stopped.state(io);
            prev_ipl.state(io);
            nmi_pending.state(io);
            cycles.state(io);
            current_ir.state(io);
            instr_pc.state(io);

            if io.loading() {
                match model_tag {
                    0 => *model = Model::Mc68020,
                    1 => *model = Model::Mc68ec020,
                    _ => io.fail("MC68020 model discriminant out of range"),
                }
                *addr_mask = model.addr_mask();

                if *sr & !SR_VALID_MASK != 0 {
                    io.fail("MC68020 status register has invalid bits set");
                }
                if *prev_ipl > 7 {
                    io.fail("MC68020 IPL level exceeds 7");
                }
                if *sfc > 7 {
                    io.fail("MC68020 SFC exceeds 7");
                }
                if *dfc > 7 {
                    io.fail("MC68020 DFC exceeds 7");
                }
                if *cacr & !CACR_VALID_MASK != 0 {
                    io.fail("MC68020 CACR has invalid bits set");
                }

                *next_irq_check = *cycles;
                a[7] = if *sr & crate::SR_S == 0 {
                    *usp
                } else if *sr & crate::SR_M != 0 {
                    *msp
                } else {
                    *isp
                };
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SR_M, SR_S};

    #[test]
    fn m68020_state_roundtrip_preserves_every_field() {
        let mut cpu = Cpu::new(Model::Mc68ec020);
        cpu.d = [1, 2, 3, 4, 5, 6, 7, 8];
        cpu.a = [10, 20, 30, 40, 50, 60, 70, 0x0020_8000];
        cpu.usp = 0x0010_F000;
        cpu.isp = 0x0010_FF00;
        cpu.msp = 0x0020_8000;
        cpu.pc = 0x0000_0400;
        cpu.set_sr(SR_S | SR_M | 0x051F);
        cpu.vbr = 0x0004_0000;
        cpu.sfc = 5;
        cpu.dfc = 6;
        cpu.cacr = 3;
        cpu.caar = 0x0000_1234;
        cpu.stopped = true;
        cpu.prev_ipl = 4;
        cpu.nmi_pending = true;
        cpu.set_cycles(987_654);

        let mut io = StateIo::save();
        cpu.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Cpu::new(Model::Mc68020);
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none(), "load failed: {:?}", io.failed());
        assert_eq!(restored.model(), Model::Mc68ec020);
        assert_eq!(restored.addr_mask(), 0x00FF_FFFF);
        assert_eq!(cpu, restored);
    }

    #[test]
    fn m68020_state_rejects_corrupted_fields() {
        let mut cpu = Cpu::new(Model::Mc68020);
        let mut io = StateIo::save();
        cpu.state(&mut io);
        let valid = io.into_bytes();

        // Corrupt SR with unimplemented bit (bit 11 = 0x0800).
        let mut bad_sr = Cpu::new(Model::Mc68020);
        bad_sr.sr = 0x0800;
        let mut io = StateIo::save();
        bad_sr.state(&mut io);
        let mut target = Cpu::new(Model::Mc68020);
        let mut load = StateIo::load(io.into_bytes());
        target.state(&mut load);
        assert!(load.failed().is_some());

        // Corrupt SFC (> 7).
        let mut bad_sfc = Cpu::new(Model::Mc68020);
        bad_sfc.sfc = 8;
        let mut io = StateIo::save();
        bad_sfc.state(&mut io);
        let mut target = Cpu::new(Model::Mc68020);
        let mut load = StateIo::load(io.into_bytes());
        target.state(&mut load);
        assert!(load.failed().is_some());

        // Corrupt CACR (bit 4 set).
        let mut bad_cacr = Cpu::new(Model::Mc68020);
        bad_cacr.cacr = 0x10;
        let mut io = StateIo::save();
        bad_cacr.state(&mut io);
        let mut target = Cpu::new(Model::Mc68020);
        let mut load = StateIo::load(io.into_bytes());
        target.state(&mut load);
        assert!(load.failed().is_some());

        // Truncated payload must fail cleanly.
        let mut target = Cpu::new(Model::Mc68020);
        let mut load = StateIo::load(valid[..valid.len() / 2].to_vec());
        target.state(&mut load);
        assert!(load.failed().is_some());
    }
}
