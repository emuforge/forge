//! Compares what two runs wrote down.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::Res;

/// How two logs of memory differ.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Memory {
    /// How many frames were compared.
    pub frames: usize,
    /// The first frame that differs.
    pub first: Option<usize>,
    /// How many differ. A few that end can be where a frame's end falls. Many cannot.
    pub differing: usize,
    /// Whether the last 60 frames are the same.
    pub same_at_end: bool,
    /// How many different memories the base had. With few, the game may not have run.
    pub distinct: usize,
}

/// Compares two logs of memory. The first is the base's.
pub fn memory(base: &[u8], port: &[u8]) -> Res<Memory> {
    let (a, b) = (base.as_chunks::<8>().0, port.as_chunks::<8>().0);
    if a.len() != b.len() || a.is_empty() {
        return Err(format!("the base ran {} frames, and the port {}", a.len(), b.len()).into());
    }
    let last = a.len().saturating_sub(60);
    let distinct: std::collections::HashSet<_> = a.iter().collect();
    Ok(Memory {
        frames: a.len(),
        first: a.iter().zip(b).position(|(x, y)| x != y),
        differing: a.iter().zip(b).filter(|(x, y)| x != y).count(),
        same_at_end: a[last..] == b[last..],
        distinct: distinct.len(),
    })
}

/// How two sets of pictures agree.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Pictures {
    /// How many were compared.
    pub count: usize,
    /// How many agree in every dot.
    pub same: usize,
    /// The lowest share of dots that agree in one.
    pub lowest: f64,
}

/// Reads the next picture: its size, and its dots.
fn next_picture<'a>(data: &mut &'a [u8]) -> Option<([usize; 2], &'a [[u8; 2]])> {
    let (size, rest) = data.split_at_checked(4)?;
    let size = [[size[0], size[1]], [size[2], size[3]]].map(|b| usize::from(u16::from_le_bytes(b)));
    let (dots, rest) = rest.split_at_checked(size[0] * size[1] * 2)?;
    *data = rest;
    Some((size, dots.as_chunks().0))
}

/// Compares pictures whatever the palettes: each of the port's colours has to be always the same
/// one of the base's. The base can draw two of the console's colours alike.
pub fn pictures(mut base: &[u8], mut port: &[u8]) -> Res<Pictures> {
    let mut shares = Vec::new();
    while !base.is_empty() || !port.is_empty() {
        let (Some((size, a)), Some((other, b))) =
            (next_picture(&mut base), next_picture(&mut port))
        else {
            return Err("there are not as many whole pictures of both".into());
        };
        if size != other {
            return Err(format!("the pictures' sizes are {size:?} and {other:?}").into());
        }
        let mut pairs: HashMap<_, usize> = HashMap::new();
        for pair in b.iter().zip(a) {
            *pairs.entry(pair).or_default() += 1;
        }
        let mut best: HashMap<_, usize> = HashMap::new();
        for ((color, _), count) in pairs {
            let most = best.entry(color).or_default();
            *most = count.max(*most);
        }
        shares.push(best.values().sum::<usize>() as f64 / a.len().max(1) as f64);
    }
    Ok(Pictures {
        count: shares.len(),
        same: shares.iter().filter(|&&share| share == 1.0).count(),
        lowest: shares.iter().copied().fold(1.0, f64::min),
    })
}

/// How two recordings agree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sound {
    /// How many moments were compared.
    pub length: usize,
    /// 1 when one is the other, whatever the volume. Not a number when one is silent.
    pub correlation: f64,
    /// The share that differs by at most 1.
    pub same: f64,
    /// The first that does not.
    pub first: Option<usize>,
    /// How loud each is (its standard deviation).
    pub loudness: [f64; 2],
}

/// Compares the left channels of two recordings.
pub fn sound(base: &[u8], port: &[u8]) -> Sound {
    let left = |data: &[u8]| -> Vec<f64> {
        data.as_chunks::<4>().0.iter().map(|s| i16::from_le_bytes([s[0], s[1]]).into()).collect()
    };
    let (mut a, mut b) = (left(base), left(port));
    let length = a.len().min(b.len());
    a.truncate(length);
    b.truncate(length);
    let n = length.max(1) as f64;
    let close = |i: usize| (a[i] - b[i]).abs() <= 1.0;
    let same = (0..length).filter(|&i| close(i)).count() as f64 / n;
    let first = (0..length).find(|&i| !close(i));
    let mean = |v: &[f64]| v.iter().sum::<f64>() / n;
    let (ma, mb) = (mean(&a), mean(&b));
    let product = |x: &[f64], mx: f64, y: &[f64], my: f64| {
        x.iter().zip(y).map(|(x, y)| (x - mx) * (y - my)).sum::<f64>() / n
    };
    let (va, vb) = (product(&a, ma, &a, ma), product(&b, mb, &b, mb));
    let correlation = product(&a, ma, &b, mb) / (va * vb).sqrt();
    Sound { length, correlation, same, first, loudness: [va.sqrt(), vb.sqrt()] }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(frames: &[u64]) -> Vec<u8> {
        frames.iter().flat_map(|f| f.to_le_bytes()).collect()
    }

    #[test]
    fn a_difference_that_ends_is_told_from_one_that_stays() {
        let base: Vec<u64> = (0..100).collect();
        let (mut ends, mut stays) = (base.clone(), base.clone());
        ends[10] = 999;
        stays[10..].fill(999);
        let compare = |port: &[u64]| memory(&log(&base), &log(port)).unwrap();
        let (a, b) = (compare(&ends), compare(&stays));
        assert_eq!((a.first, a.differing, a.same_at_end), (Some(10), 1, true));
        assert_eq!((b.first, b.differing, b.same_at_end), (Some(10), 90, false));
        assert_eq!((compare(&base).first, a.distinct), (None, 100));
    }

    #[test]
    fn logs_that_are_empty_or_not_as_long_are_an_error() {
        assert!(memory(&[], &[]).is_err());
        assert!(memory(&log(&[1, 2]), &log(&[1])).is_err());
    }

    fn picture(size: [u16; 2], dots: &[u16]) -> Vec<u8> {
        size.iter().chain(dots).flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn pictures_agree_whatever_the_palette_but_not_when_a_dot_is_elsewhere() {
        let base = picture([2, 2], &[0, 1, 1, 0]);
        let other_palette = picture([2, 2], &[5, 3, 3, 5]);
        let more_colors = picture([2, 2], &[5, 3, 4, 5]);
        let moved = picture([2, 2], &[0, 1, 0, 1]);
        assert_eq!(pictures(&base, &other_palette).unwrap().same, 1);
        assert_eq!(pictures(&base, &more_colors).unwrap().same, 1);
        assert_eq!(pictures(&base, &moved).unwrap(), Pictures { count: 1, same: 0, lowest: 0.5 });
        assert!(pictures(&base, &picture([4, 1], &[0, 1, 1, 0])).is_err());
        assert!(pictures(&base, &base[..6]).is_err());
    }

    #[test]
    fn sound_that_is_the_same_but_quieter_correlates_and_is_not_the_same() {
        let wave = |scale: i32| -> Vec<u8> {
            let sample = |i: i32| ((i % 20 - 10) * scale) as i16;
            (0..400).flat_map(|i| [sample(i), 0]).flat_map(i16::to_le_bytes).collect()
        };
        let s = sound(&wave(100), &wave(100));
        assert!((s.correlation - 1.0).abs() < 1e-9 && s.same == 1.0 && s.first.is_none());
        let s = sound(&wave(100), &wave(50));
        assert!((s.correlation - 1.0).abs() < 1e-9 && s.same < 0.1 && s.first == Some(0));
        assert!(sound(&wave(100), &wave(0)).correlation.is_nan());
    }
}
