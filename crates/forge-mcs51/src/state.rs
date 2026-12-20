//! Savestates: all of the Intel MCS-51 microcontroller state, with forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Cpu, Model, psw};

impl Stateful for Cpu {
    /// Serializes the CPU in section `8051`, version 1, and a DS5002FP's own registers after
    /// it in section `5002`.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"8051", 1, |io, _| {
            let Self {
                model,
                pc,
                a,
                b,
                psw,
                sp,
                dpl,
                dph,
                pcon,
                tcon,
                tmod,
                tl0,
                tl1,
                th0,
                th1,
                scon,
                sbuf_rx,
                sbuf_tx,
                ie,
                ip,
                t2con,
                rcap2l,
                rcap2h,
                tl2,
                th2,
                ports,
                ram,
                in_high_int,
                in_low_int,
                int_inhibit,
                prev_int0,
                prev_int1,
                prev_t0,
                prev_t1,
                prev_t2,
                prev_t2ex,
                cycles,
                ds5002: _,
            } = self;

            let mut model_id = *model as u8;
            model_id.state(io);
            if io.loading() {
                match Model::from_u8(model_id) {
                    Some(valid) => *model = valid,
                    None => io.fail("unknown MCS-51 model discriminant"),
                }
            }

            pc.state(io);
            a.state(io);
            b.state(io);
            psw.state(io);
            sp.state(io);
            dpl.state(io);
            dph.state(io);
            pcon.state(io);
            tcon.state(io);
            tmod.state(io);
            tl0.state(io);
            tl1.state(io);
            th0.state(io);
            th1.state(io);
            scon.state(io);
            sbuf_rx.state(io);
            sbuf_tx.state(io);
            ie.state(io);
            ip.state(io);
            t2con.state(io);
            rcap2l.state(io);
            rcap2h.state(io);
            tl2.state(io);
            th2.state(io);
            io.bytes(ports);
            io.bytes(ram);
            in_high_int.state(io);
            in_low_int.state(io);
            int_inhibit.state(io);
            prev_int0.state(io);
            prev_int1.state(io);
            prev_t0.state(io);
            prev_t1.state(io);
            prev_t2.state(io);
            prev_t2ex.state(io);
            cycles.state(io);

            if io.loading() && (*psw & psw::P) != ((a.count_ones() as u8) & 1) {
                io.fail("MCS-51 PSW parity bit does not match accumulator");
            }
        });
        if self.model == Model::Ds5002 {
            self.ds5002.state(io);
        }
    }
}
