//! Versioned savestate serialization for [`Ymf278b`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{CLOCKS_PER_FM_SAMPLE, SampleBits, WaveEnvState, Ymf278b};

impl Stateful for Ymf278b {
    /// Section `OPL4`, version 2. Version 1 has no FM clock: it starts with a sample.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"OPL4", 2, |io, version| {
            self.opl.state(io);
            self.opl4_mode.state(io);
            self.wave_addr.state(io);
            self.wave_table_header.state(io);
            self.mem_type.state(io);
            self.mem_access.state(io);
            self.mem_addr.state(io);
            self.fm_mix_l.state(io);
            self.fm_mix_r.state(io);
            self.pcm_mix_l.state(io);
            self.pcm_mix_r.state(io);
            self.eg_clock.state(io);

            for v in &mut self.voices {
                v.wave_num.state(io);
                v.header_dirty.state(io);
                let mut bits_tag = v.bits as u8;
                bits_tag.state(io);
                if io.loading() {
                    match SampleBits::from_u8(bits_tag) {
                        Some(b) => v.bits = b,
                        None => io.fail("YMF278B voice sample format invalid"),
                    }
                }
                v.start_addr.state(io);
                v.loop_addr.state(io);
                v.end_len.state(io);

                v.fnum.state(io);
                let mut oct_u8 = v.oct as u8;
                oct_u8.state(io);
                v.oct = oct_u8 as i8;
                v.pos.state(io);
                v.frac.state(io);

                v.tl.state(io);
                v.tl_current.state(io);
                v.ld.state(io);
                v.panpot.state(io);
                v.output_ch.state(io);

                v.key_on.state(io);
                v.damp.state(io);
                v.pseudo_reverb.state(io);
                v.ar.state(io);
                v.d1r.state(io);
                v.dl.state(io);
                v.d2r.state(io);
                v.rc.state(io);
                v.rr.state(io);

                let mut env_tag = v.env_state as u8;
                env_tag.state(io);
                if io.loading() {
                    match WaveEnvState::from_u8(env_tag) {
                        Some(st) => v.env_state = st,
                        None => io.fail("YMF278B voice envelope state invalid"),
                    }
                }
                v.env_level.state(io);

                v.lfo_freq.state(io);
                v.vib.state(io);
                v.am.state(io);
                v.lfo_reset.state(io);
                v.lfo_phase.state(io);
            }

            if version >= 2 {
                self.fm_clock.state(io);
                for out in self.fm_out.as_flattened_mut() {
                    out.state(io);
                }
            } else {
                self.fm_clock = 0;
                self.fm_out = [[0; 2]; 2];
            }

            if io.loading() {
                let mut sane = self.fm_clock < CLOCKS_PER_FM_SAMPLE
                    && self.wave_table_header <= 7
                    && self.mem_type <= 1
                    && self.mem_addr <= 0x3F_FFFF
                    && self.fm_mix_l <= 7
                    && self.fm_mix_r <= 7
                    && self.pcm_mix_l <= 7
                    && self.pcm_mix_r <= 7;
                for v in &self.voices {
                    sane &= v.wave_num <= 511
                        && v.start_addr <= 0x3F_FFFF
                        && (1..=0x1_0000).contains(&v.end_len)
                        && v.fnum <= 1023
                        && (-8..=7).contains(&v.oct)
                        && v.tl <= 127
                        && v.tl_current <= 511
                        && v.panpot <= 15
                        && v.ar <= 15
                        && v.d1r <= 15
                        && v.dl <= 15
                        && v.d2r <= 15
                        && v.rc <= 15
                        && v.rr <= 15
                        && v.env_level <= 1023
                        && v.lfo_freq <= 7
                        && v.vib <= 7
                        && v.am <= 7;
                }
                if !sane {
                    io.fail("YMF278B savestate invariants violated");
                }
            }
        });
    }
}
