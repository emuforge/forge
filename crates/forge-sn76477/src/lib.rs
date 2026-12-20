//! Texas Instruments' SN76477 complex sound generator, from TI's data sheet (cited as "the data
//! sheet").
//!
//! The chip has no registers: resistors and capacitors at its pins set it ([`Parts`]), and logic
//! inputs switch it ([`Pins`]). [`Sn76477::step`] gives the output voltage for each sample at the
//! rate that the machine chose.
//!
//! ```
//! use forge_sn76477::{Envelope, Mixer, Parts, Pins, Sn76477};
//!
//! // The warble of a flying saucer.
//! let parts = Parts {
//!     slf: (120e3, 1e-6),
//!     vco: (8.2e3, 0.1e-6),
//!     attack: 100e3,
//!     amplitude: 56e3,
//!     feedback: 10e3,
//!     ..Parts::default()
//! };
//! let mut chip = Sn76477::new(parts, 48_000.0);
//! let pins = Pins { inhibit: false, mixer: Mixer::Vco, envelope: Envelope::Mixer, ..Pins::default() };
//! let loud = (0..4_800).map(|_| (chip.step(&pins) - 2.5).abs()).fold(0.0, f64::max);
//! assert!(loud > 0.1);
//! ```
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// The level that the output rests at.
pub const REST: f64 = 2.5;
/// The lowest and the highest voltage of the two oscillators' ramps.
const LOW: f64 = 0.33;
const HIGH: f64 = 2.37;
/// The highest voltage of the envelope's capacitor.
const FULL: f64 = 4.44;
/// The output's swing to either side for feedback and amplitude resistors of the same value (the
/// data sheet's 3.4 V).
const SWING: f64 = 3.4;
/// The lowest turning point of the VCO's ramp, as a share of the highest. The data sheet gives a
/// range of ten to one at best; with a grounded control pin recordings show about five to one.
const NARROW: f64 = 0.2;

/// The resistors (in ohms) and capacitors (in farads) around the chip; 0 for an open pin.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Parts {
    /// Super-low-frequency oscillator: pins 20 and 21.
    pub slf: (f64, f64),
    /// Voltage-controlled oscillator: pins 18 and 17.
    pub vco: (f64, f64),
    /// The noise clock's resistor: pin 4.
    pub noise_clock: f64,
    /// The noise filter: pins 5 and 6.
    pub noise_filter: (f64, f64),
    /// The one-shot: pins 24 and 23.
    pub one_shot: (f64, f64),
    /// The envelope's capacitor: pin 8. Without one it follows at once.
    pub envelope: f64,
    /// The attack's resistor: pin 10.
    pub attack: f64,
    /// The decay's resistor: pin 7.
    pub decay: f64,
    /// The amplitude resistor: pin 11.
    pub amplitude: f64,
    /// The feedback resistor: pin 12.
    pub feedback: f64,
}

/// What the mixer lets through: pins 25 to 27.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mixer {
    /// The voltage-controlled oscillator.
    #[default]
    Vco,
    /// The super-low-frequency oscillator.
    Slf,
    /// Noise.
    Noise,
    /// VCO and noise.
    VcoNoise,
    /// SLF and noise.
    SlfNoise,
    /// All three.
    All,
    /// SLF and VCO.
    SlfVco,
    /// Nothing.
    Inhibit,
}

impl Mixer {
    /// The choice for the levels of the mixer's pins A, B and C.
    #[must_use]
    pub const fn select(a: bool, b: bool, c: bool) -> Self {
        match (c, b, a) {
            (false, false, false) => Self::Vco,
            (false, false, true) => Self::Slf,
            (false, true, false) => Self::Noise,
            (false, true, true) => Self::VcoNoise,
            (true, false, false) => Self::SlfNoise,
            (true, false, true) => Self::All,
            (true, true, false) => Self::SlfVco,
            (true, true, true) => Self::Inhibit,
        }
    }
}

/// What opens the envelope: pins 1 and 28.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Envelope {
    /// The voltage-controlled oscillator.
    Vco,
    /// Nothing: the mixer is heard as it is.
    #[default]
    Mixer,
    /// The one-shot.
    OneShot,
    /// Every other cycle of the VCO.
    Alternate,
}

impl Envelope {
    /// The choice for the levels of envelope select 1 and 2.
    #[must_use]
    pub const fn select(one: bool, two: bool) -> Self {
        match (one, two) {
            (false, false) => Self::Vco,
            (false, true) => Self::Mixer,
            (true, false) => Self::OneShot,
            (true, true) => Self::Alternate,
        }
    }
}

/// The logic inputs and the two control voltages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pins {
    /// Pin 9: silent while high. Its fall starts the one-shot.
    pub inhibit: bool,
    /// The mixer's inputs.
    pub mixer: Mixer,
    /// The envelope's inputs.
    pub envelope: Envelope,
    /// Pin 22: the SLF's ramp controls the VCO; else the voltage at pin 16 does.
    pub vco_by_slf: bool,
    /// The voltage at pin 16.
    pub vco_voltage: f64,
    /// The voltage at pin 19, which sets the VCO's duty cycle (5 V or more: half).
    pub pitch_voltage: f64,
    /// The one-shot never ends (its capacitor's pin is held low).
    pub hold: bool,
}

impl Default for Pins {
    fn default() -> Self {
        Self {
            inhibit: true,
            mixer: Mixer::Vco,
            envelope: Envelope::Mixer,
            vco_by_slf: true,
            vco_voltage: 0.0,
            pitch_voltage: 5.0,
            hold: false,
        }
    }
}

/// The chip.
#[derive(Clone, Debug, PartialEq)]
pub struct Sn76477 {
    /// What is around it.
    pub parts: Parts,
    step: f64,
    slf: f64,
    slf_up: bool,
    vco: f64,
    vco_up: bool,
    alternate: bool,
    noise_phase: f64,
    noise: u32,
    noise_cap: f64,
    noise_high: bool,
    /// Seconds that the one-shot still lasts.
    left: f64,
    inhibited: bool,
    level: f64,
}

impl Sn76477 {
    /// A chip with `parts` around it, for `rate` samples a second.
    #[must_use]
    pub fn new(parts: Parts, rate: f64) -> Self {
        Self {
            parts,
            step: 1.0 / rate,
            slf: LOW,
            slf_up: true,
            vco: LOW,
            vco_up: true,
            alternate: false,
            noise_phase: 0.0,
            noise: 0,
            noise_cap: 0.0,
            noise_high: false,
            left: 0.0,
            inhibited: true,
            level: 0.0,
        }
    }

    /// A triangle's next voltage, `slope` volts a second between [`LOW`] and `top`; true in the
    /// last place when a cycle begins.
    fn triangle(v: f64, up: bool, slope: f64, top: f64, step: f64) -> (f64, bool, bool) {
        let mut v = v + if up { slope } else { -slope } * step;
        let (mut up, mut begins) = (up, false);
        // At most a few turns, however fast it is.
        for _ in 0..16 {
            if up && v > top {
                (v, up) = (2.0 * top - v, false);
            } else if !up && v < LOW {
                (v, up, begins) = (2.0 * LOW - v, true, true);
            } else {
                return (v, up, begins);
            }
        }
        (LOW, true, true)
    }

    /// The output's voltage for the next sample.
    pub fn step(&mut self, pins: &Pins) -> f64 {
        let q = self.parts;
        let dt = self.step;
        // f = 0.64 / (R C), over a ramp up and one down.
        let slope = |(r, c): (f64, f64)| {
            if r > 0.0 && c > 0.0 { 2.0 * (HIGH - LOW) * 0.64 / (r * c) } else { 0.0 }
        };
        (self.slf, self.slf_up, _) = Self::triangle(self.slf, self.slf_up, slope(q.slf), HIGH, dt);

        // The VCO's ramp turns at the control voltage.
        let control = if pins.vco_by_slf { self.slf } else { pins.vco_voltage };
        let top = control.clamp(LOW + (HIGH - LOW) * NARROW, HIGH);
        let begins;
        (self.vco, self.vco_up, begins) =
            Self::triangle(self.vco, self.vco_up, slope(q.vco), top, dt);
        self.alternate ^= begins;
        let vco_high = if pins.pitch_voltage >= 5.0 {
            self.vco_up
        } else {
            // The duty cycle is half the control voltage over the pitch voltage.
            let duty = (0.5 * control / pins.pitch_voltage.max(0.1)).clamp(0.02, 0.98);
            let place = (self.vco - LOW) / (top - LOW) / 2.0;
            (if self.vco_up { place } else { 1.0 - place }) < duty
        };

        // 10 kHz at 43k is the data sheet's nominal clock; recordings are brighter. A register of 31 stages whose taps the data sheet does not give.
        if q.noise_clock > 0.0 {
            self.noise_phase += 14_000.0 * 43_000.0 / q.noise_clock * dt;
            while self.noise_phase >= 1.0 {
                self.noise_phase -= 1.0;
                let bit = !(self.noise >> 28 ^ self.noise) & 1;
                self.noise = self.noise >> 1 | bit << 30;
            }
        }
        let (r, c) = q.noise_filter;
        let raw = if self.noise & 1 != 0 { 5.0 } else { 0.0 };
        // A filter whose corner is at 1.28 / (R C), and a comparator with hysteresis.
        let share = if r > 0.0 && c > 0.0 {
            1.0 - (-dt * std::f64::consts::TAU * 1.28 / (r * c)).exp()
        } else {
            1.0
        };
        self.noise_cap += (raw - self.noise_cap) * share;
        if self.noise_cap > 3.0 {
            self.noise_high = true;
        } else if self.noise_cap < 2.0 {
            self.noise_high = false;
        }

        // The one-shot lasts 0.8 R C from the fall of the inhibit input.
        if self.inhibited && !pins.inhibit {
            self.left = 0.8 * q.one_shot.0 * q.one_shot.1;
        }
        self.inhibited = pins.inhibit;
        let shooting = self.left > 0.0 || pins.hold;
        self.left = (self.left - dt).max(0.0);

        let open = !pins.inhibit
            && match pins.envelope {
                Envelope::Vco => vco_high,
                Envelope::Mixer => true,
                Envelope::OneShot => shooting,
                Envelope::Alternate => vco_high && self.alternate,
            };
        self.level = if q.envelope > 0.0 {
            // A current through the resistor fills or empties the capacitor.
            let r = if open { q.attack } else { q.decay };
            let by = if r > 0.0 { FULL * dt / (r * q.envelope) } else { 0.0 };
            (self.level + if open { by } else { -by }).clamp(0.0, FULL)
        } else if open {
            FULL
        } else {
            0.0
        };

        let slf_high = self.slf_up;
        let sound = match pins.mixer {
            Mixer::Vco => vco_high,
            Mixer::Slf => slf_high,
            Mixer::Noise => self.noise_high,
            Mixer::VcoNoise => vco_high && self.noise_high,
            Mixer::SlfNoise => slf_high && self.noise_high,
            Mixer::All => slf_high && vco_high && self.noise_high,
            Mixer::SlfVco => slf_high && vco_high,
            Mixer::Inhibit => false,
        };
        if pins.inhibit || q.amplitude == 0.0 || self.level == 0.0 {
            return REST;
        }
        let swing = SWING * q.feedback / q.amplitude * self.level / FULL;
        let v = if sound { swing } else { -swing };
        (REST + v).clamp(0.7, 3.9)
    }
}

impl Stateful for Sn76477 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"S477", 1, |io, _| {
            self.parts.amplitude.state(io);
            self.slf.state(io);
            self.slf_up.state(io);
            self.vco.state(io);
            self.vco_up.state(io);
            self.alternate.state(io);
            self.noise_phase.state(io);
            self.noise.state(io);
            self.noise_cap.state(io);
            self.noise_high.state(io);
            self.left.state(io);
            self.inhibited.state(io);
            self.level.state(io);
            if io.loading() && !(self.noise_phase.is_finite() && self.vco.is_finite()) {
                io.fail("the SN76477's ramps");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    fn edges(chip: &mut Sn76477, pins: &Pins, samples: usize) -> usize {
        let mut last = chip.step(pins) > REST;
        (0..samples)
            .filter(|_| {
                let now = chip.step(pins) > REST;
                std::mem::replace(&mut last, now) != now
            })
            .count()
    }

    fn vco() -> (Sn76477, Pins) {
        let parts = Parts {
            vco: (10e3, 0.1e-6),
            attack: 1e3,
            amplitude: 47e3,
            feedback: 47e3,
            ..Parts::default()
        };
        let pins = Pins { inhibit: false, vco_by_slf: false, vco_voltage: 5.0, ..Pins::default() };
        (Sn76477::new(parts, RATE), pins)
    }

    #[test]
    fn the_vco_is_lowest_at_0_64_over_rc_and_five_times_as_high_at_most() {
        let (mut chip, mut pins) = vco();
        let low = edges(&mut chip, &pins, 48_000) / 2;
        assert!((638..=642).contains(&low), "{low}");
        pins.vco_voltage = 0.0;
        let high = edges(&mut chip, &pins, 48_000) / 2;
        assert!((3_150..=3_250).contains(&high), "{high}");
    }

    #[test]
    fn the_one_shot_opens_the_envelope_for_0_8_rc() {
        let (mut chip, mut pins) = vco();
        chip.parts.one_shot = (100e3, 1e-6);
        pins.envelope = Envelope::OneShot;
        let n = (0..48_000).take_while(|_| chip.step(&pins) != REST).count();
        assert!((3_838..=3_842).contains(&n), "{n}");
        assert_eq!(chip.step(&pins), REST);
        pins.inhibit = true;
        chip.step(&pins);
        pins.inhibit = false;
        assert_ne!(chip.step(&pins), REST);
    }

    #[test]
    fn the_envelope_falls_through_the_decay_resistor() {
        let (mut chip, mut pins) = vco();
        (chip.parts.envelope, chip.parts.decay) = (1e-6, 100e3);
        for _ in 0..480 {
            chip.step(&pins);
        }
        assert_eq!(chip.level, FULL);
        // The one-shot without a capacitor is over, and the envelope falls.
        pins.envelope = Envelope::OneShot;
        let n = (0..48_000).take_while(|_| chip.step(&pins) != REST).count();
        assert!((4_790..=4_810).contains(&n), "{n}");
        pins.inhibit = true;
        assert_eq!(chip.step(&pins), REST);
    }

    #[test]
    fn the_mixers_pins_choose_as_the_data_sheets_table_says() {
        assert_eq!(Mixer::select(false, true, false), Mixer::Noise);
        assert_eq!(Mixer::select(true, false, false), Mixer::Slf);
        assert_eq!(Mixer::select(false, false, true), Mixer::SlfNoise);
        assert_eq!(Envelope::select(true, false), Envelope::OneShot);
    }

    #[test]
    fn a_saved_chip_goes_on_the_same() {
        let (mut a, pins) = vco();
        a.parts.noise_clock = 47e3;
        edges(&mut a, &pins, 1_000);
        let mut io = StateIo::save();
        a.state(&mut io);
        let mut b = Sn76477::new(a.parts, RATE);
        let mut io = StateIo::load(io.into_bytes());
        b.state(&mut io);
        assert_eq!(io.failed(), None);
        assert_eq!(a, b);
    }
}
