//! Savestate serialization for [`Arm7Tdmi`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{Arm7Tdmi, ExecutionMode, PrivilegeMode};

impl Stateful for Arm7Tdmi {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"ARM7", 1, |io, _| {
            for r in &mut self.gprs {
                r.state(io);
            }
            self.cpsr.0.state(io);
            self.spsr.0.state(io);
            self.cycles.state(io);
            self.next_event.state(io);
            self.halted.state(io);
            for bank in &mut self.banked_registers {
                for r in bank {
                    r.state(io);
                }
            }
            for spsr in &mut self.banked_spsrs {
                spsr.state(io);
            }
            self.shifter_operand.state(io);
            self.shifter_carry_out.state(io);
            self.prefetch[0].state(io);
            self.prefetch[1].state(io);

            let mut exec_mode = self.execution_mode as u8;
            exec_mode.state(io);
            self.execution_mode = match exec_mode {
                0 => ExecutionMode::Arm,
                1 => ExecutionMode::Thumb,
                _ => {
                    io.fail("invalid ARM7TDMI execution mode");
                    ExecutionMode::Arm
                }
            };

            let mut priv_mode = self.privilege_mode as u8;
            priv_mode.state(io);
            self.privilege_mode = PrivilegeMode::from_bits(u32::from(priv_mode));

            self.active_mask.state(io);
            self.active_seq_cycles32.state(io);
            self.active_seq_cycles16.state(io);
            self.active_nonseq_cycles32.state(io);
            self.active_nonseq_cycles16.state(io);
        });
    }
}
