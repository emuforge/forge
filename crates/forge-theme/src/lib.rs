//! **Shared logo-to-theme parser and Dark/Light palette generator.**
//!
//! Each emulator's `assets/logo/<emulator>-text.svg` is the single source of truth for its
//! colours (see `guides/logos.md`). Both `emuforge.org` and the `emuforge` front end parse that
//! SVG with [`Look::of`] and derive matching Dark and Light palettes with WCAG AA contrast via
//! [`Look::palette`] and [`Look::css`].
//!
//! A logo can come from a stranger. Nothing of it except six-digit hexadecimal colours read as
//! numbers ever reaches a stylesheet or UI palette, and text stays readable regardless of the
//! console's colours.
#![forbid(unsafe_code)]

use std::fmt;

/// How `emu` starts in every standard logo (`templates/logo/emu.svg`).
const EMU: &str = "M135.36 79.44L135.36 54.91L144.01 46.17";

/// Minimum WCAG AA contrast ratio for normal text and accents.
pub const READABLE: f64 = 4.5;

/// Maximum number of distinct console letter colours read from a logo.
const MOST: usize = 3;

/// An opaque 8-bit sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Colour(pub [u8; 3]);

impl fmt::Display for Colour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [r, g, b] = self.0;
        write!(f, "#{r:02x}{g:02x}{b:02x}")
    }
}

impl Colour {
    /// Constructs a colour from red, green, and blue channels.
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self([r, g, b])
    }

    /// Constructs a colour from a `0xRRGGBB` integer.
    #[must_use]
    pub const fn hex(v: u32) -> Self {
        Self([((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8])
    }

    /// Strictly parses `#RRGGBB` and nothing else (safe for untrusted SVG attributes).
    #[must_use]
    pub fn parse_strict(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
        Some(Self([r, g, b]))
    }

    /// Parses `#RRGGBB` or `RRGGBB` (trimming surrounding whitespace) for settings/UI inputs.
    #[must_use]
    pub fn parse_hex(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
        Some(Self([r, g, b]))
    }

    /// Formats this colour as lowercase `#rrggbb`.
    #[must_use]
    pub fn format_hex(self) -> String {
        self.to_string()
    }

    /// Linearly mixes `self` with `part` (`0.0..=1.0`) of `other`.
    #[must_use]
    pub fn mix(self, other: Self, part: f64) -> Self {
        let mut out = self.0;
        for (a, b) in out.iter_mut().zip(other.0) {
            let mixed = f64::from(*a).mul_add(1.0 - part, f64::from(b) * part);
            let mixed = mixed.round().clamp(0.0, 255.0) as u8;
            *a = mixed;
        }
        Self(out)
    }

    /// Relative WCAG 2.1 luminance (`0.0` black to `1.0` white).
    #[must_use]
    pub fn luminance(self) -> f64 {
        let [r, g, b] = self.0.map(|c| {
            let c = f64::from(c) / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        });
        0.0722f64.mul_add(b, 0.2126f64.mul_add(r, 0.7152 * g))
    }

    /// WCAG 2.1 contrast ratio (`1.0..=21.0`).
    #[must_use]
    pub fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance() + 0.05, other.luminance() + 0.05);
        a.max(b) / a.min(b)
    }

    /// Chroma strength: distance from neutral grey (`max(r, g, b) - min(r, g, b)`).
    #[must_use]
    pub const fn strength(self) -> u8 {
        let [r, g, b] = self.0;
        let max = if r >= g && r >= b {
            r
        } else if g >= b {
            g
        } else {
            b
        };
        let min = if r <= g && r <= b {
            r
        } else if g <= b {
            g
        } else {
            b
        };
        max - min
    }

    /// Returns `self`, or the nearest blend toward `toward` that reaches at least `min_ratio`
    /// contrast against `ground`.
    #[must_use]
    pub fn readable(self, ground: Self, toward: Self, min_ratio: f64) -> Self {
        for step in 0..=16 {
            let cand = self.mix(toward, f64::from(step) / 16.0);
            if cand.contrast(ground) >= min_ratio {
                return cand;
            }
        }
        toward
    }

    /// Picks a high-contrast dark or white foreground ink on `self` (always `>= 4.5:1`).
    #[must_use]
    pub fn best_ink_on(self) -> Self {
        let dark = Self::hex(0x05070a);
        let light = Self::hex(0xffffff);
        if light.contrast(self) >= dark.contrast(self) { light } else { dark }
    }

    /// Converts this RGB colour to HSV `(hue 0..360, sat 0..=1, val 0..=1)`.
    #[must_use]
    pub fn to_hsv(self) -> (f32, f32, f32) {
        let r = f32::from(self.0[0]) / 255.0;
        let g = f32::from(self.0[1]) / 255.0;
        let b = f32::from(self.0[2]) / 255.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let d = max - min;
        let h = if d <= 1e-6 {
            0.0
        } else if (max - r).abs() <= 1e-6 {
            60.0 * (((g - b) / d).rem_euclid(6.0))
        } else if (max - g).abs() <= 1e-6 {
            60.0 * ((b - r) / d + 2.0)
        } else {
            60.0 * ((r - g) / d + 4.0)
        };
        let s = if max <= 1e-6 { 0.0 } else { d / max };
        (h, s, max)
    }

    /// Converts HSV `(hue 0..360, sat 0..=1, val 0..=1)` to an opaque [`Colour`].
    #[must_use]
    pub fn from_hsv(h: f32, s: f32, v: f32) -> Self {
        let h = h.rem_euclid(360.0);
        let s = s.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        let c = v * s;
        let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
        let m = v - c;
        let (r, g, b) = if h < 60.0 {
            (c, x, 0.0)
        } else if h < 120.0 {
            (x, c, 0.0)
        } else if h < 180.0 {
            (0.0, c, x)
        } else if h < 240.0 {
            (0.0, x, c)
        } else if h < 300.0 {
            (x, 0.0, c)
        } else {
            (c, 0.0, x)
        };
        Self([
            ((r + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((g + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((b + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ])
    }
}

/// A resolved Dark or Light UI and web palette derived from a [`Look`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Page / window background behind everything (`--bg`).
    pub background: Colour,
    /// Panel / card / bar surface (`--raised` on the web, `panel` in apps).
    pub panel: Colour,
    /// Interactive buttons and elevated controls in apps.
    pub raised: Colour,
    /// Borders, dividers, and subtle highlights (`--line`).
    pub high: Colour,
    /// Primary readable foreground ink (`--ink`).
    pub text: Colour,
    /// Secondary muted text (`--dim`).
    pub dim: Colour,
    /// Primary brand/selection accent in apps (readable on `panel`).
    pub accent: Colour,
    /// Foreground ink on top of `accent` (`>= 4.5:1`).
    pub on_accent: Colour,
    /// Destructive action / error colour.
    pub danger: Colour,
    /// Neutral accent for the "All" tab in apps.
    pub all: Colour,
    /// Readable link colour for web pages (`--link`).
    pub link: Colour,
    /// Readable highlight/focus colour for web pages (`--hot`).
    pub hot: Colour,
    /// Primary console colour for buttons and rules (`--main`).
    pub main: Colour,
    /// Readable ink on top of `main` (`--on-main`).
    pub on_main: Colour,
}

/// An emulator logo's extracted colours (the single source of truth from `<emulator>-text.svg`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// The dark panel colour (`<rect fill="...">`).
    pub ground: Colour,
    /// The shared `emu` lettering colour.
    pub ink: Colour,
    /// The console's letter colours, in draw order (at least one, at most three).
    pub console: Vec<Colour>,
}

impl Look {
    /// Parses `<emulator>-text.svg` drawn to the emuforge logo standard: a dark panel `<rect>`,
    /// the shared `emu` path, and 1 to 3 console letter fills, each as `fill="#RRGGBB"`.
    #[must_use]
    pub fn of(svg: &str) -> Option<Self> {
        let (mut ground, mut ink, mut fills) = (None, None, Vec::new());
        for element in svg.split('<') {
            let Some(fill) = attribute(element, "fill").and_then(Colour::parse_strict) else {
                continue;
            };
            if ground.is_none() && element.starts_with("rect") {
                ground = Some(fill);
            } else if attribute(element, "d").is_some_and(|d| d.starts_with(EMU)) {
                ink = Some(fill);
            } else if !fills.contains(&fill) {
                fills.push(fill);
            }
        }
        let (ground, ink) = (ground?, ink?);
        // Cutouts matching the dark panel are background, not console colours.
        fills.retain(|c| *c != ground);
        fills.truncate(MOST);
        let fine = ground.luminance() < 0.05 && ink.contrast(dark_panel(ground, ink)) >= 7.0;
        (fine && !fills.is_empty()).then_some(Self { ground, ink, console: fills })
    }

    /// Primary console letter colour (the first colour drawn).
    #[must_use]
    pub fn main_colour(&self) -> Colour {
        self.console[0]
    }

    /// Most saturated console colour (for LEDs, buttons, and accents).
    #[must_use]
    pub fn hot_colour(&self) -> Colour {
        let main = self.main_colour();
        self.console
            .iter()
            .copied()
            .fold(main, |a, b| if b.strength() > a.strength() { b } else { a })
    }

    /// Secondary trim/border colour (a distinct console colour that is neither `main` nor `hot`,
    /// falling back to `main`).
    #[must_use]
    pub fn edge_colour(&self) -> Colour {
        let main = self.main_colour();
        let hot = self.hot_colour();
        self.console.iter().copied().find(|c| *c != main && *c != hot).unwrap_or(main)
    }

    /// Generates either the Dark (`dark = true`) or Light (`dark = false`) [`Palette`] for this
    /// emulator with WCAG AA contrast across all foreground/background pairs.
    #[must_use]
    pub fn palette(&self, dark: bool) -> Palette {
        if dark { self.dark_palette() } else { self.light_palette() }
    }

    fn dark_palette(&self) -> Palette {
        let bg = self.ground;
        let ink = self.ink;
        let main = self.main_colour();
        let hot = self.hot_colour();
        let edge = self.edge_colour();

        let panel = dark_panel(bg, ink);
        let raised = bg.mix(ink, 0.12).mix(edge, 0.14);
        let raw_high = bg.mix(edge, 0.42);
        let high = if raw_high.contrast(panel) < 1.35 { panel.mix(ink, 0.22) } else { raw_high };
        let dim = bg.mix(ink, 0.65).readable(panel, ink, READABLE);
        let link = main.readable(panel, ink, READABLE);
        let hot_read = hot.readable(panel, ink, READABLE);
        let base_accent = if hot.strength() >= main.strength() { hot } else { main };
        let accent = base_accent.readable(panel, ink, READABLE);
        let on_accent = accent.best_ink_on();
        let on_main = [bg, ink, Colour::hex(0x000000), Colour::hex(0xffffff)]
            .into_iter()
            .find(|c| c.contrast(main) >= READABLE)
            .unwrap_or_else(|| main.best_ink_on());
        let all = panel.mix(ink, 0.34);

        Palette {
            background: bg,
            panel,
            raised,
            high,
            text: ink,
            dim,
            accent,
            on_accent,
            danger: Colour::hex(0xe04f47),
            all,
            link,
            hot: hot_read,
            main,
            on_main,
        }
    }

    fn light_palette(&self) -> Palette {
        let main = self.main_colour();
        let hot = self.hot_colour();
        let base_accent = if hot.strength() >= main.strength() { hot } else { main };

        // Light daylight surfaces subtly tinted with the emulator's signature accent.
        let bg = Colour::hex(0xf3f5f9).mix(base_accent, 0.05);
        let panel = Colour::hex(0xffffff).mix(base_accent, 0.02);
        let raised = Colour::hex(0xe4e9f0).mix(base_accent, 0.10);
        let high = Colour::hex(0xc6d0de).mix(base_accent, 0.22);
        let dark_ink = Colour::hex(0x141923).mix(self.ground, 0.35);
        let dim = Colour::hex(0x525e70).mix(self.ground, 0.20).readable(panel, dark_ink, 4.6);
        let accent = base_accent.readable(panel, dark_ink, READABLE);
        let on_accent = accent.best_ink_on();
        let link = main.readable(panel, dark_ink, READABLE);
        let hot_read = hot.readable(panel, dark_ink, READABLE);
        // Ensure `--main` (used for primary download buttons and fact bar accents) also stays
        // clearly visible on light daylight surfaces without washing out into light grey.
        let main_light = main.readable(panel, dark_ink, 3.0);
        let on_main = main_light.best_ink_on();
        let all = Colour::hex(0x526072).mix(accent, 0.16);

        Palette {
            background: bg,
            panel,
            raised,
            high,
            text: dark_ink,
            dim,
            accent,
            on_accent,
            danger: Colour::hex(0xc83737),
            all,
            link,
            hot: hot_read,
            main: main_light,
            on_main,
        }
    }

    /// Generates the CSS custom properties stylesheet for `site.css` with automatic OS Light and
    /// Dark mode (`color-scheme: light dark` and `light-dark(...)`).
    #[must_use]
    pub fn css(&self) -> String {
        let light = self.light_palette();
        let dark = self.dark_palette();
        let main = self.main_colour();
        // The first colour has most of the band, matching the logo's letters.
        let rest = self.console.len() - 1;
        let mut band = format!("{main} 0 {}%", 100 - 12 * rest);
        for (n, colour) in self.console[1..].iter().enumerate() {
            let from = 100 - 12 * (rest - n);
            band.push_str(&format!(",{colour} {from}% {}%", from + 12));
        }
        format!(
            ":root{{color-scheme:light dark;--bg:light-dark({},{});--raised:light-dark({},{});--ink:light-dark({},{});--dim:light-dark({},{});--line:light-dark({},{});--link:light-dark({},{});--hot:light-dark({},{});--main:light-dark({},{});--on-main:light-dark({},{});--band:linear-gradient(90deg,{band});--pull:0}}\n@media(prefers-color-scheme:dark){{:root{{--pull:-.2333}}}}\n",
            light.background,
            dark.background,
            light.panel,
            dark.panel,
            light.text,
            dark.text,
            light.dim,
            dark.dim,
            light.high,
            dark.high,
            light.link,
            dark.link,
            light.hot,
            dark.hot,
            light.main,
            dark.main,
            light.on_main,
            dark.on_main,
        )
    }
}

fn dark_panel(ground: Colour, ink: Colour) -> Colour {
    ground.mix(ink, 0.07)
}

/// Extracts an XML attribute value from a tag fragment following `<`.
fn attribute<'a>(element: &'a str, name: &str) -> Option<&'a str> {
    let element = element.split('>').next()?;
    let (_, value) = element.split_once(&format!(" {name}=\""))?;
    value.split('"').next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logo(panel: &str, emu: &str, console: &[&str]) -> String {
        let mut svg = format!("<svg role=\"img\"><rect width=\"9\" fill=\"{panel}\"/><g>");
        for fill in console {
            svg.push_str(&format!("<path fill=\"{fill}\" d=\"M0 0H9\"/>"));
        }
        svg + &format!("</g><path fill=\"{emu}\" d=\"{EMU}H9Z\"/></svg>")
    }

    #[test]
    fn each_part_of_a_logo_colours_its_dark_and_light_palettes() {
        let svg = logo("#08080A", "#F3F1EC", &["#D2D0CB", "#7C7A86", "#08080A", "#FF2A36"]);
        let look = Look::of(&svg).unwrap();
        let dark = look.palette(true);
        assert_eq!(dark.background, Colour::hex(0x08080a));
        assert_eq!(dark.text, Colour::hex(0xf3f1ec));
        assert_eq!(dark.main, Colour::hex(0xd2d0cb));
        assert_eq!(dark.link, Colour::hex(0xd2d0cb));
        assert_eq!(dark.on_main, Colour::hex(0x08080a));
        assert_eq!(dark.hot, Colour::hex(0xff2a36));

        let light = look.palette(false);
        assert!(light.background.luminance() > 0.75, "light background should be bright");
        assert!(light.text.contrast(light.panel) >= 7.0);
        assert!(light.accent.contrast(light.panel) >= READABLE);

        let css = look.css();
        assert!(css.contains("color-scheme:light dark;"));
        assert!(css.contains("--bg:light-dark("));
        assert!(css.contains("#d2d0cb 0 76%,#7c7a86 76% 88%,#ff2a36 88% 100%"));
        assert!(css.contains("@media(prefers-color-scheme:dark){:root{--pull:-.2333}}"));
    }

    #[test]
    fn one_colour_is_enough() {
        let look = Look::of(&logo("#050705", "#EEF5E8", &["#8CE61C", "#8CE61C"])).unwrap();
        let dark = look.palette(true);
        assert_eq!(dark.main, Colour::hex(0x8ce61c));
        assert_eq!(dark.hot, Colour::hex(0x8ce61c));
        assert!(look.css().contains("#8ce61c 0 100%)"));
    }

    #[test]
    fn text_and_accents_stay_readable_in_both_dark_and_light() {
        for console in ["#000001", "#1A1A8C", "#5B2A86", "#7C0000", "#757575", "#FFFFFF", "#E03C28"]
        {
            let look = Look::of(&logo("#08080A", "#F3F1EC", &[console])).unwrap();
            for dark in [true, false] {
                let p = look.palette(dark);
                for ground in [p.background, p.panel] {
                    assert!(
                        p.text.contrast(ground) >= 7.0,
                        "{console} dark={dark}: text contrast too low"
                    );
                }
                for fg in [p.dim, p.link, p.hot, p.accent] {
                    assert!(
                        fg.contrast(p.panel) >= READABLE,
                        "{console} dark={dark}: fg contrast on panel too low"
                    );
                }
                assert!(
                    p.on_accent.contrast(p.accent) >= READABLE,
                    "{console} dark={dark}: on_accent contrast too low"
                );
                assert!(
                    p.on_main.contrast(p.main) >= READABLE,
                    "{console} dark={dark}: on_main contrast too low"
                );
            }
        }
    }

    #[test]
    fn a_logo_that_is_not_drawn_to_the_standard_has_no_look() {
        assert_eq!(Look::of(""), None);
        assert_eq!(Look::of(&logo("#FFFFFF", "#F3F1EC", &["#8CE61C"])), None);
        assert_eq!(Look::of(&logo("#08080A", "#222222", &["#8CE61C"])), None);
        assert_eq!(Look::of(&logo("#08080A", "#F3F1EC", &[])), None);
        let other = logo("#08080A", "#F3F1EC", &["#8CE61C"]).replace(EMU, "M0 0");
        assert_eq!(Look::of(&other), None);
    }

    #[test]
    fn only_a_colour_gets_out_of_a_logo() {
        for bad in ["red", "#fff", "#12345g", "url(//x)", "#123456;}*{x:y", "#+12345"] {
            assert_eq!(Colour::parse_strict(bad), None, "{bad}");
            assert_eq!(Look::of(&logo("#08080A", "#F3F1EC", &[bad])), None, "{bad}");
        }
    }

    #[test]
    fn hsv_and_hex_round_trip() {
        for hex in [0x3f86ff, 0xff2a36, 0x8ce61c, 0x0f1216, 0xffffff, 0x000000] {
            let c = Colour::hex(hex);
            assert_eq!(Colour::parse_hex(&c.format_hex()), Some(c));
            let (h, s, v) = c.to_hsv();
            let back = Colour::from_hsv(h, s, v);
            for (a, b) in c.0.into_iter().zip(back.0) {
                assert!(a.abs_diff(b) <= 1, "hsv round trip drifted for {c}: {back}");
            }
        }
    }
}
