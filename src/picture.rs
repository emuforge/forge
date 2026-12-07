//! Comparing pictures, and the proof that input reaches a title.

use serde::{Deserialize, Serialize};

/// A spread below this is a blank picture (one colour, or nearly).
const BLANK: f64 = 3.0;

/// A small grey copy of a picture: close pictures have close prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Print {
    width: u32,
    cells: Vec<u8>,
}

impl Print {
    /// The print of an RGBA picture, one cell a pixel: scale the picture
    /// down first (32x24 is enough). `None` if the sizes do not agree.
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let pixels = (width as usize).checked_mul(height as usize)?;
        if pixels == 0 || rgba.len() != pixels.checked_mul(4)? {
            return None;
        }
        let grey = |p: &[u8; 4]| ((u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])) / 3) as u8;
        Some(Self { width, cells: rgba.as_chunks::<4>().0.iter().map(grey).collect() })
    }

    /// How far apart two prints are: the mean difference of their cells, 0
    /// to 255. Prints of different shapes are as far apart as can be.
    #[must_use]
    pub fn distance(&self, other: &Self) -> f64 {
        if self.width != other.width || self.cells.len() != other.cells.len() {
            return 255.0;
        }
        let sum: u64 =
            self.cells.iter().zip(&other.cells).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        sum as f64 / self.cells.len() as f64
    }

    /// Whether the picture is blank.
    #[must_use]
    pub fn is_blank(&self) -> bool {
        let n = self.cells.len() as f64;
        let mean = self.cells.iter().map(|&c| f64::from(c)).sum::<f64>() / n;
        let variance = self.cells.iter().map(|&c| (f64::from(c) - mean).powi(2)).sum::<f64>() / n;
        variance.sqrt() < BLANK
    }
}

/// A screen to recognise: the cells that keep still in it. What moves (a
/// video behind a menu, a blinking prompt) is left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screen {
    width: u32,
    /// Each cell's grey, or nothing for one that moves.
    cells: Vec<Option<u8>>,
}

impl Screen {
    /// A cell that changes by more than this between samples moves.
    const STEADY: u8 = 10;
    /// A cell this close to the screen's is the same.
    const NEAR: u8 = 20;
    /// The share of the steady cells that have to be the same.
    const SAME: f64 = 0.9;
    /// The share of cells that have to be steady to know a screen by.
    const ENOUGH: f64 = 0.15;

    /// Learns a screen from pictures taken over a few seconds of it.
    ///
    /// # Errors
    /// Too little of it keeps still, or what does is one colour, which a
    /// black or white picture would match too.
    pub fn learn(samples: &[Print]) -> Result<Self, String> {
        let (first, rest) = samples.split_first().ok_or("no pictures")?;
        let same_shape = |p: &Print| p.width == first.width && p.cells.len() == first.cells.len();
        if rest.len() < 2 || !rest.iter().all(same_shape) {
            return Err("at least three pictures of one shape are needed".into());
        }
        let cells = (0..first.cells.len()).map(|i| {
            let all = samples.iter().map(|p| p.cells[i]);
            let (low, high) = all.fold((u8::MAX, 0), |(l, h), c| (l.min(c), h.max(c)));
            (high - low <= Self::STEADY).then_some(low + (high - low) / 2)
        });
        let screen = Self { width: first.width, cells: cells.collect() };
        screen.check().map(|()| screen)
    }

    /// Whether `print` shows this screen.
    #[must_use]
    pub fn shows(&self, print: &Print) -> bool {
        if self.width != print.width || self.cells.len() != print.cells.len() {
            return false;
        }
        let steady =
            self.cells.iter().zip(&print.cells).filter_map(|(s, p)| Some((*s)?.abs_diff(*p)));
        let (mut same, mut all) = (0_u32, 0_u32);
        for difference in steady {
            all += 1;
            same += u32::from(difference <= Self::NEAR);
        }
        all > 0 && f64::from(same) >= Self::SAME * f64::from(all)
    }

    /// Checks that the screen can be told from others by what it has.
    ///
    /// # Errors
    /// Why not.
    pub fn check(&self) -> Result<(), String> {
        let whole = self.width > 0 && self.cells.len().is_multiple_of(self.width as usize);
        if !whole || self.cells.is_empty() || self.cells.len() > 4096 {
            return Err("not a small picture".into());
        }
        let steady: Vec<u8> = self.cells.iter().copied().flatten().collect();
        if (steady.len() as f64) < Self::ENOUGH * self.cells.len() as f64 {
            return Err("too little of the screen keeps still to know it by".into());
        }
        if (Print { width: 1, cells: steady }).is_blank() {
            return Err("what keeps still is one colour, as in a blank picture".into());
        }
        Ok(())
    }
}

/// What comparing runs of one savestate under different input showed.
///
/// It says whether input changes what the title shows. A menu answers input
/// too, so it does not say that the title is in its game.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    /// The largest distance between two runs with the same input.
    pub noise: f64,
    /// The smallest distance between runs with each of two inputs: left and right, or two
    /// others where the title does nothing with those.
    pub left_right: f64,
    /// The smallest distance between a run without input and one with.
    pub idle_input: f64,
}

impl Control {
    /// Noise below this counts as this much, so that two runs that agree
    /// exactly do not make any difference a proof.
    const FLOOR: f64 = 0.5;

    /// Compares the pictures after the same time from the same savestate:
    /// with no input, held left and held right. `None` with fewer than two
    /// runs of each, which say nothing about the noise.
    #[must_use]
    pub fn measure(idle: &[Print], left: &[Print], right: &[Print]) -> Option<Self> {
        if [idle, left, right].iter().any(|runs| runs.len() < 2) {
            return None;
        }
        let within = |runs: &[Print]| {
            let pairs = runs.iter().enumerate();
            pairs.flat_map(|(i, a)| runs[i + 1..].iter().map(|b| a.distance(b))).fold(0.0, f64::max)
        };
        let between = |a: &[Print], b: &[Print]| {
            a.iter().flat_map(|x| b.iter().map(|y| x.distance(y))).fold(f64::MAX, f64::min)
        };
        Some(Self {
            noise: within(idle).max(within(left)).max(within(right)),
            left_right: between(left, right),
            idle_input: between(idle, left).min(between(idle, right)),
        })
    }

    /// Whether the differences between inputs stand clear of the noise.
    #[must_use]
    pub fn proven(&self) -> bool {
        let noise = self.noise.max(Self::FLOOR);
        self.left_right > 2.0 * noise && self.idle_input > 1.5 * noise
    }

    /// Whether the numbers can be what [`Control::measure`] returns.
    #[must_use]
    pub fn is_sane(&self) -> bool {
        [self.noise, self.left_right, self.idle_input].iter().all(|v| (0.0..=255.0).contains(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(value: u8) -> Print {
        Print::from_rgba(2, 2, &[value; 16]).unwrap()
    }

    #[test]
    fn input_that_changes_the_picture_beyond_the_noise_is_a_proof() {
        let c = Control::measure(
            &[flat(100), flat(101)],
            &[flat(80), flat(81)],
            &[flat(120), flat(121)],
        )
        .unwrap();
        assert!(c.proven() && c.is_sane(), "{c:?}");
    }

    #[test]
    fn a_scene_that_moves_by_itself_is_no_proof() {
        let runs = [flat(80), flat(120)];
        assert!(!Control::measure(&runs, &runs, &runs).unwrap().proven());
    }

    #[test]
    fn a_still_picture_is_no_proof_and_one_run_measures_nothing() {
        let still = [flat(9), flat(9)];
        assert!(!Control::measure(&still, &still, &still).unwrap().proven());
        assert_eq!(Control::measure(&still[..1], &still, &still), None);
    }

    /// A 4x4 picture whose cells are `value` and the cell's number times
    /// `step`.
    fn ramp(value: u8, step: u8) -> Print {
        Print { width: 4, cells: (0..16).map(|i| value + i * step).collect() }
    }

    #[test]
    fn a_screen_is_known_by_what_keeps_still_in_it() {
        let moving = |v| {
            let mut print = ramp(10, 10);
            print.cells[..8].fill(v);
            print
        };
        let screen = Screen::learn(&[moving(0), moving(100), moving(200)]).unwrap();
        assert!(screen.shows(&moving(55)));
        assert!(!screen.shows(&ramp(60, 10)) && !screen.shows(&ramp(0, 0)));
        let text = serde_json::to_string(&screen).unwrap();
        assert_eq!(serde_json::from_str::<Screen>(&text).unwrap(), screen);
    }

    #[test]
    fn a_blank_screen_or_one_that_all_moves_cannot_be_learned() {
        assert!(Screen::learn(&[ramp(5, 0), ramp(5, 0), ramp(5, 0)]).is_err());
        assert!(Screen::learn(&[ramp(0, 1), ramp(90, 1), ramp(180, 1)]).is_err());
        assert!(Screen::learn(&[ramp(0, 10), ramp(0, 10)]).is_err());
    }

    #[test]
    fn prints_of_different_shapes_are_far_apart_and_one_colour_is_blank() {
        let wide = Print::from_rgba(4, 1, &[0; 16]).unwrap();
        assert!(wide.distance(&flat(0)) > 254.0);
        assert!(flat(200).is_blank());
        assert_eq!(Print::from_rgba(2, 2, &[0; 15]), None);
    }
}
