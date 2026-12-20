//! Savestates.

use forge_state::{StateIo, Stateful};

use crate::{Cpu, Io};

impl Stateful for Io {
    fn state(&mut self, io: &mut StateIo) {
        let Self {
            latch,
            mode,
            mcc,
            mm,
            irr,
            mask,
            tmm,
            tm,
            cnt,
            to,
            etmm,
            eom,
            etm,
            ecnt,
            ecpt,
            ci,
            smh,
            sml,
            txb,
            rxb,
            shift,
            rx_bits,
            tx_bits,
            rx_at,
            tx_at,
            int2_at,
            anm,
            cr,
            adc_at,
            adc_slot,
            zcm,
            synced,
        } = self;
        io.bytes(latch);
        io.bytes(mode);
        io.bytes(mask);
        io.bytes(tm);
        io.bytes(cnt);
        io.bytes(cr);
        for v in [mcc, mm, tmm, etmm, eom, smh, sml, txb, rxb, shift, rx_bits, tx_bits, anm] {
            v.state(io);
        }
        adc_slot.state(io);
        zcm.state(io);
        to.state(io);
        ci.state(io);
        irr.state(io);
        etm[0].state(io);
        etm[1].state(io);
        ecnt.state(io);
        ecpt.state(io);
        rx_at.state(io);
        tx_at.state(io);
        int2_at.state(io);
        adc_at.state(io);
        synced.state(io);
        if io.loading() && (*adc_slot > 3 || *rx_bits > 8 || *tx_bits > 1) {
            io.fail("a uPD7810 peripheral counter is out of range");
        }
    }
}

impl Stateful for Cpu {
    /// Section `U781`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"U781", 1, |io, _| {
            let Self {
                r,
                r_alt,
                ea,
                ea_alt,
                sp,
                pc,
                psw,
                ie,
                ei_shadow,
                halted,
                ram,
                io: peripherals,
                cycles,
                next_event: _,
                pending: _,
                spin: _,
            } = self;
            io.bytes(r);
            io.bytes(r_alt);
            ea.state(io);
            ea_alt.state(io);
            sp.state(io);
            pc.state(io);
            psw.state(io);
            ie.state(io);
            ei_shadow.state(io);
            halted.state(io);
            io.bytes(ram);
            cycles.state(io);
            peripherals.state(io);
            if io.loading() && (peripherals.synced > *cycles || peripherals.adc_at > *cycles) {
                io.fail("a uPD7810 peripheral is ahead of its processor");
            }
        });
        if io.loading() {
            self.refresh();
        }
    }
}
