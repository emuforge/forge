//! What the decoders here read of an H.264 stream themselves: its NAL units, and of its sequence
//! parameter set (SPS) the picture's size and range.

/// A NAL unit's type: a sequence parameter set.
pub(crate) const SPS: u8 = 7;
/// A NAL unit's type: a picture parameter set.
#[cfg(any(target_vendor = "apple", target_os = "android"))]
pub(crate) const PPS: u8 = 8;

/// A NAL unit's type.
pub(crate) fn kind(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1f)
}

/// Whether it is a part of a picture (a slice).
pub(crate) fn is_slice(nal: &[u8]) -> bool {
    matches!(kind(nal), 1..=5)
}

/// The NAL units of an Annex B stream, without start codes and without the zeros that may fill the
/// space before the next one.
pub(crate) fn nals(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = after_start_code(data, 0);
    std::iter::from_fn(move || {
        while let Some(from) = at {
            let next = after_start_code(data, from);
            at = next;
            let mut nal = &data[from..next.map_or(data.len(), |n| n - 3)];
            while let [rest @ .., 0] = nal {
                nal = rest;
            }
            if !nal.is_empty() {
                return Some(nal);
            }
        }
        None
    })
}

/// Where the first NAL unit whose start code is at or after `from` starts.
fn after_start_code(data: &[u8], from: usize) -> Option<usize> {
    let mut at = from + 2;
    while at < data.len() {
        match data[at] {
            1 if data[at - 1] == 0 && data[at - 2] == 0 => return Some(at + 1),
            0 => at += 1,
            // No start code goes over a byte that is not zero.
            _ => at += 3,
        }
    }
    None
}

/// What a sequence parameter set says of the pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sps {
    /// The shown width, after the crop.
    pub width: u32,
    /// The shown height, after the crop.
    pub height: u32,
    /// Whether luma takes the whole byte, and not 16 to 235.
    pub full_range: bool,
    /// Whether it is 4:4:4.
    pub full_color: bool,
}

impl Sps {
    /// The one that a frame has ahead of its picture.
    pub fn find(data: &[u8]) -> Option<Self> {
        nals(data)
            .take_while(|nal| !is_slice(nal))
            .filter(|nal| kind(nal) == SPS)
            .last()
            .and_then(Self::parse)
    }

    /// Reads one; `None` where it ends early or says what no picture can have.
    pub fn parse(nal: &[u8]) -> Option<Self> {
        let bytes = unescaped(nal);
        let mut r = Bits { bytes: &bytes, at: 8 };
        let profile = r.bits(8)?;
        r.bits(16)?;
        r.ue()?;
        let mut chroma = 1;
        if matches!(
            profile,
            100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
        ) {
            chroma = r.ue()?;
            if chroma == 3 {
                r.bits(1)?;
            }
            r.ue()?;
            r.ue()?;
            r.bits(1)?;
            if r.bits(1)? == 1 {
                for list in 0..if chroma == 3 { 12 } else { 8 } {
                    if r.bits(1)? == 1 {
                        r.skip_scaling_list(if list < 6 { 16 } else { 64 })?;
                    }
                }
            }
        }
        r.ue()?;
        match r.ue()? {
            0 => {
                r.ue()?;
            }
            1 => {
                r.bits(1)?;
                r.ue()?;
                r.ue()?;
                for _ in 0..r.ue()?.min(255) {
                    r.ue()?;
                }
            }
            _ => {}
        }
        r.ue()?;
        r.bits(1)?;
        let columns = r.ue()?.checked_add(1)?;
        let rows = r.ue()?.checked_add(1)?;
        let frames_only = r.bits(1)?;
        if frames_only == 0 {
            r.bits(1)?;
        }
        r.bits(1)?;
        let mut crop = [0; 4];
        if r.bits(1)? == 1 {
            for side in &mut crop {
                *side = r.ue()?;
            }
        }
        // A crop counts in the dots of a chroma sample, and in lines of both fields.
        let across = if matches!(chroma, 1 | 2) { 2 } else { 1 };
        let down = if chroma == 1 { 2 } else { 1 } * (2 - frames_only);
        let size = |blocks: u32, unit: u32, a: u32, b: u32| {
            blocks.checked_mul(16)?.checked_sub(a.checked_add(b)?.checked_mul(unit)?)
        };
        let width = size(columns, across, crop[0], crop[1])?;
        let height = size(rows.checked_mul(2 - frames_only)?, down, crop[2], crop[3])?;
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return None;
        }
        let full_range = r.full_range().unwrap_or(false);
        Some(Self { width, height, full_range, full_color: chroma == 3 })
    }
}

/// A NAL unit's bytes without the ones that keep a start code out of it.
pub(super) fn unescaped(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &byte in nal {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// Reads bits, the highest first.
pub(super) struct Bits<'a> {
    pub bytes: &'a [u8],
    pub at: usize,
}

impl Bits<'_> {
    pub fn bits(&mut self, count: usize) -> Option<u32> {
        let mut out = 0;
        for _ in 0..count {
            let byte = *self.bytes.get(self.at / 8)?;
            out = out << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(out)
    }

    /// An unsigned number in Exp-Golomb code.
    pub fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bits(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.bits(zeros)?)
    }

    fn skip_scaling_list(&mut self, size: usize) -> Option<()> {
        let (mut last, mut next) = (8i64, 8i64);
        for _ in 0..size {
            if next != 0 {
                let code = i64::from(self.ue()?);
                let delta = if code % 2 == 1 { (code + 1) / 2 } else { -(code / 2) };
                next = (last + delta).rem_euclid(256);
            }
            if next != 0 {
                last = next;
            }
        }
        Some(())
    }

    /// `video_full_range_flag`, from where the VUI may start; `None` where the stream does not say.
    fn full_range(&mut self) -> Option<bool> {
        if self.bits(1)? == 0 {
            return None;
        }
        if self.bits(1)? == 1 && self.bits(8)? == 255 {
            self.bits(32)?;
        }
        if self.bits(1)? == 1 {
            self.bits(1)?;
        }
        if self.bits(1)? == 0 {
            return None;
        }
        self.bits(3)?;
        Some(self.bits(1)? == 1)
    }
}

/// The id that a picture parameter set has, which slices name it by.
#[cfg(any(target_vendor = "apple", test))]
pub(crate) fn pps_id(nal: &[u8]) -> Option<u32> {
    Bits { bytes: &unescaped(&nal[..nal.len().min(16)]), at: 8 }.ue()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nal_units_come_apart_at_either_start_code() {
        let data =
            [0, 0, 0, 1, 0x67, 1, 0, 0, 3, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 0, 1, 0x65, 0, 1, 0, 0, 1];
        let units: Vec<&[u8]> = nals(&data).collect();
        assert_eq!(units, [&[0x67, 1, 0, 0, 3, 1][..], &[0x68, 2], &[0x65, 0, 1]]);
        assert_eq!(nals(&[]).count(), 0);
        assert_eq!(nals(&[0, 0, 1]).count(), 0);
        assert_eq!(nals(&[1, 2, 3, 4]).count(), 0);
    }

    /// Sets that x264 wrote.
    #[test]
    fn a_parameter_set_gives_the_shown_size_and_range() {
        let hex = |text: &str| -> Vec<u8> {
            (0..text.len() / 2)
                .map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
                .collect()
        };
        for (text, width, height, full_range) in SETS {
            assert_eq!(
                Sps::parse(&hex(text)),
                Some(Sps {
                    width: *width,
                    height: *height,
                    full_range: *full_range,
                    full_color: false
                })
            );
        }
        assert_eq!(Sps::parse(&hex(&SETS[0].0[..8])), None, "it ends early");
        assert_eq!(Sps::parse(&[]), None);
    }

    #[test]
    fn a_picture_set_has_its_id() {
        assert_eq!(pps_id(&[0x68, 0b1000_0000]), Some(0));
        assert_eq!(pps_id(&[0x68, 0b0110_0000]), Some(2));
    }

    const SETS: &[(&str, u32, u32, bool)] = &[
        ("6764002aacb403c0113f2e02d4080805000003000100000300788f1832a0", 1920, 1080, false),
        ("6764002aacb402b030f35602d4080805000003000100000300788f1832a0", 1366, 766, false),
        ("6764001facb405017fcb80b702020140000003004000001e23c60ca8", 640, 360, true),
        ("6742c01fda0280bfe5c05a810100a0000003002000000f11e30654", 640, 360, false),
    ];
}
