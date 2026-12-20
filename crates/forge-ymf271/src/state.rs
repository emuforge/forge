//! Savestates: section `Y271`, version 2. Version 1 kept other units for what a slot is doing; from
//! it the registers are taken, and notes that sounded are let go.

use forge_state::{StateIo, Stateful};

use crate::slot::{Phase, Registers, Slot};
use crate::{PcmVoice, Sync, Ymf271};

impl Stateful for Phase {
    fn state(&mut self, io: &mut StateIo) {
        const ALL: [Phase; 5] =
            [Phase::Off, Phase::Attack, Phase::Decay1, Phase::Decay2, Phase::Release];
        let mut n = ALL.iter().position(|p| p == self).unwrap_or(0) as u8;
        n.state(io);
        match ALL.get(usize::from(n)) {
            Some(&p) => *self = p,
            None => io.fail("invalid YMF271 envelope phase"),
        }
    }
}

impl Stateful for Registers {
    fn state(&mut self, io: &mut StateIo) {
        self.key.state(io);
        for v in [
            &mut self.ext_out,
            &mut self.lfo_freq,
            &mut self.lfo_wave,
            &mut self.pms,
            &mut self.ams,
            &mut self.detune,
            &mut self.multiple,
            &mut self.total_level,
            &mut self.key_scale,
            &mut self.attack,
            &mut self.decay1,
            &mut self.decay2,
            &mut self.decay1_level,
            &mut self.release,
            &mut self.block,
            &mut self.block_latch,
            &mut self.fns_latch,
            &mut self.feedback,
            &mut self.waveform,
            &mut self.algorithm,
        ] {
            v.state(io);
        }
        self.fns.state(io);
        self.accumulate.state(io);
        self.levels.state(io);
    }
}

impl Stateful for Slot {
    fn state(&mut self, io: &mut StateIo) {
        self.regs.state(io);
        self.phase.state(io);
        self.level.state(io);
        self.slopes.state(io);
        self.pos.state(io);
        self.lfo.state(io);
        self.last.state(io);
    }
}

impl Stateful for PcmVoice {
    fn state(&mut self, io: &mut StateIo) {
        self.start.state(io);
        self.end.state(io);
        self.repeat.state(io);
        self.alternate.state(io);
        self.control.state(io);
    }
}

fn sync_state(sync: &mut Sync, io: &mut StateIo) {
    let mut bits = *sync as u8;
    bits.state(io);
    *sync = Sync::new(bits);
}

impl Ymf271 {
    fn current(&mut self, io: &mut StateIo) {
        self.selected.state(io);
        for slot in &mut self.slots {
            slot.state(io);
        }
        for sync in &mut self.sync {
            sync_state(sync, io);
        }
        for voice in &mut self.voices {
            voice.state(io);
        }
        self.flags.state(io);
        self.ended.state(io);
        self.timer_a.state(io);
        self.timer_b.state(io);
        self.timer_control.state(io);
        self.left_a.state(io);
        self.left_b.state(io);
        self.whole.state(io);
        self.address.state(io);
        self.reading.state(io);
        self.latch.state(io);
        // Samples that were counted are made after the load, as they would have been.
        self.pending.state(io);
        let mut made = self.made.len() as u32;
        made.state(io);
        if io.loading() {
            self.made.clear();
            self.made.resize(made.min(1 << 16) as usize, [0; 4]);
        }
        for frame in &mut self.made {
            frame.state(io);
        }
    }

    /// Version 1, which only loads.
    fn first_version(&mut self, io: &mut StateIo) {
        fn take<T: Stateful + Default>(io: &mut StateIo) -> T {
            let mut v = T::default();
            v.state(io);
            v
        }
        let selected: [u8; 7] = take(io);
        self.selected[..7].copy_from_slice(&selected);
        self.flags = take(io);
        self.ended = 0;
        let _: u16 = take(io);
        self.timer_a = take(io);
        self.left_a = u32::from(take::<u16>(io)).max(1);
        self.timer_b = take(io);
        let (counter, part): (u16, u8) = (take(io), take(io));
        self.left_b = (u32::from(counter) * 16).saturating_sub(u32::from(part)).max(1);
        self.timer_control = take(io);
        self.address = take(io);
        self.reading = take(io);
        self.latch = take(io);
        let _: u32 = take(io);
        for sync in &mut self.sync {
            *sync = Sync::new(take(io));
            let _: bool = take(io);
        }
        for slot in &mut self.slots {
            *slot = Slot::new();
            let r = &mut slot.regs;
            r.key = take(io);
            let _: bool = take(io);
            r.ext_out = take(io);
            r.lfo_freq = take(io);
            let wave: [u8; 3] = [take(io), take(io), take(io)];
            // The register as it was written, whose fields version 1 cut in another way.
            let wave = wave[0] | wave[1] << 2 | wave[2] << 5;
            (r.lfo_wave, r.pms, r.ams) = (wave & 3, wave >> 3 & 7, wave >> 6);
            let _: u32 = take(io);
            r.detune = take(io);
            r.multiple = take(io);
            r.total_level = take(io);
            r.key_scale = take(io);
            r.attack = take(io);
            r.decay1 = take(io);
            r.decay2 = take(io);
            r.decay1_level = take(io);
            r.release = take(io);
            r.fns = take(io);
            r.block = take(io);
            (r.fns_latch, r.block_latch) = ((r.fns >> 8) as u8, r.block);
            r.feedback = take(io);
            r.waveform = take(io);
            r.accumulate = take(io);
            r.algorithm = take(io);
            let levels: [u8; 4] = take(io);
            r.levels = [levels[1], levels[0], levels[3], levels[2]];
            let _: [u32; 2] = take(io);
            let _: u8 = take(io);
            let _: u16 = take(io);
            let _: [i32; 2] = take(io);
            let _: i32 = take(io);
        }
        for voice in &mut self.voices {
            voice.start = take(io);
            voice.end = take(io);
            voice.repeat = take(io);
            let _: [bool; 2] = take(io);
            voice.alternate = take(io);
            voice.control = take(io);
            let _: u32 = take(io);
            let _: [bool; 2] = take(io);
            let _: u16 = take(io);
            let _: u8 = take(io);
            let _: bool = take(io);
        }
        self.pending = 0;
        self.made.clear();
    }
}

impl Stateful for Ymf271 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"Y271", 2, |io, version| {
            if version < 2 {
                self.first_version(io);
            } else {
                self.current(io);
            }
            if io.loading() {
                self.left_a = self.left_a.max(1);
                self.left_b = self.left_b.max(1);
                for at in 0..crate::NUM_SLOTS {
                    self.set_step(at);
                    self.slots[at].set_lfo();
                }
            }
        });
    }
}
