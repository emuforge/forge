//! How the chip makes its sound, one sample (72 input clocks, 18 operator slots) at a time, made
//! lazily in batches.
//!
//! **One sample**, in this order: the noise register steps once for each slot; for each operator,
//! its key is seen, its envelope changes state, its phase is read and moved on, its attenuation is
//! set and its envelope steps; then the operators make their outputs, the channels are summed, and
//! the global counter and the tremolo move on. The order inside a sample is ours where no source
//! gives it: each rule says what it rests on.
//!
//! **What is summed.** The chip has one operator unit and one DAC, and puts out the channels one
//! after another, each for 4 of the 72 clocks, melody on its MO pin and rhythm on its RO pin; a
//! rhythm sound is put out twice (the manual, III-4 and figure III-3; andete's notes,
//! `rhythm/rhythm.md`, "Introduction", with the slot of each). The machine's analogue side smooths
//! that into one signal. A sample here is that signal's mean over the 72 clocks, times 18: the sum
//! of the 18 slots, nine channels or six and each rhythm sound twice, with MO and RO counted alike
//! (how a machine weighs its two pins against each other was not measured: a guess).

use crate::tables::{
    TREMOLO_PLACES, attack_step, decay_step, noise_step, phase_step, tremolo, vibrato,
};
use crate::{DIVIDER, Eg, LEVEL, Opll};

/// The 19 bits of a phase counter.
const PHASE_BITS: u32 = (1 << 19) - 1;

/// Operator slots in a sample.
const SLOTS: u32 = 18;

/// The slots in which the high hat and the snare drum read the noise: 13 and 16, the time order of
/// the manual's figure III-3, as andete tabulates it (`rhythm/rhythm.md`); his measurement of
/// both at once (`lfsr/lfsr.txt`, update of 2020-01-02) finds the snare drum's noise three steps
/// after the high hat's.
const HIGH_HAT_SLOT: u32 = 13;
/// See [`HIGH_HAT_SLOT`].
const SNARE_DRUM_SLOT: u32 = 16;

/// For each operator (modulator and carrier of channels 0 to 8), its bit of register $0E in
/// rhythm mode: the bass drum keys both of channel 6's, the high hat channel 7's first and the
/// snare drum its second, the tom-tom channel 8's first and the top cymbal its second (the manual,
/// III-1-7 and table III-9; andete, `rhythm/rhythm.md`, table of operators).
const RHYTHM_KEY: [u8; 18] =
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10, 0x10, 0x01, 0x08, 0x04, 0x02];

/// One operator's settings, from the 8 bytes of an instrument (the manual, III-1-2 to III-1-5;
/// andete, `20151216/ksl.txt`, "Custom instrument settings").
#[derive(Clone, Copy)]
struct Voice {
    /// Tremolo on.
    am: bool,
    /// Vibrato on.
    vib: bool,
    /// EG-TYP: a sustained tone (1) or a percussive one (0).
    sustained: bool,
    /// KSR: how much the key scales the rates.
    ksr: bool,
    /// MULTI.
    multi: u8,
    /// KSL.
    ksl: u8,
    /// TL, the modulator's total level (0.75 dB steps).
    tl: u8,
    /// DM or DC: the half-sine wave.
    half: bool,
    /// AR, DR, SL, RR.
    ar: u8,
    dr: u8,
    sl: u8,
    rr: u8,
}

impl Voice {
    /// The modulator's (`carrier` false) or the carrier's settings.
    fn of(patch: &[u8; 8], carrier: bool) -> Self {
        let k = usize::from(carrier);
        let flags = patch[k];
        Self {
            am: flags & 0x80 != 0,
            vib: flags & 0x40 != 0,
            sustained: flags & 0x20 != 0,
            ksr: flags & 0x10 != 0,
            multi: flags & 0x0F,
            ksl: patch[2 + k] >> 6,
            tl: patch[2] & 0x3F,
            // Register $03: bit 4 the carrier's (DC), bit 3 the modulator's (DM).
            half: patch[3] & if carrier { 0x10 } else { 0x08 } != 0,
            ar: patch[4 + k] >> 4,
            dr: patch[4 + k] & 0x0F,
            sl: patch[6 + k] >> 4,
            rr: patch[6 + k] & 0x0F,
        }
    }
}

/// The effective rate of a 4-bit rate `r` with key scale `rks`: `4 × r + rks`, at most 63, and 0
/// when `r` is 0 (the manual, III-1-2, "RATE = 4 × R + Rks … Note that when R=0, RATE=0"; andete,
/// `20151224/sl-ksr.txt`, measured ten settings).
fn effective(r: u8, rks: u8) -> u8 {
    if r == 0 { 0 } else { (4 * r + rks).min(63) }
}

/// The key scale of the rates: the block's top two bits, or with KSR the block and the F-number's
/// top bit (the manual, table III-2; andete, `20151224/sl-ksr.txt`).
fn key_scale_rate(ksr: bool, block: u8, fnum: u32) -> u8 {
    if ksr { (block << 1) | (fnum >> 8) as u8 } else { block >> 1 }
}

/// [`effective`] with the key scale of [`key_scale_rate`], for the tests.
#[cfg(test)]
pub(crate) fn effective_rate_for_tests(r: u8, ksr: bool, block: u8, fnum: u32) -> u8 {
    effective(r, key_scale_rate(ksr, block, fnum))
}

/// An operator's level for the DAC: its 13-bit output in ones' complement, top 9 bits. The DAC
/// gives +0 and −0 two levels very close together; andete (`20150305.txt`, `20150311.txt`)
/// judged that they are one level on an ideal chip, and here both are 0, so that the output goes
/// from −255 to +255.
fn dac(output: i32) -> i32 {
    let level = output >> 4;
    if level < 0 { level + 1 } else { level }
}

/// What one operator's registers give it, the same for every sample of a batch.
#[derive(Clone, Copy)]
struct SlotSettings {
    voice: Voice,
    /// The key scale of its rates.
    rks: u8,
    /// Its key scale level, in envelope steps.
    ksl: u8,
    /// Its phase step without vibrato.
    step: u32,
}

/// What a channel's registers give it.
#[derive(Clone, Copy, Default)]
struct ChannelSettings {
    fnum: u32,
    block: u8,
    /// FB, of its instrument.
    fb: u8,
}

/// What the registers give each channel and operator, worked out once at the start of each batch
/// ([`Opll::catch_up`]): registers change only between batches. It is not state, and two chips
/// are the same whatever it holds, as it is always worked out again before it is used.
#[derive(Clone)]
pub(crate) struct Derived {
    channels: [ChannelSettings; 9],
    slots: [SlotSettings; 18],
}

impl Default for Derived {
    fn default() -> Self {
        let voice = Voice::of(&[0; 8], false);
        Self {
            channels: [ChannelSettings::default(); 9],
            slots: [SlotSettings { voice, rks: 0, ksl: 0, step: 0 }; 18],
        }
    }
}

impl std::fmt::Debug for Derived {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Derived")
    }
}

impl PartialEq for Derived {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Derived {}

/// What the first half of a sample leaves for the outputs: each operator's phase, attenuation and
/// envelope level.
struct Prepared {
    phase: [u32; 18],
    attenuation: [u8; 18],
    level: [u8; 18],
    half: [bool; 18],
}

impl Opll {
    /// Makes every sample that starts before `at`.
    pub(crate) fn catch_up(&mut self, at: u64) {
        let target = at.div_ceil(DIVIDER);
        if self.sample < target {
            self.derive();
        }
        while self.sample < target {
            let sample = self.make_sample();
            self.out.push((sample * LEVEL) as i16);
            self.sample += 1;
        }
    }

    /// The instrument that channel `channel` plays: in rhythm mode, channels 6 to 8 play the three
    /// rhythm instruments (the manual, III-1-7); otherwise INST 0 is the user's (registers $00 to
    /// $07) and 1 to 15 the built-in ones (III-1-8).
    fn patch(&self, channel: usize, rhythm: bool) -> [u8; 8] {
        if rhythm && channel >= 6 {
            return self.patches[15 + channel - 6];
        }
        match self.instrument[channel] >> 4 {
            0 => self.user,
            n => self.patches[usize::from(n) - 1],
        }
    }

    /// One operator's output, or +0 while its envelope is at 124 or more: andete
    /// (`20160716/small-signals.txt`) measured that the output stays at +0 from envelope level 124
    /// on, for the carrier and the modulator alike, however low the other attenuations are.
    pub(crate) fn operator(&self, phase: u32, half: bool, attenuation: u8, level: u8) -> i32 {
        if level >= 124 { 0 } else { self.tables.operator(phase & 0x3FF, half, attenuation) }
    }

    /// Works out [`Derived`] from the registers as they are now.
    fn derive(&mut self) {
        let rhythm = self.rhythm & 0x20 != 0;
        for channel in 0..9 {
            let patch = self.patch(channel, rhythm);
            let fnum = u32::from(self.fnum[channel]) | (u32::from(self.key[channel] & 1) << 8);
            let block = (self.key[channel] >> 1) & 7;
            self.derived.channels[channel] = ChannelSettings { fnum, block, fb: patch[3] & 7 };
            for carrier in [false, true] {
                let voice = Voice::of(&patch, carrier);
                self.derived.slots[2 * channel + usize::from(carrier)] = SlotSettings {
                    voice,
                    rks: key_scale_rate(voice.ksr, block, fnum),
                    ksl: self.tables.key_scale(voice.ksl, block, fnum),
                    step: phase_step(fnum, block, voice.multi, 0),
                };
            }
        }
    }

    /// The first half of a sample: keys, envelopes and phases of all 18 operators.
    fn prepare(&mut self, rhythm: bool) -> Prepared {
        let counter = self.counter;
        let tremolo = tremolo(self.am);
        let mut prepared =
            Prepared { phase: [0; 18], attenuation: [0; 18], level: [0; 18], half: [false; 18] };
        for channel in 0..9 {
            let ChannelSettings { fnum, block, .. } = self.derived.channels[channel];
            let channel_key = self.key[channel] & 0x10 != 0;
            let sus = self.key[channel] & 0x20 != 0;
            let volume = self.instrument[channel];
            for carrier in [false, true] {
                let slot = 2 * channel + usize::from(carrier);
                let SlotSettings { voice, rks, ksl, step } = self.derived.slots[slot];
                // In rhythm mode both register $0E and the channel's key bit key an operator:
                // andete (`rhythm/rhythm.md`, "Introduction") found them OR'ed.
                let key = channel_key || (rhythm && self.rhythm & RHYTHM_KEY[slot] != 0);
                // A carrier releases when its key goes off; a modulator does not, it goes on as it
                // was (andete, `20151231/envelope.txt`, "Modulator and carrier operator"). The
                // high hat and the tom-tom are played by modulators alone, which "always act like a
                // carrier" (`rhythm/rhythm.md`): that they release too is our reading of it.
                let alone = rhythm && channel >= 7;
                let releases = carrier || alone;
                let op = &mut self.ops[slot];

                // The envelope's state (andete, `20151231/envelope.txt`, "The underlying model").
                // A key going on starts the damp phase.
                if key && !op.key {
                    op.eg = Eg::Damp;
                }
                op.key = key;
                let release = releases && !key;
                let mut restart = false;
                if !release {
                    // The damp phase ends at level 124 (andete, `20170126/attack.txt`, 2.9: an
                    // attack after a damp starts at 124, after a finished release at 127). The
                    // phase counter starts again at 0 with the attack (`20151203/mod-car.txt`:
                    // every note looks the same; `20170126/attack.txt`, 2.1). With attack rate 15
                    // the level is 0 at once and the decay starts (2.8). He set AR to 15; that the
                    // chip looks at the effective rate (60 or more, which AR 14 with a high key
                    // scale also reaches) is a guess.
                    if op.eg == Eg::Damp && op.env >= 124 {
                        restart = true;
                        if effective(voice.ar, rks) >= 60 {
                            op.env = 0;
                            op.eg = Eg::Decay;
                        } else {
                            op.eg = Eg::Attack;
                        }
                    }
                    // The attack ends at level 0 (the manual, III-3: "Attack stops and decay begins
                    // at 0 dB").
                    if op.eg == Eg::Attack && op.env == 0 {
                        op.eg = Eg::Decay;
                    }
                    // The decay ends when the level's top four bits are the sustain level, 3 dB
                    // (8 steps) each: andete (`20151224/sl-ksr.txt`) measured 8 × SL, and
                    // (`20151231/envelope.txt`, b2 and b3) that an SL set above the level is never
                    // met, and that a level of 9 stops at SL 1, so the low bits are not compared.
                    if op.eg == Eg::Decay && op.env >> 3 == voice.sl {
                        op.eg = Eg::Sustain;
                    }
                }

                // The phase: the modulator's output uses the counter before its step and the
                // carrier's after it, so that the modulator runs one sample behind (andete,
                // `20151203/mod-car.txt`, "mod is 1 sample behind car", which matched every
                // measured sample).
                if restart {
                    op.phase = 0;
                }
                let step = if voice.vib {
                    phase_step(fnum, block, voice.multi, vibrato(fnum, counter >> 10))
                } else {
                    step
                };
                if carrier {
                    op.phase = (op.phase + step) & PHASE_BITS;
                    prepared.phase[slot] = op.phase >> 9;
                } else {
                    prepared.phase[slot] = op.phase >> 9;
                    op.phase = (op.phase + step) & PHASE_BITS;
                }

                // The attenuation in envelope steps, at most 127 (andete,
                // `20160716/small-signals.txt`, "the total attenuation level is clipped at 127"):
                // the modulator's TL (0.75 dB, two steps) or the channel's volume (3 dB, eight
                // steps; in rhythm mode the sounds' volumes in $36 to $38, the manual, III-1-8),
                // the key scale level, the envelope and the tremolo.
                let base = if carrier {
                    8 * (volume & 0x0F)
                } else if alone {
                    8 * (volume >> 4)
                } else {
                    2 * voice.tl
                };
                let am = if voice.am { tremolo } else { 0 };
                let op = &mut self.ops[slot];
                let total = u16::from(base) + u16::from(ksl) + u16::from(op.env) + u16::from(am);
                prepared.attenuation[slot] = total.min(127) as u8;
                prepared.level[slot] = op.env;
                prepared.half[slot] = voice.half;

                // The envelope's step. Released: rate 5 with SUS on, else RR in a sustained tone
                // and 7 in a percussive one. Damp: rate 12. Sustain: 0 in a sustained tone and RR
                // in a percussive one. All with the key scale (andete, `20151231/envelope.txt`;
                // the manual, III-1-6, "When this bit is '1', the RR with the key off will be 5").
                let (rate, attack) = if release {
                    let r = if sus {
                        5
                    } else if voice.sustained {
                        voice.rr
                    } else {
                        7
                    };
                    (effective(r, rks), false)
                } else {
                    match op.eg {
                        Eg::Damp => (effective(12, rks), false),
                        Eg::Attack => (effective(voice.ar, rks), true),
                        Eg::Decay => (effective(voice.dr, rks), false),
                        Eg::Sustain => {
                            (effective(if voice.sustained { 0 } else { voice.rr }, rks), false)
                        }
                    }
                };
                op.env = if attack {
                    attack_step(op.env, rate, counter)
                } else {
                    decay_step(op.env, rate, counter)
                };
            }
        }
        prepared
    }

    /// Channel `channel` as two operators: the modulator with its feedback, then the carrier with
    /// the modulator's output added to its phase. andete (`20151203/mod-car.txt` and
    /// `20151212/fb.txt`) found a model that gives every measured sample: the modulator's output
    /// keeps 12 bits (its 13-bit output halved), twice that is added to the carrier's 10-bit phase,
    /// and with FB above 0 the sum of the modulator's last two outputs, shifted right by `8 − FB`,
    /// is added to its own phase. Returns the carrier's output.
    fn two_operators(&mut self, channel: usize, prepared: &Prepared, fb: u8) -> i32 {
        let (m, c) = (2 * channel, 2 * channel + 1);
        let [last, before] = self.feedback[channel].map(i32::from);
        let feedback = if fb == 0 { 0 } else { (last + before) >> (8 - fb) };
        let modulator = self.operator(
            prepared.phase[m].wrapping_add_signed(feedback),
            prepared.half[m],
            prepared.attenuation[m],
            prepared.level[m],
        ) >> 1;
        self.feedback[channel] = [modulator as i16, last as i16];
        self.operator(
            prepared.phase[c].wrapping_add_signed(2 * modulator),
            prepared.half[c],
            prepared.attenuation[c],
            prepared.level[c],
        )
    }

    /// Makes one sample: what the DAC puts out in it, summed (see the module's comment).
    pub(crate) fn make_sample(&mut self) -> i32 {
        // The noise register steps once each slot (andete, `lfsr/lfsr.txt`, update of 2020-01-02).
        let (mut high_hat_noise, mut snare_drum_noise) = (false, false);
        for slot in 0..SLOTS {
            if slot == HIGH_HAT_SLOT {
                high_hat_noise = self.noise & 1 != 0;
            }
            if slot == SNARE_DRUM_SLOT {
                snare_drum_noise = self.noise & 1 != 0;
            }
            self.noise = noise_step(self.noise);
        }

        let rhythm = self.rhythm & 0x20 != 0;
        let prepared = self.prepare(rhythm);
        let mut sum = 0;
        for channel in 0..if rhythm { 6 } else { 9 } {
            let fb = self.derived.channels[channel].fb;
            let out = dac(self.two_operators(channel, &prepared, fb));
            if self.muted & (1 << channel) == 0 {
                sum += out;
            }
        }
        if rhythm {
            sum += 2 * self.rhythm_sounds(&prepared, high_hat_noise, snare_drum_noise);
        }

        self.counter = self.counter.wrapping_add(1);
        // The tremolo moves on every 64 samples (andete, `20151128/am.txt`); on which of them is
        // not known (a guess: when the counter's low six bits come back to 0).
        if self.counter & 63 == 0 {
            self.am = (self.am + 1) % TREMOLO_PLACES;
        }
        sum
    }

    /// The five rhythm sounds' outputs for the DAC, summed once (each is put out twice).
    ///
    /// - **Bass drum**: channel 6 as two operators, like a melody channel.
    /// - **Tom-tom**: channel 8's modulator alone, at its own phase.
    /// - **Top cymbal, high hat, snare drum**: one operator each, at a phase that is made from bits
    ///   of other phases and the noise. andete (`rhythm/rhythm.md`) found by measurement the
    ///   rules below; for the cymbal and the high hat he found 16 forms that differ only by where
    ///   the two phase counters start, and in the section "Nuke.YKT" chose the form that is also
    ///   what a later, more accurate model gives (he checked that his measurements agree). With
    ///   `m` the high hat's phase (channel 7's modulator) and `c` the cymbal's (channel 8's
    ///   carrier): `x = (c5 ^ c3) | (m7 ^ m2) | (c5 ^ m3)`;
    ///   - top cymbal: `x << 9 | 0x100`, full scale either way (his measurement: it reaches −255
    ///     and +255);
    ///   - high hat: `x << 9 | 0xD0` when `x` differs from the noise, else `x << 9 | 0x34`;
    ///   - snare drum: with `b` bit 8 of the high hat's phase, `b << 9 | (b ^ noise) << 8`
    ///     (+0, −full, +full, −0; he measured all four). Which operator's bit 8 it is he could not
    ///     tell from outside (channel 7's modulator or carrier); the model he compared with uses
    ///     the high hat's, and so does this: a guess backed by that only.
    ///
    /// Each takes its phase bits from the phases that the operators use in the same sample (a
    /// guess: inside a sample, the slots come at different times).
    fn rhythm_sounds(&mut self, prepared: &Prepared, hh_noise: bool, sd_noise: bool) -> i32 {
        let fb = self.derived.channels[6].fb;
        let bass_drum = dac(self.two_operators(6, prepared, fb));
        let (hh, sd, tom, tc) = (14, 15, 16, 17);
        let bit = |phase: u32, n: u32| phase >> n & 1;
        let (m, c) = (prepared.phase[hh], prepared.phase[tc]);
        let x = (bit(c, 5) ^ bit(c, 3)) | (bit(m, 7) ^ bit(m, 2)) | (bit(c, 5) ^ bit(m, 3));
        let high_hat_phase = (x << 9) | if (x != 0) != hh_noise { 0xD0 } else { 0x34 };
        let b = bit(m, 8);
        let snare_drum_phase = (b << 9) | ((b ^ u32::from(sd_noise)) << 8);
        let top_cymbal_phase = (x << 9) | 0x100;
        let one = |op: usize, phase: u32| {
            dac(self.operator(
                phase,
                prepared.half[op],
                prepared.attenuation[op],
                prepared.level[op],
            ))
        };
        let sounds = [
            (crate::mute::BASS_DRUM, bass_drum),
            (crate::mute::HIGH_HAT, one(hh, high_hat_phase)),
            (crate::mute::SNARE_DRUM, one(sd, snare_drum_phase)),
            (crate::mute::TOM_TOM, one(tom, prepared.phase[tom])),
            (crate::mute::TOP_CYMBAL, one(tc, top_cymbal_phase)),
        ];
        sounds.iter().filter(|(bit, _)| self.muted & bit == 0).map(|&(_, out)| out).sum()
    }

    /// [`Opll::catch_up`], one sample at a time from outside, the plain way: what a batch has to
    /// give.
    #[cfg(test)]
    pub(crate) fn catch_up_one_by_one(&mut self, at: u64) {
        while self.sample < at.div_ceil(DIVIDER) {
            let one = (self.sample + 1) * DIVIDER;
            self.catch_up(one);
        }
    }
}
