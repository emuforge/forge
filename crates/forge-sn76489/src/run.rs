//! How the chip makes its sound: three tone counters with their flip-flops, the noise register and
//! its clock, the attenuators, and the samples, made lazily in batches.
//!
//! **One step** of the chip (16 input clocks) gives the output of the state at its start; then
//! each counter counts and the noise register may shift. A batch runs many steps at once where no
//! output can change (no counter reloads and no shift comes before the end of the run, and the
//! sample is not done), which gives the same as running them one at a time: a test compares both.

use crate::{Psg, STEP, STEPS_PER_SAMPLE, SWING};

/// Half of a channel's swing for each attenuation: `SWING / 2` lowered by 2 dB a step, and 0 at
/// 15. TI data sheet, table 1 (2, 4, 8 and 16 dB from the four bits, "OFF" when all are set) and
/// SMS Power!'s SN76489 page, "Volume/attenuation" (2 dB per step, the last one silent). A step of
/// 2 dB is a ratio of 10^(-2/20) in voltage. The data sheet allows each weight ±1 dB; the real
/// curve of each machine was not measured (a gap).
const HALF: [i32; 16] = half_levels();

/// The tenth root of ten, by Newton's method: the ratio of two steps' voltages, which are 2 dB
/// apart (10^(2/20)).
const fn tenth_root_of_ten() -> f64 {
    let mut x = 1.25;
    let mut i = 0;
    while i < 20 {
        let mut power = 1.0;
        let mut k = 0;
        while k < 9 {
            power *= x;
            k += 1;
        }
        // x - (x^10 - 10) / (10 x^9)
        x -= (power * x - 10.0) / (10.0 * power);
        i += 1;
    }
    x
}

/// [`HALF`], made from the rule.
const fn half_levels() -> [i32; 16] {
    let ratio = tenth_root_of_ten();
    let mut levels = [0; 16];
    let mut level = (SWING / 2) as f64;
    let mut v = 0;
    while v < 15 {
        // Rounded to the nearest whole number; every level is positive.
        levels[v] = (level + 0.5) as i32;
        level /= ratio;
        v += 1;
    }
    levels
}

/// The noise register's rates 0 to 2 shift it once in 32, 64 or 128 steps: TI data sheet, table 3
/// (N/512, N/1024, N/2048 of the input clock N, which is 16 input clocks a step). The block
/// diagram makes them by dividing the step clock by 16 and then by 2, 4 or 8, a divider that runs
/// freely, so a change of rate does not restart it: here it shifts at the end of each step whose
/// number plus one is a multiple of the period. Where that divider stands at power on is not known
/// (a guess: at 0).
const fn fixed_rate_period(rate: u8) -> u64 {
    32 << rate
}

impl Psg {
    /// Makes every step that starts before `at`.
    pub(crate) fn catch_up(&mut self, at: u64) {
        let target = at.div_ceil(STEP);
        if target > self.step {
            self.run(target - self.step);
        }
    }

    /// Whether the noise register shifts on tone channel 2's flip-flop: rate 3. TI data sheet,
    /// table 3 ("Tone Generator #3 Output") and its block diagram, where the noise's rate is chosen
    /// between its own divider and tone 3's divide-by-two.
    fn noise_follows_tone_2(&self) -> bool {
        self.noise & 3 == 3
    }

    /// What one step gives, left and right: each channel's level on each side that the stereo
    /// register lets it.
    fn levels(&self) -> [i32; 2] {
        let mut sides = [0; 2];
        for (channel, &volume) in self.volume.iter().enumerate() {
            let half = HALF[usize::from(volume)];
            let level = if channel < 3 {
                // A tone channel's flip-flop. A period of 0 or 1 gives a constant high output
                // instead: SMS Power!'s SN76489 page, "Tone channels" (used to play samples on
                // Sega's machines). The same page doubts it holds on TI's chip ("may be a feature
                // of Sega's implementation"); here it does on both, a guess for TI's.
                if self.tone[channel] <= 1 || self.flip & (1 << channel) != 0 {
                    half
                } else {
                    -half
                }
            } else if self.shift & 1 != 0 {
                // The noise channel plays bit 0 of its register, 0 or 1 (the same page, "An
                // implementation of the noise shift register"; its prose calls it the bit that is
                // shifted out, one shift later; the difference is a delay of one shift).
                2 * half
            } else {
                0
            };
            if self.stereo & (0x10 << channel) != 0 {
                sides[0] += level;
            }
            if self.stereo & (1 << channel) != 0 {
                sides[1] += level;
            }
        }
        sides
    }

    /// One shift of the noise register: right by one, the new bit into its top. White noise feeds
    /// back the parity of its taps, "periodic" noise bit 0, so that "periodic" noise plays the
    /// register round in a loop as long as it is (SMS Power!'s SN76489 page, "The Linear Feedback
    /// Shift Register"; bit 2 of the control register chooses white, TI data sheet, table 2).
    pub(crate) fn shift_noise(&mut self) {
        let feedback = if self.noise & 4 != 0 {
            (self.shift & self.kind.white_taps()).count_ones() & 1
        } else {
            u32::from(self.shift & 1)
        };
        self.shift = (self.shift >> 1) | ((feedback as u16) << (self.kind.noise_width() - 1));
    }

    /// Adds `steps` steps of the same output to the sample being made, and gives the sample when
    /// it has all of its steps: the mean of them, rounded to the nearest (our design, see
    /// [`STEPS_PER_SAMPLE`]).
    fn add(&mut self, steps: u8, levels: [i32; 2]) {
        self.sum[0] += levels[0] * i32::from(steps);
        self.sum[1] += levels[1] * i32::from(steps);
        self.part += steps;
        if self.part == STEPS_PER_SAMPLE {
            let parts = i32::from(STEPS_PER_SAMPLE);
            // The levels are at most 20,480 apart from 0, so a mean fits in 16 bits.
            let mean = |sum: i32| (2 * sum + parts).div_euclid(2 * parts) as i16;
            let (left, right) = (mean(self.sum[0]), mean(self.sum[1]));
            self.out.push(left, right);
            self.part = 0;
            self.sum = [0; 2];
        }
    }

    /// Steps until tone channel `channel` reloads its counter (its next edge).
    fn steps_to_reload(&self, channel: usize) -> u64 {
        u64::from(self.count[channel].max(1))
    }

    /// Runs `steps` steps of a tone counter, and returns how many times it reloaded. The counter
    /// counts down once a step; when it reaches zero, it reloads the period and toggles its
    /// flip-flop, so that a half wave lasts `period` steps and the tone is N / (32 × period) (TI
    /// data sheet, section 1). A period of 0 reloads at every step (a guess: neither source says
    /// what the counter does with it; the output is constant then, see [`Psg::levels`], but tone 2
    /// still clocks the noise at rate 3).
    fn count_tone(&mut self, channel: usize, steps: u64) -> u64 {
        let first = self.steps_to_reload(channel);
        if steps < first {
            // `steps` is less than the counter, which stays 1 or more.
            self.count[channel] -= steps as u16;
            return 0;
        }
        let period = self.tone[channel];
        let every = u64::from(period.max(1));
        let after = steps - first;
        let reloads = 1 + after / every;
        self.count[channel] = if every == 1 { period } else { period - (after % every) as u16 };
        if reloads & 1 != 0 {
            self.flip ^= 1 << channel;
        }
        reloads
    }

    /// Runs `steps` steps, in runs where the output does not change.
    pub(crate) fn run(&mut self, mut steps: u64) {
        while steps > 0 {
            // The longest run: to the end of the sample, the next edge of a tone that is heard or
            // that clocks the noise, and the next shift of the noise.
            let mut run = steps.min(u64::from(STEPS_PER_SAMPLE - self.part));
            let follows = self.noise_follows_tone_2();
            for channel in 0..3 {
                if self.tone[channel] > 1 || (channel == 2 && follows) {
                    run = run.min(self.steps_to_reload(channel));
                }
            }
            let period = fixed_rate_period(self.noise & 3);
            if !follows {
                run = run.min(period - self.step % period);
            }
            // At most the steps of one sample, so it fits in a byte.
            self.add(run as u8, self.levels());
            for channel in 0..3 {
                let reloads = self.count_tone(channel, run);
                // Tone 2 reloads at most once in the run when it clocks the noise, which shifts
                // when its flip-flop rises (SMS Power!'s page: "only once for every two times the
                // related counter reaches zero").
                if channel == 2 && follows && reloads > 0 && self.flip & 4 != 0 {
                    self.shift_noise();
                }
            }
            self.step += run;
            if !follows && self.step.is_multiple_of(period) {
                self.shift_noise();
            }
            steps -= run;
        }
    }

    /// One step at a time, the plain way: what [`Psg::run`] has to give.
    #[cfg(test)]
    pub(crate) fn run_one_by_one(&mut self, steps: u64) {
        for _ in 0..steps {
            self.add(1, self.levels());
            let follows = self.noise_follows_tone_2();
            for channel in 0..3 {
                if self.count[channel] > 1 {
                    self.count[channel] -= 1;
                } else {
                    self.count[channel] = self.tone[channel];
                    self.flip ^= 1 << channel;
                    if channel == 2 && follows && self.flip & 4 != 0 {
                        self.shift_noise();
                    }
                }
            }
            self.step += 1;
            if !follows && self.step.is_multiple_of(fixed_rate_period(self.noise & 3)) {
                self.shift_noise();
            }
        }
    }

    /// [`Psg::catch_up`], one step at a time.
    #[cfg(test)]
    pub(crate) fn catch_up_one_by_one(&mut self, at: u64) {
        let target = at.div_ceil(STEP);
        if target > self.step {
            self.run_one_by_one(target - self.step);
        }
    }

    /// [`HALF`], for the tests.
    #[cfg(test)]
    pub(crate) fn half_level(volume: u8) -> i32 {
        HALF[usize::from(volume)]
    }
}
