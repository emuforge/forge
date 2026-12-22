//! **The WebCodecs codec string of a stream**, read from its key frame where the codec declares it
//! (the H.264 and H.265 sequence parameter sets, the AV1 sequence header), and from the picture's
//! size where it does not (VP9's level). Ported from Selkies' web core (`wire-codecs.ts`, MPL-2.0,
//! by the Selkies project's authors), so that the page configures its decoder as Selkies' own does.

use crate::Codec;

/// The rate a level is chosen for where the stream does not say: the most the stream runs at.
const FPS: u64 = 60;

/// **The codec string a decoder is configured with**, from a key frame's payload and its coded
/// size. `None` for H.264 without a sequence parameter set.
#[must_use]
pub fn codec_string(codec: Codec, key: &[u8], width: u32, height: u32) -> Option<String> {
    match codec {
        Codec::H264 => avc(key),
        Codec::H265 => Some(hevc(key).unwrap_or_else(|| "hev1.1.6.L153.B0".to_owned())),
        Codec::Vp8 => Some("vp8".to_owned()),
        Codec::Vp9 => Some(format!(
            "vp09.0{}.{}.{:02}",
            vp9_profile(key),
            vp9_level(width, height),
            vp9_bit_depth(key)
        )),
        Codec::Av1 => {
            Some(av1(key).unwrap_or_else(|| format!("av01.0.{:02}M.08", av1_level(width, height))))
        }
    }
}

/// `avc1.PPCCLL` from the first H.264 sequence parameter set.
fn avc(bytes: &[u8]) -> Option<String> {
    crate::nal_units(bytes)
        .find(|nal| nal.len() >= 4 && nal[0] & 0x80 == 0 && nal[0] & 0x1f == 7)
        .map(|sps| format!("avc1.{:02X}{:02X}{:02X}", sps[1], sps[2], sps[3]))
}

/// `hev1.P.C.TL.CC` from the first H.265 sequence parameter set: the general profile, its
/// compatibility flags in reversed bit order as hexadecimal, the tier and level, and the
/// constraint bytes without their trailing zero bytes.
fn hevc(bytes: &[u8]) -> Option<String> {
    let nal = crate::nal_units(bytes).find(|nal| (nal[0] >> 1) & 0x3f == 33 && nal.len() >= 16)?;
    let mut r = Bits::rbsp(&nal[2..], 32);
    r.skip(4 + 3 + 1);
    let space = ["", "A", "B", "C"][r.u(2) as usize];
    let tier = if r.u(1) == 1 { 'H' } else { 'L' };
    let profile = r.u(5);
    let mut compat = 0u32;
    for bit in 0..32 {
        compat |= r.u(1) << bit;
    }
    let mut constraints: Vec<u32> = (0..6).map(|_| r.u(8)).collect();
    let level = r.u(8);
    while constraints.len() > 1 && constraints.last() == Some(&0) {
        constraints.pop();
    }
    let constraints: Vec<String> = constraints.iter().map(|b| format!("{b:X}")).collect();
    Some(format!("hev1.{space}{profile}.{compat:X}.{tier}{level}.{}", constraints.join(".")))
}

/// `av01.P.LLT.DD` from the sequence header of an AV1 temporal unit: the profile, the first
/// operating point's level and tier, and the bit depth of its color configuration.
fn av1(bytes: &[u8]) -> Option<String> {
    let Av1 { profile, level, tier, depth, .. } = av1_header(bytes)?;
    Some(format!("av01.{profile}.{level:02}{}.{depth:02}", if tier == 1 { 'H' } else { 'M' }))
}

/// The pictures that the sequence header of an AV1 temporal unit describes.
#[cfg(feature = "native")]
pub(crate) fn av1_shape(bytes: &[u8]) -> Option<crate::native::Shape> {
    let Av1 { profile, width, height, full_range, .. } = av1_header(bytes)?;
    Some(crate::native::Shape { width, height, full_range, full_color: profile == 1 })
}

/// What is read of an AV1 sequence header.
#[cfg_attr(not(feature = "native"), allow(dead_code, reason = "a page has no use for its shape"))]
struct Av1 {
    profile: u32,
    level: u32,
    tier: u32,
    depth: u32,
    width: u32,
    height: u32,
    full_range: bool,
}

/// The sequence header of an AV1 temporal unit.
fn av1_header(bytes: &[u8]) -> Option<Av1> {
    let mut pos = 0;
    while pos < bytes.len() {
        let header = bytes[pos];
        let obu_type = (header >> 3) & 0x0f;
        let mut i = pos + 1 + usize::from(header & 0x04 != 0);
        let mut size = bytes.len().checked_sub(i)?;
        if header & 0x02 != 0 {
            size = 0;
            let mut shift = 0;
            loop {
                if i >= bytes.len() || shift > 28 {
                    return None;
                }
                let b = bytes[i];
                i += 1;
                size += usize::from(b & 0x7f) << shift;
                if b & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
        }
        if obu_type == 1 {
            let end = (i + size).min(bytes.len());
            let mut bits = Bits::raw(bytes.get(i..end)?);
            let header = av1_sequence(&mut bits);
            // Past its end, zeros were read.
            return (bits.pos as usize <= (end - i) * 8).then_some(header);
        }
        pos = i + size;
    }
    None
}

fn av1_sequence(r: &mut Bits) -> Av1 {
    let profile = r.u(3);
    r.skip(1);
    let reduced = r.u(1) == 1;
    let (mut level, mut tier) = (0, 0);
    if reduced {
        level = r.u(5);
    } else {
        let mut decoder_model = false;
        let mut buffer_delay_bits = 0;
        if r.u(1) == 1 {
            r.skip(64);
            if r.u(1) == 1 {
                let mut leading = 0;
                while r.u(1) == 0 && leading < 32 {
                    leading += 1;
                }
                r.skip(leading);
            }
            decoder_model = r.u(1) == 1;
            if decoder_model {
                buffer_delay_bits = r.u(5) + 1;
                r.skip(32 + 5 + 5);
            }
        }
        let display_delay = r.u(1) == 1;
        let points = r.u(5) + 1;
        for point in 0..points {
            r.skip(12);
            let point_level = r.u(5);
            let point_tier = if point_level > 7 { r.u(1) } else { 0 };
            if point == 0 {
                (level, tier) = (point_level, point_tier);
            }
            if decoder_model && r.u(1) == 1 {
                r.skip(buffer_delay_bits * 2 + 1);
            }
            if display_delay && r.u(1) == 1 {
                r.skip(4);
            }
        }
    }
    let width_bits = r.u(4) + 1;
    let height_bits = r.u(4) + 1;
    let (width, height) = (r.u(width_bits) + 1, r.u(height_bits) + 1);
    if reduced {
        r.skip(3);
    } else {
        if r.u(1) == 1 {
            r.skip(4 + 3);
        }
        r.skip(3 + 4);
        let order_hint = r.u(1) == 1;
        if order_hint {
            r.skip(2);
        }
        let screen_content = if r.u(1) == 1 { 2 } else { r.u(1) };
        if screen_content > 0 && r.u(1) == 0 {
            r.skip(1);
        }
        if order_hint {
            r.skip(3);
        }
    }
    r.skip(3);
    let depth = if r.u(1) == 1 { if profile == 2 && r.u(1) == 1 { 12 } else { 10 } } else { 8 };
    let gray = profile != 1 && r.u(1) == 1;
    // The colors' primaries, transfer and matrix; these three are RGB's, at the whole range.
    let colors = if r.u(1) == 1 { [r.u(8), r.u(8), r.u(8)] } else { [2; 3] };
    let full_range = (!gray && colors == [1, 13, 0]) || r.u(1) == 1;
    Av1 { profile, level, tier, depth, width, height, full_range }
}

/// The VP9 profile a frame's uncompressed header declares.
fn vp9_profile(bytes: &[u8]) -> u32 {
    bytes.first().map_or(0, |&b| u32::from((b >> 5) & 1 | ((b >> 4) & 1) << 1))
}

/// The bit depth a VP9 key frame declares: 8 for profiles 0 and 1, 10 or 12 for 2 and 3.
fn vp9_bit_depth(bytes: &[u8]) -> u32 {
    let profile = vp9_profile(bytes);
    if profile < 2 || bytes.len() < 5 {
        return 8;
    }
    let mut r = Bits::rbsp(bytes, 8);
    r.skip(if profile == 3 { 5 } else { 4 });
    if r.u(2) != 0 {
        return 10;
    }
    r.skip(2 + 24);
    if r.u(1) == 1 { 12 } else { 10 }
}

/// The lowest VP9 level whose sample rate and picture size admit the stream.
fn vp9_level(width: u32, height: u32) -> &'static str {
    let size = u64::from(width) * u64::from(height);
    let rate = size * FPS;
    const LEVELS: [(&str, u64, u64); 14] = [
        ("10", 829_440, 36_864),
        ("11", 2_764_800, 73_728),
        ("20", 4_608_000, 122_880),
        ("21", 9_216_000, 245_760),
        ("30", 20_736_000, 552_960),
        ("31", 36_864_000, 983_040),
        ("40", 83_558_400, 2_228_224),
        ("41", 160_432_128, 2_228_224),
        ("50", 311_951_360, 8_912_896),
        ("51", 588_251_136, 8_912_896),
        ("52", 1_176_502_272, 8_912_896),
        ("60", 1_176_502_272, 35_651_584),
        ("61", 2_353_004_544, 35_651_584),
        ("62", 4_706_009_088, 35_651_584),
    ];
    LEVELS
        .iter()
        .find(|&&(_, max_rate, max_size)| rate <= max_rate && size <= max_size)
        .map_or("62", |l| l.0)
}

/// The lowest AV1 level (`seq_level_idx`) that admits the stream, where its header is unread.
fn av1_level(width: u32, height: u32) -> u32 {
    let (w, h) = (u64::from(width), u64::from(height));
    let size = w * h;
    let rate = size * FPS;
    const LEVELS: [(u32, u64, u64, u64, u64); 10] = [
        (8, 2_359_296, 6144, 3456, 70_778_880),
        (9, 2_359_296, 6144, 3456, 141_557_760),
        (12, 8_912_896, 8192, 4352, 267_386_880),
        (13, 8_912_896, 8192, 4352, 534_773_760),
        (14, 8_912_896, 8192, 4352, 1_069_547_520),
        (15, 8_912_896, 8192, 4352, 1_069_547_520),
        (16, 35_651_584, 16384, 8704, 1_069_547_520),
        (17, 35_651_584, 16384, 8704, 2_139_095_040),
        (18, 35_651_584, 16384, 8704, 4_278_190_080),
        (19, 35_651_584, 16384, 8704, 4_278_190_080),
    ];
    LEVELS
        .iter()
        .find(|&&(_, max_size, max_w, max_h, max_rate)| {
            size <= max_size && w <= max_w && h <= max_h && rate <= max_rate
        })
        .map_or(19, |l| l.0)
}

/// Bits read from the front, as zeros past the end; an RBSP drops its emulation prevention bytes.
struct Bits {
    data: Vec<u8>,
    pos: u32,
}

impl Bits {
    fn rbsp(bytes: &[u8], limit: usize) -> Self {
        let mut data = Vec::with_capacity(limit);
        let mut zeros = 0;
        for &b in bytes {
            if data.len() >= limit {
                break;
            }
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            data.push(b);
        }
        Self { data, pos: 0 }
    }

    fn raw(bytes: &[u8]) -> Self {
        Self { data: bytes.to_vec(), pos: 0 }
    }

    fn u(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let bit = self
                .data
                .get((self.pos >> 3) as usize)
                .map_or(0, |b| (b >> (7 - (self.pos & 7))) & 1);
            v = v << 1 | u32::from(bit);
            self.pos += 1;
        }
        v
    }

    fn skip(&mut self, n: u32) {
        self.pos += n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_h265_key_frame_names_its_profile_tier_and_level() {
        // The SPS of an Intel VA-API encoder: Main profile, High tier, level 4.1 (123).
        let key = [
            0, 0, 0, 1, 0x42, 0x01, 0x01, 0x21, 0x60, 0, 0, 0x03, 0, 0xb0, 0, 0, 0x03, 0, 0, 0x03,
            0, 0x7b, 0xa0, 0x02,
        ];
        assert_eq!(codec_string(Codec::H265, &key, 1280, 896).as_deref(), Some("hev1.1.6.H123.B0"));
        assert_eq!(
            codec_string(Codec::H265, &[0, 0, 1, 0x26, 1], 1280, 720).as_deref(),
            Some("hev1.1.6.L153.B0")
        );
    }

    #[test]
    fn vp9_takes_its_level_from_the_size_and_its_profile_from_the_frame() {
        // An Intel VA-API key frame's header, profile 0.
        let key = [0x83, 0x49, 0x83, 0x42, 0x00, 0x4f, 0xf0, 0x37];
        assert_eq!(codec_string(Codec::Vp9, &key, 1280, 896).as_deref(), Some("vp09.00.40.08"));
        assert_eq!(codec_string(Codec::Vp9, &key, 640, 480).as_deref(), Some("vp09.00.30.08"));
    }

    #[test]
    fn an_av1_sequence_header_names_its_level_and_depth() {
        // An Intel VA-API key frame's sequence header: profile 0, level 4.0 (8), main tier, 8-bit.
        let key = [
            0x0a, 0x8e, 0x80, 0x80, 0x00, 0x00, 0x00, 0x00, 0x42, 0xa6, 0x7f, 0xef, 0xe0, 0x10,
            0xe8, 0x80, 0x80, 0x80, 0x82, 0x1a, 0x98,
        ];
        assert_eq!(codec_string(Codec::Av1, &key, 1280, 896).as_deref(), Some("av01.0.08M.08"));
        assert_eq!(
            codec_string(Codec::Av1, &[0x32, 0x01, 0], 1280, 720).as_deref(),
            Some("av01.0.08M.08")
        );
    }
}
