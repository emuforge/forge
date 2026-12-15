//! Savestates: all of the Motorola HMOS M6805 MCU state, with forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Cpu, Model, cc, tcr};

impl Stateful for Cpu {
    /// Serializes the MCU in section `6805`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"6805", 1, |io, _| {
            let Self {
                model,
                a,
                x,
                pc,
                sp,
                cc: cc_reg,
                port_latch,
                ddr,
                tdr,
                tcr: tcr_reg,
                prescaler,
                misc,
                pcr,
                acr,
                arr,
                irq_line,
                irq_latched,
                ram,
                cycles,
            } = self;

            let mut model_id = *model as u8;
            model_id.state(io);
            if io.loading() {
                match Model::from_u8(model_id) {
                    Some(parsed) => *model = parsed,
                    None => {
                        io.fail("unknown M6805 model identifier");
                        return;
                    }
                }
            }

            a.state(io);
            x.state(io);
            pc.state(io);
            sp.state(io);
            cc_reg.state(io);
            io.bytes(port_latch);
            io.bytes(ddr);
            tdr.state(io);
            tcr_reg.state(io);
            prescaler.state(io);
            misc.state(io);
            pcr.state(io);
            acr.state(io);
            arr.state(io);
            irq_line.state(io);
            irq_latched.state(io);
            io.bytes(ram);
            cycles.state(io);

            if io.loading() {
                if (*cc_reg & cc::FIXED) != cc::FIXED {
                    io.fail("the M6805 condition code register has invalid fixed upper bits");
                    return;
                }
                if (*pc & !model.addr_mask()) != 0 {
                    io.fail("the M6805 program counter exceeds the model address width");
                    return;
                }
                if *sp != model.normalize_sp(*sp) {
                    io.fail("the M6805 stack pointer is outside the model stack range");
                    return;
                }
                if (ddr[2] & !model.port_c_mask()) != 0 {
                    io.fail("the M6805 DDRC has bits outside the model Port C width");
                    return;
                }
                if (*tcr_reg & tcr::PSC) != 0 {
                    io.fail("the M6805 TCR has the write-only PSC bit set");
                    return;
                }
                if *prescaler > 0x7F {
                    io.fail("the M6805 timer prescaler exceeds 7 bits");
                }
            }
        });
    }
}
