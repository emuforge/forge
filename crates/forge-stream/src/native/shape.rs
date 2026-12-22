//! What a key frame says of the stream's pictures, for each codec: the size that is shown, and the
//! range of its luma.

use super::h264::{self, Bits, unescaped};
use crate::selkies::wire::Codec;

/// The pictures of a stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shape {
    /// The shown width, after the crop.
    pub width: u32,
    /// The shown height, after the crop.
    pub height: u32,
    /// Whether luma takes the whole byte, and not 16 to 235.
    pub full_range: bool,
    /// Whether it is 4:4:4, which none of the decoders here takes.
    pub full_color: bool,
}

impl Shape {
    /// What this key frame says; `None` where it has no header that can be read.
    pub fn find(codec: Codec, key: &[u8]) -> Option<Self> {
        let shape = match codec {
            Codec::H264 => h264::Sps::find(key).map(|sps| Self {
                width: sps.width,
                height: sps.height,
                full_range: sps.full_range,
                full_color: sps.full_color,
            }),
            Codec::H265 => h264::nals(key).find(|nal| hevc_kind(nal) == HEVC_SPS).and_then(hevc),
            Codec::Av1 => crate::codecs::av1_shape(key),
            Codec::Vp9 => vp9(key),
            Codec::Vp8 => None,
        }?;
        let sane = |side: u32| (1..=16384).contains(&side);
        (sane(shape.width) && sane(shape.height)).then_some(shape)
    }
}

/// An H.265 NAL unit's type: a video, a sequence and a picture parameter set.
#[cfg(any(target_vendor = "apple", target_os = "android"))]
pub(crate) const HEVC_VPS: u8 = 32;
pub(crate) const HEVC_SPS: u8 = 33;
#[cfg(any(target_vendor = "apple", target_os = "android"))]
pub(crate) const HEVC_PPS: u8 = 34;

/// An H.265 NAL unit's type. Those below 32 are parts of a picture.
pub(crate) fn hevc_kind(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b >> 1 & 0x3f)
}

/// From an H.265 sequence parameter set. The server codes 4:2:0 at the limited range, and the range
/// that the set's last part may say is not read.
fn hevc(nal: &[u8]) -> Option<Shape> {
    let bytes = unescaped(nal);
    let mut r = Bits { bytes: &bytes, at: 16 };
    r.bits(4)?;
    let layers = r.bits(3)?;
    r.bits(1 + 88 + 8)?;
    let mut said = 0;
    for _ in 0..layers {
        said += r.bits(1)? * 88 + r.bits(1)? * 8;
    }
    if layers > 0 {
        r.bits(2 * (8 - layers as usize))?;
    }
    r.bits(said as usize)?;
    r.ue()?;
    let chroma = r.ue()?;
    if chroma == 3 {
        r.bits(1)?;
    }
    let (width, height) = (r.ue()?, r.ue()?);
    let mut crop = [0; 4];
    if r.bits(1)? == 1 {
        for side in &mut crop {
            *side = r.ue()?;
        }
    }
    let across = if matches!(chroma, 1 | 2) { 2 } else { 1 };
    let down = if chroma == 1 { 2 } else { 1 };
    let size = |coded: u32, unit: u32, a: u32, b: u32| {
        coded.checked_sub(a.checked_add(b)?.checked_mul(unit)?)
    };
    Some(Shape {
        width: size(width, across, crop[0], crop[1])?,
        height: size(height, down, crop[2], crop[3])?,
        full_range: false,
        full_color: chroma == 3,
    })
}

/// From a VP9 key frame's header.
fn vp9(frame: &[u8]) -> Option<Shape> {
    let mut r = Bits { bytes: frame, at: 0 };
    if r.bits(2)? != 2 {
        return None;
    }
    let profile = r.bits(1)? | r.bits(1)? << 1;
    if profile == 3 {
        r.bits(1)?;
    }
    // Shown again, or no key frame.
    if r.bits(2)? != 0 {
        return None;
    }
    r.bits(2)?;
    if r.bits(24)? != 0x49_8342 {
        return None;
    }
    if profile >= 2 {
        r.bits(1)?;
    }
    /// `CS_RGB`.
    const RGB: u32 = 7;
    let (full_range, full_color) = if r.bits(3)? == RGB {
        r.bits(usize::from(profile % 2 == 1))?;
        (true, true)
    } else {
        let full = r.bits(1)? == 1;
        // The odd profiles say how chroma is sampled across and down: 0 and 0 is 4:4:4.
        (full, profile % 2 == 1 && r.bits(3)? >> 1 == 0)
    };
    Some(Shape { width: r.bits(16)? + 1, height: r.bits(16)? + 1, full_range, full_color })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::auto::sample;

    #[test]
    fn each_codecs_key_frame_says_its_size() {
        for codec in [Codec::H265, Codec::Av1, Codec::Vp9] {
            assert_eq!(
                Shape::find(codec, sample(codec)),
                Some(Shape { width: 320, height: 192, full_range: false, full_color: false }),
                "{}",
                codec.name()
            );
            assert_eq!(Shape::find(codec, &sample(codec)[..6]), None, "it ends early");
            assert_eq!(Shape::find(codec, &[]), None);
        }
    }

    /// An H.265 set for 1366x766, which is coded in whole blocks and cropped.
    #[test]
    fn an_h265_size_is_the_cropped_one() {
        // Main profile, level 4, one layer; 1368x768 with a crop of one chroma sample each.
        let mut bits: Vec<u32> = Vec::new();
        let mut put = |value: u32, count: u32| {
            bits.extend((0..count).rev().map(|b| value >> b & 1));
        };
        put(33 << 9 | 1, 16);
        put(0, 4 + 3);
        put(1, 1);
        put(1, 8);
        put(0x6000_0000, 32);
        put(0, 32);
        put(0, 16);
        put(120, 8);
        let mut ue = |value: u32| {
            let length = 32 - (value + 1).leading_zeros();
            put(value + 1, 2 * length - 1);
        };
        for value in [0, 1, 1368, 768] {
            ue(value);
        }
        put(1, 1);
        for value in [0u32, 1, 0, 1] {
            let length = 32 - (value + 1).leading_zeros();
            put(value + 1, 2 * length - 1);
        }
        let bytes: Vec<u8> = bits
            .chunks(8)
            .map(|c| (0..8).fold(0, |b, i| b << 1 | c.get(i).copied().unwrap_or(0) as u8))
            .collect();
        assert_eq!(
            hevc(&bytes),
            Some(Shape { width: 1366, height: 766, full_range: false, full_color: false })
        );
    }
}
