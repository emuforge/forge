//! Savestates for [`Tia`] using forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Tia, VideoStandard};

impl Stateful for Tia {
    /// Section `TIA `, version 1. Does not save the transient framebuffer or audio buffer (they
    /// are rebuilt by the next frame).
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"TIA ", 1, |io, _| {
            let mut std_id = match self.standard {
                VideoStandard::Ntsc => 0u8,
                VideoStandard::Pal => 1u8,
            };
            std_id.state(io);
            self.hpos.state(io);
            self.scanline.state(io);
            self.clocks.state(io);
            self.vsync.state(io);
            self.vsync_lines.state(io);
            self.frame_ready.state(io);
            self.vblank.state(io);
            self.wsync.state(io);
            self.colors.state(io);
            self.pf0.state(io);
            self.pf1.state(io);
            self.pf2.state(io);
            self.ctrlpf.state(io);
            self.pf_line.state(io);
            self.pf_pending_line.state(io);
            self.pf_delay.state(io);
            self.pf_latched.state(io);
            self.grp0.state(io);
            self.grp0_old.state(io);
            self.grp1.state(io);
            self.grp1_old.state(io);
            self.vdelp0.state(io);
            self.vdelp1.state(io);
            self.refp0.state(io);
            self.refp1.state(io);
            self.nusiz0.state(io);
            self.nusiz1.state(io);
            self.p0_pos.state(io);
            self.p1_pos.state(io);
            self.enam0.state(io);
            self.enam1.state(io);
            self.resmp0.state(io);
            self.resmp1.state(io);
            self.m0_pos.state(io);
            self.m1_pos.state(io);
            self.enabl.state(io);
            self.enabl_old.state(io);
            self.vdelbl.state(io);
            self.bl_pos.state(io);
            self.hm.state(io);
            self.hmove_blank.state(io);
            self.hmove_counter.state(io);
            self.hmove_latches.state(io);
            self.collisions.state(io);
            self.inpt4_latch.state(io);
            self.inpt5_latch.state(io);
            self.paddle_lines.state(io);
            self.channels[0].state(io);
            self.channels[1].state(io);

            if io.loading() {
                self.standard = match std_id {
                    0 => VideoStandard::Ntsc,
                    1 => VideoStandard::Pal,
                    _ => {
                        io.fail("invalid TIA video standard");
                        self.standard
                    }
                };
                if self.hpos >= crate::CLOCKS_PER_LINE {
                    io.fail("invalid TIA hpos");
                    self.hpos = 0;
                }
                if self.p0_pos >= 160
                    || self.p1_pos >= 160
                    || self.m0_pos >= 160
                    || self.m1_pos >= 160
                    || self.bl_pos >= 160
                {
                    io.fail("invalid TIA object phase");
                    self.p0_pos %= 160;
                    self.p1_pos %= 160;
                    self.m0_pos %= 160;
                    self.m1_pos %= 160;
                    self.bl_pos %= 160;
                }
                self.nusiz0 &= 0x37;
                self.nusiz1 &= 0x37;
                for c in &mut self.colors {
                    *c &= 0x7F;
                }
                for h in &mut self.hm {
                    *h &= 0x0F;
                }
                self.hmove_latches &= 0x1F;
                self.pf_latched &= 1;
                self.update_p0_eff();
                self.update_p1_eff();
            }
        });
    }
}
