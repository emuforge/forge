//! Savestate serialization for [`Es550x`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{Es550x, SampleEndian, Variant};

impl Stateful for Variant {
    fn state(&mut self, io: &mut StateIo) {
        let mut tag = match self {
            Self::Es5505 => 0u8,
            Self::Es5506 => 1u8,
        };
        tag.state(io);
        if io.loading() {
            match tag {
                0 => *self = Self::Es5505,
                1 => *self = Self::Es5506,
                _ => io.fail("invalid ES550x variant tag"),
            }
        }
    }
}

impl Stateful for SampleEndian {
    fn state(&mut self, io: &mut StateIo) {
        let mut tag = match self {
            Self::Big => 0u8,
            Self::Little => 1u8,
        };
        tag.state(io);
        if io.loading() {
            match tag {
                0 => *self = Self::Big,
                1 => *self = Self::Little,
                _ => io.fail("invalid ES550x sample endianness tag"),
            }
        }
    }
}

impl Stateful for Es550x {
    /// Section `E55X`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"E55X", 1, |io, _| {
            self.variant.state(io);
            self.sample_endian.state(io);
            self.page.state(io);
            self.active_voices.state(io);
            self.mode.state(io);
            self.sermode.state(io);
            self.par.state(io);
            self.w_st.state(io);
            self.dbl.state(io);
            self.lba.state(io);
            self.dp.state(io);
            self.ir.state(io);
            self.write_latch.state(io);
            self.read_latch.state(io);
            self.ramp_tick.state(io);
            for ch in &mut self.channel_out {
                ch.0.state(io);
                ch.1.state(io);
            }
            for v in &mut self.voices {
                v.control.state(io);
                v.freqcount.state(io);
                v.start.state(io);
                v.end.state(io);
                v.accum.state(io);
                v.lvol.state(io);
                v.rvol.state(io);
                v.lvramp.state(io);
                v.rvramp.state(io);
                v.ecount.state(io);
                v.k2.state(io);
                v.k2ramp.state(io);
                v.k1.state(io);
                v.k1ramp.state(io);
                v.o4n1.state(io);
                v.o3n2.state(io);
                v.o3n1.state(io);
                v.o2n2.state(io);
                v.o2n1.state(io);
                v.o1n1.state(io);
            }
        });
    }
}
