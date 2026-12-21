//! The size a streamed game is encoded at, and the bitrate it is sent at.
//!
//! A host that streams a game (`emuserver-session`) encodes each frame at the size
//! [`size`] gives and, while the bitrate is `Auto`, at [`auto_kbps`] for that size; a menu
//! that shows what a stream runs at says it with [`describe`]. One rule serves them all, so
//! the size a menu shows is the size the stream has.
//!
//! `Auto` draws the game at the size it takes on the viewer's screen, as a desktop window
//! is drawn: the viewer reports the game's rectangle in device pixels ([`View`]), and the
//! stream is that size, so the browser shows it pixel for pixel and the Video settings
//! (aspect, integer scaling) decide the picture. A device pixel ratio past
//! [`AUTO_MAX_PIXEL_RATIO`] counts as that ratio, and a rectangle taller than
//! [`AUTO_MAX_ROWS`] is brought down to it, so a phone or a 4K screen is not sent more than
//! it can show or the link can carry. A frame that is already at least that size (a 3D core
//! rendering at a raised internal scale) is sent as it is: the core has drawn the detail
//! itself. Before the viewer has said how big it is, `Auto` sends the smallest whole multiple
//! of the frame that reaches [`AUTO_FIRST_ROWS`] rows.
//!
//! The frame is what the core draws, after its own overscan crop, so a cropped picture is
//! scaled as the player sees it.

/// The choices of the stream scaling setting, `Auto` first.
pub const SCALE_CHOICES: &[&str] = &["Auto", "Off", "2x", "3x", "4x"];

/// The choices of the stream bitrate setting, `Auto` first.
pub const BITRATE_CHOICES: &[&str] = &[
    "Auto", "2 Mbps", "4 Mbps", "6 Mbps", "8 Mbps", "10 Mbps", "12 Mbps", "16 Mbps", "20 Mbps",
    "25 Mbps", "32 Mbps", "40 Mbps",
];

/// The longest side a hardware encoder takes.
pub const MAX_SIDE: u32 = 4096;

/// The most rows `Auto` draws a game at for a viewer.
pub const AUTO_MAX_ROWS: u32 = 1440;

/// The device pixel ratio past which `Auto` draws no finer.
pub const AUTO_MAX_PIXEL_RATIO: f64 = 2.0;

/// The rows `Auto` reaches with a whole multiple of the frame before a viewer reports its size.
pub const AUTO_FIRST_ROWS: u32 = 960;

/// The lowest and highest bitrates `Auto` picks, in kbit/s.
pub const AUTO_KBPS: (u32, u32) = (6_000, 40_000);

/// How a stream is scaled from the frame the core draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scale {
    /// To the viewer's on-screen size (see the module documentation).
    #[default]
    Auto,
    /// The frame as the core draws it; the viewer scales it.
    Off,
    /// A whole multiple of the frame on both axes.
    Times(u32),
}

impl Scale {
    /// Reads a setting's value (`"Auto"`, `"Off"`, `"2x"` ... `"4x"`); anything else is `Auto`.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim().to_ascii_lowercase();
        match raw.as_str() {
            "off" | "1x" | "1" => Self::Off,
            other => match other.trim_end_matches('x').parse::<u32>() {
                Ok(n @ 2..=8) => Self::Times(n),
                _ => Self::Auto,
            },
        }
    }
}

/// A viewer's picture: the game's rectangle on its screen in device pixels, and the screen's
/// device pixel ratio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// The rectangle's width in device pixels.
    pub width: u32,
    /// The rectangle's height in device pixels.
    pub height: u32,
    /// Device pixels to a CSS pixel on the viewer's screen.
    pub pixel_ratio: f64,
}

/// Why a stream has the size it has, for a log line or a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The frame as drawn.
    Off,
    /// A whole multiple, the one asked for or the most that fits [`MAX_SIDE`].
    Times(u32),
    /// `Auto`, at the viewer's size.
    View,
    /// `Auto`, and the frame is already at least the viewer's size.
    Frame,
    /// `Auto` before the viewer reported a size: a whole multiple.
    First(u32),
}

/// The size a stream is encoded at, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sizing {
    /// The encoded width.
    pub width: u32,
    /// The encoded height.
    pub height: u32,
    /// What decided it.
    pub why: Why,
}

/// The size to encode a `frame` (the core's picture, after its overscan crop) at under `scale`,
/// for a viewer that reported `view`. Both sides come out even and within [`MAX_SIDE`].
#[must_use]
pub fn size(frame: (u32, u32), scale: Scale, view: Option<View>) -> Sizing {
    let (fw, fh) = (frame.0.max(2), frame.1.max(2));
    let times = |k: u32| {
        let most = (MAX_SIDE / fw.max(fh)).max(1);
        k.clamp(1, most)
    };
    let (width, height, why) = match scale {
        Scale::Off => (fw, fh, Why::Off),
        Scale::Times(k) => {
            let k = times(k);
            (fw * k, fh * k, Why::Times(k))
        }
        Scale::Auto => match view.filter(|v| v.width > 0 && v.height > 0) {
            None => {
                let k = times(AUTO_FIRST_ROWS.div_ceil(fh).clamp(1, 4));
                (fw * k, fh * k, Why::First(k))
            }
            Some(view) => {
                let (mut w, mut h) = (f64::from(view.width), f64::from(view.height));
                let ratio = view.pixel_ratio;
                if ratio.is_finite() && ratio > AUTO_MAX_PIXEL_RATIO {
                    w *= AUTO_MAX_PIXEL_RATIO / ratio;
                    h *= AUTO_MAX_PIXEL_RATIO / ratio;
                }
                if h > f64::from(AUTO_MAX_ROWS) {
                    w *= f64::from(AUTO_MAX_ROWS) / h;
                    h = f64::from(AUTO_MAX_ROWS);
                }
                let (w, h) = (w.round() as u32, h.round() as u32);
                if fw >= w && fh >= h { (fw, fh, Why::Frame) } else { (w, h, Why::View) }
            }
        },
    };
    let (width, height) = fit(width, height);
    Sizing { width, height, why }
}

/// `width` by `height` brought within [`MAX_SIDE`] at its shape, each side even and at least 2.
fn fit(width: u32, height: u32) -> (u32, u32) {
    let longest = width.max(height).max(1);
    let (w, h) = if longest > MAX_SIDE {
        let k = f64::from(MAX_SIDE) / f64::from(longest);
        ((f64::from(width) * k).floor() as u32, (f64::from(height) * k).floor() as u32)
    } else {
        (width, height)
    };
    let even = |v: u32| (v.max(2) + 1) & !1;
    (even(w).min(MAX_SIDE), even(h).min(MAX_SIDE))
}

/// The bitrate, in kbit/s, `Auto` sends a stream of `size` at `fps` frames a second in
/// `codec` (a setting's label, `H.264`, or an encoder's name, `h264enc`).
///
/// A frame's worth of bits for each of its pixels (0.1 for H.264, which a hardware encoder
/// codes a game's motion cleanly at; less for the codecs that code the same picture in fewer
/// bits), bounded by [`AUTO_KBPS`] and rounded to half a megabit.
#[must_use]
pub fn auto_kbps(size: (u32, u32), fps: f64, codec: &str) -> u32 {
    let codec = codec.to_ascii_lowercase();
    let bits_per_pixel = if codec.contains("265") || codec.contains("hevc") || codec.contains("av1")
    {
        0.07
    } else if codec.contains("vp9") {
        0.075
    } else {
        0.1
    };
    let fps = if fps.is_finite() { fps.clamp(24.0, 120.0) } else { 60.0 };
    let kbps = f64::from(size.0) * f64::from(size.1) * fps * bits_per_pixel / 1000.0;
    let rounded = ((kbps / 500.0).round() * 500.0) as u32;
    rounded.clamp(AUTO_KBPS.0, AUTO_KBPS.1)
}

/// The bitrate a setting's value names, in kbit/s: `None` for `Auto`.
#[must_use]
pub fn chosen_kbps(raw: &str) -> Option<u32> {
    let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().ok().filter(|&mbps| mbps > 0).map(|mbps| mbps * 1000)
}

/// One line saying what a stream runs at: `256x224 to 1440x1080 for this screen, 9.5 Mbps`, in
/// words every menu font draws.
#[must_use]
pub fn describe(frame: (u32, u32), sizing: Sizing, kbps: u32) -> String {
    let how = match sizing.why {
        Why::Off => "as drawn".to_owned(),
        Why::Times(k) => format!("{k}x"),
        Why::View => "for this screen".to_owned(),
        Why::Frame => "already at screen size".to_owned(),
        Why::First(k) => format!("{k}x until the screen size is known"),
    };
    format!(
        "{}x{} to {}x{} {how}, {:.1} Mbps",
        frame.0,
        frame.1,
        sizing.width,
        sizing.height,
        f64::from(kbps) / 1000.0
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(width: u32, height: u32, pixel_ratio: f64) -> Option<View> {
        Some(View { width, height, pixel_ratio })
    }

    #[test]
    fn auto_draws_the_game_at_the_size_it_takes_on_screen() {
        let s = size((256, 240), Scale::Auto, view(1440, 1080, 1.0));
        assert_eq!((s.width, s.height, s.why), (1440, 1080, Why::View));
    }

    #[test]
    fn a_frame_already_at_screen_size_is_sent_as_drawn() {
        let s = size((2560, 1920), Scale::Auto, view(1440, 1080, 1.0));
        assert_eq!((s.width, s.height, s.why), (2560, 1920, Why::Frame));
    }

    #[test]
    fn a_dense_screen_counts_at_twice_its_css_size_at_most() {
        let s = size((256, 240), Scale::Auto, view(1560, 1170, 3.0));
        assert_eq!((s.width, s.height), (1040, 780));
    }

    #[test]
    fn a_large_screen_is_drawn_at_no_more_than_the_auto_ceiling() {
        let s = size((256, 240), Scale::Auto, view(2880, 2160, 1.0));
        assert_eq!((s.width, s.height), (1920, AUTO_MAX_ROWS));
    }

    #[test]
    fn auto_starts_at_a_whole_multiple_before_the_screen_is_known() {
        let s = size((256, 240), Scale::Auto, None);
        assert_eq!((s.width, s.height, s.why), (1024, 960, Why::First(4)));
        let s = size((640, 480), Scale::Auto, None);
        assert_eq!((s.width, s.height, s.why), (1280, 960, Why::First(2)));
    }

    #[test]
    fn a_whole_multiple_is_cut_down_to_fit_the_encoder() {
        let s = size((1280, 960), Scale::Times(4), None);
        assert_eq!((s.width, s.height, s.why), (3840, 2880, Why::Times(3)));
    }

    #[test]
    fn every_size_is_even() {
        let s = size((255, 223), Scale::Off, None);
        assert_eq!((s.width, s.height), (256, 224));
        let s = size((256, 224), Scale::Auto, view(1001, 877, 1.0));
        assert_eq!((s.width % 2, s.height % 2), (0, 0));
    }

    #[test]
    fn settings_read_as_their_labels_say() {
        assert_eq!(Scale::parse("Auto"), Scale::Auto);
        assert_eq!(Scale::parse("Off"), Scale::Off);
        assert_eq!(Scale::parse("3x"), Scale::Times(3));
        assert_eq!(Scale::parse("nonsense"), Scale::Auto);
        assert_eq!(chosen_kbps("Auto"), None);
        assert_eq!(chosen_kbps("16 Mbps"), Some(16_000));
        for label in SCALE_CHOICES {
            let _ = Scale::parse(label);
        }
    }

    #[test]
    fn auto_bitrate_grows_with_the_picture_and_stays_in_bounds() {
        assert_eq!(auto_kbps((1280, 960), 60.0, "H.264"), 7_500);
        assert_eq!(auto_kbps((1440, 1080), 60.0, "h264enc"), 9_500);
        assert_eq!(auto_kbps((256, 240), 60.0, "H.264"), AUTO_KBPS.0);
        assert_eq!(auto_kbps((3840, 2880), 60.0, "H.264"), AUTO_KBPS.1);
        assert!(auto_kbps((1440, 1080), 60.0, "H.265") < auto_kbps((1440, 1080), 60.0, "H.264"));
    }
}
