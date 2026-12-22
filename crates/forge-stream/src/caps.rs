//! **What a player can decode**, and so which of the stream's settings it can be offered: the
//! encoders whose codec its decoder takes, and full color (4:4:4) where its decoder takes that
//! codec's 4:4:4 profile. A setting a player cannot decode shows no picture at all, so the menus
//! offer only what it decodes, and a setting it was given elsewhere (another device, a profile's
//! default) falls back down [`LADDER`] to the first encoder it does.
//!
//! The rules are Selkies' web core's (`canDecodeEncoder`, `canDecodeFullColor`, `nextRung` and the
//! probe configurations of its `wire-codecs`): a page asks its `VideoDecoder` about one
//! representative configuration of each codec and of each 4:4:4 profile ([`PROBES`]) and says what
//! it answered ([`Decodes::from_answers`]); the app says what its decoder takes
//! ([`Decodes::openh264`]).

use serde::{Deserialize, Serialize};

/// The encoders a stream can have, by the names the stream's settings give them, in the order a
/// player that cannot decode one falls back in: Selkies' ladder (its software encoders by their
/// time per frame), of the encoders emuserver's session has.
pub const LADDER: [&str; 4] = ["H.264", "AV1", "H.265", "VP9"];

/// What a page asks its `VideoDecoder` (`isConfigSupported`) for each encoder: its codec's
/// representative configuration, and its 4:4:4 profile's where the codec has one. They are Selkies'
/// web core's probe strings.
pub const PROBES: [(&str, &str, Option<&str>); 4] = [
    ("H.264", "avc1.42E01E", Some("avc1.F4001E")),
    ("AV1", "av01.0.05M.08", None),
    ("H.265", "hev1.1.6.L93.B0", Some("hev1.4.10.L93.9E.8")),
    ("VP9", "vp09.00.31.08", Some("vp09.01.10.08.03")),
];

/// **What a player decodes**: for each encoder of [`LADDER`], in its order, whether its codec
/// decodes, and whether its 4:4:4 does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decodes {
    /// Whether each encoder's codec decodes.
    pub codecs: [bool; 4],
    /// Whether each encoder's 4:4:4 decodes.
    pub full_color: [bool; 4],
}

impl Default for Decodes {
    /// What is offered before a player said: everything, as Selkies' menus do before its probes
    /// answered.
    fn default() -> Self {
        Self { codecs: [true; 4], full_color: [true, false, true, true] }
    }
}

impl Decodes {
    /// Cisco's openh264, the app's decoder on the CPU: H.264 at 4:2:0 only. With a decoder of the
    /// system's, the app decodes what `native::auto::decodes` found.
    #[must_use]
    pub const fn openh264() -> Self {
        Self { codecs: [true, false, false, false], full_color: [false; 4] }
    }

    /// From what a page's decoder answered to [`PROBES`]: for each encoder in their order, whether
    /// it took the codec's configuration and the 4:4:4 one. A codec it gave no answer on stays
    /// offered, as in Selkies; a 4:4:4 it gave none on does not, since without it there is no
    /// picture at all.
    #[must_use]
    pub fn from_answers(codecs: [Option<bool>; 4], full_color: [Option<bool>; 4]) -> Self {
        let mut decodes = Self { codecs: [true; 4], full_color: [false; 4] };
        for at in 0..LADDER.len() {
            decodes.codecs[at] = codecs[at] != Some(false);
            decodes.full_color[at] =
                decodes.codecs[at] && full_color[at] == Some(true) && PROBES[at].2.is_some();
        }
        decodes
    }

    /// These without an encoder that turned out not to decode.
    #[must_use]
    pub fn without(mut self, encoder: &str) -> Self {
        if let Some(at) = Self::at(encoder) {
            (self.codecs[at], self.full_color[at]) = (false, false);
        }
        self
    }

    fn at(encoder: &str) -> Option<usize> {
        LADDER.iter().position(|e| e.eq_ignore_ascii_case(encoder.trim()))
    }

    /// Whether this encoder's stream decodes.
    #[must_use]
    pub fn plays(&self, encoder: &str) -> bool {
        Self::at(encoder).is_some_and(|at| self.codecs[at])
    }

    /// Whether this encoder's stream decodes at 4:4:4.
    #[must_use]
    pub fn full_color(&self, encoder: &str) -> bool {
        Self::at(encoder).is_some_and(|at| self.codecs[at] && self.full_color[at])
    }

    /// **The encoder to use for one that was chosen**: itself where it decodes, else the first of
    /// [`LADDER`] that does; H.264, which every player decodes, at the very least.
    #[must_use]
    pub fn encoder(&self, chosen: &str) -> &'static str {
        if let Some(at) = Self::at(chosen).filter(|&at| self.codecs[at]) {
            return LADDER[at];
        }
        LADDER.iter().zip(self.codecs).find_map(|(e, ok)| ok.then_some(*e)).unwrap_or(LADDER[0])
    }

    /// The encoders that decode, in [`LADDER`]'s order, for a menu.
    #[must_use]
    pub fn encoders(&self) -> Vec<&'static str> {
        LADDER.iter().zip(self.codecs).filter_map(|(e, ok)| ok.then_some(*e)).collect()
    }
}

/// What a format's name has after its encoder's for 4:4:4.
const FULL_COLOR: &str = " full color";

/// **A stream's format as people read it**: its encoder, and whether it is 4:4:4, such as
/// `H.265 full color`.
#[must_use]
pub fn format_named(encoder: &str, full_color: bool) -> String {
    format!("{encoder}{}", if full_color { FULL_COLOR } else { "" })
}

/// The encoder of a format and whether it is 4:4:4 ([`format_named`]), however it was written.
#[must_use]
pub fn format_of(format: &str) -> (&'static str, bool) {
    match format.strip_suffix(FULL_COLOR) {
        Some(encoder) => (encoder_named(encoder), true),
        None => (encoder_named(format), false),
    }
}

/// An encoder by the name the stream's settings give it, however a setting spells it (`h265`,
/// `hevc`, `h265enc`).
#[must_use]
pub fn encoder_named(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "h.265" | "h265" | "h265enc" | "hevc" => "H.265",
        "vp9" | "vp9enc" => "VP9",
        "av1" | "av1enc" => "AV1",
        _ => "H.264",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_decodes_h264_alone_and_falls_back_to_it() {
        let app = Decodes::openh264();
        assert!(
            app.plays("H.264") && !app.plays("H.265") && !app.plays("AV1") && !app.plays("VP9")
        );
        assert!(!app.full_color("H.264"));
        assert_eq!(app.encoder("VP9"), "H.264");
        assert_eq!(app.encoders(), ["H.264"]);
        let all = Decodes::default();
        assert_eq!(all.without("H.265").encoders(), ["H.264", "AV1", "VP9"]);
        assert!(!all.without("H.265").full_color("H.265"));
    }

    #[test]
    fn a_page_is_offered_what_its_decoder_took() {
        // H.264 yes, AV1 no, H.265 unanswered, VP9 yes; 4:4:4 only for VP9.
        let page = Decodes::from_answers(
            [Some(true), Some(false), None, Some(true)],
            [Some(false), None, None, Some(true)],
        );
        assert_eq!(page.encoders(), ["H.264", "H.265", "VP9"]);
        assert!(!page.full_color("H.264") && !page.full_color("H.265") && page.full_color("VP9"));
        assert_eq!(page.encoder("AV1"), "H.264");
        assert_eq!(page.encoder("vp9"), "VP9");
    }

    #[test]
    fn a_format_reads_back() {
        for (encoder, full) in [("H.265", true), ("AV1", false)] {
            assert_eq!(format_of(&format_named(encoder, full)), (encoder, full));
        }
        assert_eq!(format_named("VP9", true), "VP9 full color");
    }

    #[test]
    fn the_ladder_falls_to_the_first_that_decodes() {
        let only_hevc = Decodes { codecs: [false, false, true, false], full_color: [false; 4] };
        assert_eq!(only_hevc.encoder("AV1"), "H.265");
        assert_eq!(Decodes { codecs: [false; 4], full_color: [false; 4] }.encoder("VP9"), "H.264");
    }
}
