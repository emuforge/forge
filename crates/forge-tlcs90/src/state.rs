//! Savestates: full Toshiba TLCS-90 CPU and integrated MCU peripheral state
//! via [`forge_state::Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Cpu, Model};

impl Stateful for Cpu {
    /// Serializes the TLCS-90 MCU state in section `TL90`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"TL90", 1, |io, _| {
            let Self {
                model,
                a,
                f,
                b,
                c,
                d,
                e,
                h,
                l,
                a_alt,
                f_alt,
                b_alt,
                c_alt,
                d_alt,
                e_alt,
                h_alt,
                l_alt,
                ix,
                iy,
                sp,
                pc,
                halted,
                ei_delay,
                nmi_line,
                nmi_pending,
                int0_line,
                int0_level_triggered,
                int1_line,
                int2_line,
                internal_ram_enabled,
                internal_ram,
                port_latch,
                p01cr,
                p2cr,
                p3cr,
                p4cr,
                p67cr,
                p8cr,
                smmod,
                smcr,
                wdmod,
                wdt_enabled,
                wdt_cnt,
                wdt_pending,
                treg,
                t_cnt,
                tclk,
                tffcr,
                tff1,
                tff3,
                tmod,
                trun,
                prescaler,
                t4_cnt,
                treg4,
                treg5,
                cap1,
                cap2,
                t4mod,
                t4ffcr,
                tff4,
                tff5,
                intel,
                inteh,
                irfl,
                irfh,
                dmaeh,
                scmod,
                sccr,
                scbuf_rx,
                scbuf_tx,
                bx,
                by,
                ea_bank: _,
                adreg,
                admod,
                cycles,
            } = self;

            let mut model_id = *model as u8;
            model_id.state(io);
            if io.loading() {
                match Model::from_u8(model_id) {
                    Some(parsed) => *model = parsed,
                    None => {
                        io.fail("unknown TLCS-90 model identifier");
                        return;
                    }
                }
            }

            a.state(io);
            f.state(io);
            b.state(io);
            c.state(io);
            d.state(io);
            e.state(io);
            h.state(io);
            l.state(io);
            a_alt.state(io);
            f_alt.state(io);
            b_alt.state(io);
            c_alt.state(io);
            d_alt.state(io);
            e_alt.state(io);
            h_alt.state(io);
            l_alt.state(io);
            ix.state(io);
            iy.state(io);
            sp.state(io);
            pc.state(io);

            halted.state(io);
            ei_delay.state(io);
            nmi_line.state(io);
            nmi_pending.state(io);
            int0_line.state(io);
            int0_level_triggered.state(io);
            int1_line.state(io);
            int2_line.state(io);

            internal_ram_enabled.state(io);
            io.bytes(internal_ram);

            io.bytes(port_latch);
            p01cr.state(io);
            p2cr.state(io);
            p3cr.state(io);
            p4cr.state(io);
            p67cr.state(io);
            p8cr.state(io);
            smmod.state(io);
            smcr.state(io);

            wdmod.state(io);
            wdt_enabled.state(io);
            wdt_cnt.state(io);
            wdt_pending.state(io);

            io.bytes(treg);
            io.bytes(t_cnt);
            tclk.state(io);
            tffcr.state(io);
            tff1.state(io);
            tff3.state(io);
            tmod.state(io);
            trun.state(io);
            prescaler.state(io);

            t4_cnt.state(io);
            treg4.state(io);
            treg5.state(io);
            cap1.state(io);
            cap2.state(io);
            t4mod.state(io);
            t4ffcr.state(io);
            tff4.state(io);
            tff5.state(io);

            intel.state(io);
            inteh.state(io);
            irfl.state(io);
            irfh.state(io);
            dmaeh.state(io);

            scmod.state(io);
            sccr.state(io);
            scbuf_rx.state(io);
            scbuf_tx.state(io);

            bx.state(io);
            by.state(io);

            adreg.state(io);
            admod.state(io);

            cycles.state(io);

            if io.loading() {
                if *prescaler > 0x07FF {
                    io.fail("the TLCS-90 prescaler counter exceeds 11 bits");
                    return;
                }
                if *bx > 0x0F || *by > 0x0F {
                    io.fail("the TLCS-90 bank register exceeds 4 bits");
                }
            }
        });
    }
}
