//! Savestates: all of the CPU, with forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::Cpu;

impl Stateful for Cpu {
    /// Section `Z80 `, version 1 for standard Z80 CPUs and version 2 when Z180 mode is enabled.
    /// Loading accepts both version 1 (restoring standard Z80 mode) and version 2.
    fn state(&mut self, io: &mut StateIo) {
        let version = if self.z180 || io.loading() { 2 } else { 1 };
        io.section(*b"Z80 ", version, |io, v| {
            let Self {
                a,
                f,
                bc,
                de,
                hl,
                ix,
                iy,
                sp,
                pc,
                wz,
                af_alt,
                bc_alt,
                de_alt,
                hl_alt,
                i,
                r,
                iff1,
                iff2,
                im,
                q,
                p,
                ei,
                halted,
                nmi_pending,
                prefix,
                z180,
                waits: _,
                cycles,
            } = self;
            a.state(io);
            f.state(io);
            bc.state(io);
            de.state(io);
            hl.state(io);
            ix.state(io);
            iy.state(io);
            sp.state(io);
            pc.state(io);
            wz.state(io);
            af_alt.state(io);
            bc_alt.state(io);
            de_alt.state(io);
            hl_alt.state(io);
            i.state(io);
            r.state(io);
            iff1.state(io);
            iff2.state(io);
            im.state(io);
            q.state(io);
            p.state(io);
            ei.state(io);
            halted.state(io);
            nmi_pending.state(io);
            prefix.state(io);
            cycles.state(io);
            if v >= 2 {
                z180.state(io);
            } else if io.loading() {
                *z180 = false;
            }
            if io.loading() {
                if *im > 2 {
                    io.fail("the Z80 has no interrupt mode above 2");
                }
                if *prefix > 2 || (*prefix != 0 && *halted) {
                    io.fail("the Z80 has a prefix that it cannot have");
                }
            }
        });
    }
}
