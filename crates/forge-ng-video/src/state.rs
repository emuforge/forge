//! Savestate serialization for [`Lspc2`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::Lspc2;

impl Stateful for Lspc2 {
    /// Section `LSPC`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"LSPC", 1, |io, _| {
            for w in &mut self.vram_low {
                w.state(io);
            }
            for w in &mut self.vram_high {
                w.state(io);
            }
            for bank in &mut self.palette_ram {
                for w in bank.iter_mut() {
                    w.state(io);
                }
            }
            self.vram_addr.state(io);
            self.vram_mod.state(io);
            self.vram_read_buf.state(io);
            self.palette_bank.state(io);
            self.shadow.state(io);
            self.auto_anim_speed.state(io);
            self.auto_anim_disable.state(io);
            self.auto_anim_counter.state(io);
            self.auto_anim_frame.state(io);
            self.timer_reload.state(io);
            self.timer_counter.state(io);
            self.timer_control.state(io);
            self.timer_irq_pending.state(io);
            self.vblank_irq_pending.state(io);
            self.scanline.state(io);
            self.fix_enabled.state(io);
            self.sprites_enabled.state(io);
            self.video_enabled.state(io);
            self.use_bios_fix.state(io);
            if io.loading() {
                self.palette_bank &= 1;
                if self.scanline >= crate::SCANLINES_PER_FRAME {
                    io.fail("LSPC2 scanline out of range");
                }
                self.rebuild_caches();
            }
        });
    }
}
