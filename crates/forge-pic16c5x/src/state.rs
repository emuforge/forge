//! Savestate serialization for the Microchip PIC16C5X MCU using [`forge_state::Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Cpu, Variant, option};

impl Stateful for Cpu {
    /// Serializes all MCU state in section `P165`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"P165", 1, |io, _| {
            let Self {
                variant,
                w,
                pc,
                status,
                fsr,
                tmr0,
                option: opt_reg,
                tris_a,
                tris_b,
                tris_c,
                port_a,
                port_b,
                port_c,
                stack,
                prescaler,
                sleeping,
                ram,
                tmr0_inhibit,
                t0cki,
                wdt_enabled,
                wdt_period,
                wdt_counter,
                cycles,
            } = self;

            let mut variant_id = *variant as u8;
            variant_id.state(io);
            if io.loading() {
                match Variant::from_u8(variant_id) {
                    Some(parsed) => *variant = parsed,
                    None => {
                        io.fail("unknown PIC16C5X variant identifier");
                        return;
                    }
                }
            }

            w.state(io);
            pc.state(io);
            status.state(io);
            fsr.state(io);
            tmr0.state(io);
            opt_reg.state(io);
            tris_a.state(io);
            tris_b.state(io);
            tris_c.state(io);
            port_a.state(io);
            port_b.state(io);
            port_c.state(io);
            stack.state(io);
            prescaler.state(io);
            sleeping.state(io);
            io.bytes(ram);
            tmr0_inhibit.state(io);
            t0cki.state(io);
            wdt_enabled.state(io);
            wdt_period.state(io);
            wdt_counter.state(io);
            cycles.state(io);

            if io.loading() {
                let pc_mask = variant.pc_mask();
                if (*pc & !pc_mask) != 0 {
                    io.fail("PIC16C5X program counter exceeds variant ROM width");
                    return;
                }
                if (stack[0] & !pc_mask) != 0 || (stack[1] & !pc_mask) != 0 {
                    io.fail("PIC16C5X hardware stack entry exceeds variant ROM width");
                    return;
                }
                let fsr_fixed = variant.fsr_fixed_bits();
                if (*fsr & fsr_fixed) != fsr_fixed {
                    io.fail("PIC16C5X FSR has invalid fixed upper bits");
                    return;
                }
                if (*opt_reg & !option::MASK) != 0 {
                    io.fail("PIC16C5X OPTION register has unimplemented upper bits set");
                    return;
                }
                if (*port_a & !0x0F) != 0 {
                    io.fail("PIC16C5X PORTA latch exceeds 4 bits");
                    return;
                }
                if *tmr0_inhibit > 2 {
                    io.fail("PIC16C5X TMR0 inhibit counter exceeds 2 cycles");
                    return;
                }
                if *wdt_period == 0 {
                    io.fail("PIC16C5X WDT period must be non-zero");
                }
            }
        });
    }
}
