//! **Which decoder a stream gets**, and what happens when it does not do its work.
//!
//! [`Auto`] tries the decoders of the system that the platform has ([`Kind::platform`]):
//!
//! - **Linux and the BSDs:** NVDEC, then VAAPI (Intel, AMD, and NVIDIA through
//!   `nvidia-vaapi-driver`), through the system's FFmpeg ([`super::hardware`]).
//! - **Windows:** NVDEC, D3D11VA, then DXVA2, where FFmpeg's DLLs (`avcodec-61.dll` and so on) are
//!   on the DLL search path. Windows' own decoder, on the CPU, is used only when it is named.
//! - **macOS and iOS:** VideoToolbox, built in.
//! - **Android:** its `MediaCodec` ([`super::mediacodec`]), whose pictures stay on the GPU for an app
//!   that draws them from there ([`Auto::for_gpu`]).
//!
//! `EMUFORGE_HWDEC` chooses: `off` (or `software`, `openh264`) for openh264 alone, or one of
//! `nvdec`, `vaapi`, `d3d11va`, `dxva2`, `videotoolbox`, `mediafoundation`, `mediacodec` for that one
//! alone; unset or `auto` for the list above.
//!
//! **H.265, AV1 and VP9** are decoded by the same ones, where the system's has them. [`decodes`] says
//! which, by decoding a small key frame of each ([`sample`]). A stream that changes its codec gets
//! another decoder with the first key frame of the new one.
//!
//! **A player of an H.264 stream always gets a picture.** openh264 takes over, for the rest of the stream, from a
//! decoder that does not open, that gives no picture or one of another size for a key frame, or that
//! gives none for [`PATIENCE`] frames in a row. At a key frame it decodes that same frame, so that
//! nothing is missed; otherwise the stream asks for a key frame ([`Decoder::started_over`]). Nothing
//! takes over for the other codecs: the decoder says so ([`Decoder::refused`]), and somebody has to
//! choose another encoder. 4:4:4 is refused in every codec, as none of these decoders has it.

use super::h264;
use super::hardware::Hardware;
use super::{Decoder, Later, OpenH264, Picture, Shape};
use crate::caps::{Decodes, encoder_named};
use crate::selkies::VideoFrame;
use crate::selkies::wire::{Codec, VIDEO_HEADER_LEN, VideoHeader};

/// A decoder of the system's that [`Auto`] can try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// NVIDIA's NVDEC, through CUDA.
    Nvdec,
    /// VA-API: Intel, AMD, and NVIDIA through `nvidia-vaapi-driver`.
    Vaapi,
    /// Direct3D 11 Video on Windows.
    D3d11va,
    /// DirectX Video Acceleration 2 on older Windows.
    Dxva2,
    /// Apple's VideoToolbox, built into macOS and iOS.
    VideoToolbox,
    /// Windows Media Foundation's H.264 decoder, built into Windows. It runs on the CPU.
    MediaFoundation,
    /// Android NDK `MediaCodec` (`libmediandk.so`).
    MediaCodec,
}

impl Kind {
    /// Every kind, by the name `EMUFORGE_HWDEC` gives it.
    pub const ALL: [Self; 7] = [
        Self::Nvdec,
        Self::Vaapi,
        Self::D3d11va,
        Self::Dxva2,
        Self::VideoToolbox,
        Self::MediaFoundation,
        Self::MediaCodec,
    ];

    /// The ones this platform tries by itself, in turn. The others that are built for it have to be
    /// named ([`Kind::chosen`]).
    #[must_use]
    pub fn platform() -> &'static [Self] {
        if cfg!(target_os = "android") {
            &[Self::MediaCodec]
        } else if cfg!(target_os = "windows") {
            &[Self::Nvdec, Self::D3d11va, Self::Dxva2]
        } else if cfg!(target_vendor = "apple") {
            &[Self::VideoToolbox]
        } else if cfg!(unix) {
            &[Self::Nvdec, Self::Vaapi]
        } else {
            &[]
        }
    }

    /// Its name, for the stats and for `EMUFORGE_HWDEC`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Nvdec => "NVDEC",
            Self::Vaapi => "VAAPI",
            Self::D3d11va => "D3D11VA",
            Self::Dxva2 => "DXVA2",
            Self::VideoToolbox => "VideoToolbox",
            Self::MediaFoundation => "MediaFoundation",
            Self::MediaCodec => "MediaCodec",
        }
    }

    /// FFmpeg's name for its device type (`av_hwdevice_find_type_by_name`).
    pub(super) const fn device(self) -> &'static [u8] {
        match self {
            Self::Nvdec => b"cuda\0",
            Self::Vaapi => b"vaapi\0",
            Self::D3d11va => b"d3d11va\0",
            Self::Dxva2 => b"dxva2\0",
            Self::VideoToolbox => b"videotoolbox\0",
            Self::MediaFoundation | Self::MediaCodec => b"\0",
        }
    }

    /// FFmpeg's name for the pixel format its pictures come in (`av_get_pix_fmt`).
    pub(super) const fn format(self) -> &'static [u8] {
        match self {
            Self::Nvdec => b"cuda\0",
            Self::Vaapi => b"vaapi\0",
            Self::D3d11va => b"d3d11\0",
            Self::Dxva2 => b"dxva2_vld\0",
            Self::VideoToolbox => b"videotoolbox_vld\0",
            Self::MediaFoundation | Self::MediaCodec => b"\0",
        }
    }

    /// The kinds to try, from `EMUFORGE_HWDEC` as it is set (`None` when unset).
    #[must_use]
    pub fn chosen(setting: Option<&str>) -> Vec<Self> {
        let setting = setting.map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
        match setting.as_str() {
            "" | "auto" | "on" | "1" | "yes" => Self::platform().to_vec(),
            "cuda" => vec![Self::Nvdec],
            "mft" | "mf" => vec![Self::MediaFoundation],
            named => {
                Self::ALL.into_iter().filter(|k| k.name().eq_ignore_ascii_case(named)).collect()
            }
        }
    }
}

/// The frames in a row, none of them a key frame, that may give no picture before openh264 takes
/// over.
pub const PATIENCE: u32 = 3;

/// The times that a decoder may lose what it had, with fewer than [`STEADY`] frames between them,
/// before openh264 takes over.
pub const LOSSES: u32 = 3;
/// The frames after which a loss is forgotten.
pub const STEADY: u32 = 600;

/// A key frame of a codec, 320x192 and all gray, by which [`decodes`] tries a decoder. FFmpeg made
/// them, with x265, SVT-AV1 and libvpx. H.264, which always decodes, has none.
pub(crate) const fn sample(codec: Codec) -> &'static [u8] {
    match codec {
        Codec::H265 => include_bytes!("samples/key.h265"),
        Codec::Av1 => include_bytes!("samples/key.av1"),
        Codec::Vp9 => include_bytes!("samples/key.vp9"),
        Codec::H264 | Codec::Vp8 => &[],
    }
}

/// **What this device decodes** with the decoders that `EMUFORGE_HWDEC` chooses: each opens and
/// decodes a small picture of each codec, which takes a fraction of a second and is not for an
/// app's own thread. H.264 always decodes, and 4:4:4 never.
#[must_use]
pub fn decodes() -> Decodes {
    let kinds = Kind::chosen(std::env::var("EMUFORGE_HWDEC").ok().as_deref());
    [Codec::H265, Codec::Av1, Codec::Vp9]
        .into_iter()
        .filter(|&codec| !kinds.iter().any(|&kind| tried(kind, codec)))
        .fold(Decodes { full_color: [false; 4], ..Decodes::default() }, |all, codec| {
            all.without(encoder_named(codec.name()))
        })
}

/// Whether this kind decodes this codec's [`sample`].
fn tried(kind: Kind, codec: Codec) -> bool {
    let data = sample(codec);
    let Some(shape) = Shape::find(codec, data) else { return false };
    let mut message = vec![0; VIDEO_HEADER_LEN];
    message.extend_from_slice(data);
    let header = VideoHeader {
        codec,
        key: true,
        id: 0,
        stripe_y: 0,
        width: shape.width as u16,
        height: shape.height as u16,
        reference: 0,
    };
    let picture = open(kind, codec, true).and_then(|mut decoder| {
        decoder.start();
        decoder.decode(&VideoFrame { header, message })
    });
    matches!(picture, Ok(Some(p)) if (p.width, p.height) == (shape.width, shape.height))
}

/// Opens the decoder of one kind for a codec, whose pictures may stay on the GPU with `gpu`.
fn open(kind: Kind, codec: Codec, gpu: bool) -> Result<Box<dyn Decoder>, String> {
    match kind {
        #[cfg(target_vendor = "apple")]
        Kind::VideoToolbox => Ok(Box::new(super::videotoolbox::VideoToolbox::new(codec)?)),
        #[cfg(target_os = "windows")]
        Kind::MediaFoundation if codec == Codec::H264 => {
            Ok(Box::new(super::mediafoundation::MediaFoundation::new()?))
        }
        #[cfg(target_os = "android")]
        Kind::MediaCodec => Ok(Box::new(super::mediacodec::MediaCodec::new(codec, gpu)?)),
        Kind::MediaFoundation => Err(format!("no MediaFoundation for {} here", codec.name())),
        #[cfg(not(target_os = "android"))]
        Kind::MediaCodec => Err("MediaCodec is not of this system".into()),
        _ => Ok(Box::new(Hardware::open(kind, codec, gpu)?)),
    }
}

/// Optional custom reopener type used by unit tests.
#[cfg(test)]
type TestReopener = Box<dyn FnMut() -> Result<Box<dyn Decoder>, String> + Send>;

/// **The decoder to use**: the first of the system's that opens, watched, with openh264 to take
/// over from it ([module docs](self)).
pub struct Auto {
    kinds: Vec<Kind>,
    /// The stream's codec, which `system` is for, and whether one was opened for it already.
    codec: Codec,
    opened: bool,
    /// Whether nothing here decodes it, until a key frame says another shape.
    refused: bool,
    system: Option<Box<dyn Decoder>>,
    /// Which platform kind opened `system`, used to reopen cleanly on resize or first-frame retry.
    active_kind: Option<Kind>,
    /// Optional custom reopener used by unit tests to exercise first-frame retry cleanly.
    #[cfg(test)]
    reopen_test: Option<TestReopener>,
    /// Whether the current `system` session has produced a valid picture (or queued async output).
    decoded_any: bool,
    /// Whether `system` already received a one-shot fresh-session retry on its first key frame.
    retried_first: bool,
    software: OpenH264,
    /// What the last key frame said, which each picture has to be like.
    shape: Option<Shape>,
    /// The frames in a row that gave no picture.
    missed: u32,
    /// How often the system's decoder lost what it had, and the frames since.
    lost: (u32, u32),
    started_over: bool,
    /// Whether pictures may stay on the GPU.
    gpu: bool,
    later: Option<Later>,
}

impl Auto {
    /// The decoder that `EMUFORGE_HWDEC` chooses, by default the platform's first that opens, else
    /// openh264. It opens with [`Decoder::start`], or with the first frame.
    ///
    /// # Errors
    /// Not even openh264 started.
    pub fn new() -> Result<Self, String> {
        Self::trying(&Kind::chosen(std::env::var("EMUFORGE_HWDEC").ok().as_deref()))
    }

    /// The same, for an app that draws a picture from the GPU's memory where the decoder leaves it
    /// there (`Picture::image`, on Android and Linux). [`Decoder::in_memory`] takes that back.
    ///
    /// # Errors
    /// Not even openh264 started.
    pub fn for_gpu() -> Result<Self, String> {
        Self::new().map(Self::on_gpu)
    }

    /// This one, whose pictures may stay on the GPU ([`Auto::for_gpu`]).
    #[must_use]
    pub fn on_gpu(self) -> Self {
        Self { gpu: true, ..self }
    }

    /// The first of these that opens, else openh264.
    ///
    /// # Errors
    /// Not even openh264 started.
    pub fn trying(kinds: &[Kind]) -> Result<Self, String> {
        Ok(Self {
            kinds: kinds.to_vec(),
            codec: Codec::H264,
            opened: false,
            refused: false,
            system: None,
            active_kind: None,
            #[cfg(test)]
            reopen_test: None,
            decoded_any: false,
            retried_first: false,
            software: OpenH264::new()?,
            shape: None,
            missed: 0,
            lost: (0, 0),
            started_over: false,
            gpu: false,
            later: None,
        })
    }

    /// This decoder, watched as one of the system's is.
    ///
    /// # Errors
    /// openh264 did not start.
    pub fn watching(decoder: Box<dyn Decoder>) -> Result<Self, String> {
        Ok(Self { system: Some(decoder), opened: true, ..Self::trying(&[])? })
    }

    /// Whether `self.system` can be reopened for a fresh-session retry.
    fn can_reopen(&self) -> bool {
        #[cfg(test)]
        if self.reopen_test.is_some() {
            return true;
        }
        self.active_kind.is_some()
    }

    /// Reopens the active system decoder with a fresh session for a one-shot first-frame retry.
    /// Callers drop the previous `self.system` first so hardware sessions are freed before opening.
    fn reopen_active(&mut self) -> Option<Box<dyn Decoder>> {
        #[cfg(test)]
        if let Some(reopen) = &mut self.reopen_test {
            let mut decoder = reopen().ok()?;
            if let Some(later) = &self.later {
                decoder.deliver(Later::clone(later));
            }
            decoder.start();
            return Some(decoder);
        }
        let kind = self.active_kind?;
        let mut decoder = open(kind, self.codec, self.gpu).ok()?;
        if let Some(later) = &self.later {
            decoder.deliver(Later::clone(later));
        }
        decoder.start();
        Some(decoder)
    }

    /// Whether it decodes with one of the system's decoders, and not with openh264.
    #[must_use]
    pub const fn on_system(&self) -> bool {
        self.system.is_some()
    }

    /// What is wrong with what a decoder answered to a frame, if anything is.
    fn wrong(
        &self,
        answer: &Result<Option<Picture>, String>,
        name: &str,
        pending: bool,
    ) -> Option<String> {
        match answer {
            Ok(None) if pending => None,
            Ok(Some(picture)) => {
                let shape = self.shape?;
                ((picture.width, picture.height) != (shape.width, shape.height)).then(|| {
                    format!(
                        "{name} gave {}x{} for {}x{}",
                        picture.width, picture.height, shape.width, shape.height
                    )
                })
            }
            Ok(None) => Some(format!("{name} gave no picture")),
            Err(why) => Some(why.clone()),
        }
    }

    fn software(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        let answer = self.software.decode(frame);
        self.ranged(answer)
    }

    /// The answer, whose picture knows the stream's range.
    fn ranged(
        &self,
        mut answer: Result<Option<Picture>, String>,
    ) -> Result<Option<Picture>, String> {
        if let (Ok(Some(picture)), Some(shape)) = (&mut answer, self.shape) {
            picture.full_range = shape.full_range;
        }
        answer
    }
}

impl Decoder for Auto {
    fn start(&mut self) {
        self.opened = true;
        self.active_kind = None;
        self.decoded_any = false;
        self.retried_first = false;
        let codec = encoder_named(self.codec.name());
        let mut why = Vec::new();
        for &kind in &self.kinds {
            match open(kind, self.codec, self.gpu) {
                Ok(mut decoder) => {
                    if let Some(later) = &self.later {
                        decoder.deliver(Later::clone(later));
                    }
                    decoder.start();
                    eprintln!("[stream] decoding {codec} with {}", decoder.name());
                    self.system = Some(decoder);
                    self.active_kind = Some(kind);
                    return;
                }
                Err(e) => why.push(e),
            }
        }
        if self.codec != Codec::H264 {
            self.refused = true;
            eprintln!("[stream] nothing decodes {codec} here: {}", why.join("; "));
        } else if !why.is_empty() {
            eprintln!("[stream] decoding H.264 with openh264: {}", why.join("; "));
        }
    }

    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        let codec = frame.header.codec;
        if codec != self.codec {
            if !frame.header.key {
                self.started_over = true;
                return Err(format!("{} starts with a key frame", codec.name()));
            }
            (self.codec, self.opened, self.refused) = (codec, false, false);
            (self.system, self.active_kind, self.shape, self.missed, self.lost) =
                (None, None, None, 0, (0, 0));
            (self.decoded_any, self.retried_first) = (false, false);
        }
        if frame.header.key
            && let Some(shape) = Shape::find(codec, frame.data())
        {
            let previous = self.shape.replace(shape);
            if previous != Some(shape) {
                if self.refused {
                    // What it refused was another picture.
                    (self.opened, self.missed, self.lost) = (false, 0, (0, 0));
                }
                self.refused = shape.full_color;
                if self.refused {
                    eprintln!(
                        "[stream] nothing decodes {} at 4:4:4 here",
                        encoder_named(codec.name())
                    );
                    (self.system, self.active_kind, self.opened) = (None, None, false);
                } else if self.active_kind == Some(Kind::MediaFoundation)
                    && previous.is_some_and(|p| (p.width, p.height) != (shape.width, shape.height))
                {
                    // Windows' system decoder is opened per size; reopen cleanly on resize.
                    (self.system, self.active_kind, self.opened) = (None, None, false);
                }
            }
        }
        if !self.opened && !self.refused {
            self.start();
        }
        // Asking for key frames would bring nothing.
        if self.refused {
            return Ok(None);
        }
        if codec == Codec::H264 && !h264::nals(frame.data()).any(h264::is_slice) {
            return Ok(None);
        }
        let Some(system) = &mut self.system else { return self.software(frame) };
        let mut answer = system.decode(frame);
        let (mut name, mut pending) = (system.name(), system.pending());
        self.lost.1 += 1;
        // It lost what it had (an app that was in the background): it goes on from a key frame.
        if system.started_over() {
            let again = self.lost.1 < STEADY;
            self.lost = (if again { self.lost.0 + 1 } else { 1 }, 0);
            self.started_over = true;
        }
        let mut wrong = self.wrong(&answer, name, pending);
        // A system/hardware decoder can transiently reject its very first key frame on a busy
        // host; drop it and give it one fresh session before falling back (Selkies c5e0fac39).
        if wrong.is_some()
            && frame.header.key
            && !self.decoded_any
            && !self.retried_first
            && self.can_reopen()
        {
            self.retried_first = true;
            self.system = None;
            if let Some(mut fresh) = self.reopen_active() {
                answer = fresh.decode(frame);
                (name, pending) = (fresh.name(), fresh.pending());
                wrong = self.wrong(&answer, name, pending);
                self.system = Some(fresh);
            }
        }
        let Some(why) = wrong else {
            self.missed = 0;
            self.decoded_any = true;
            return self.ranged(answer);
        };
        if frame.header.key && codec == Codec::H264 {
            // Where openh264 cannot decode it either, it is the frame that is damaged.
            if let Ok(Some(picture)) = self.software(frame) {
                eprintln!("[stream] {why}; openh264 decodes from this key frame");
                (self.system, self.active_kind) = (None, None);
                self.started_over = false;
                return Ok(Some(picture));
            }
            self.software.reset();
        }
        self.missed += 1;
        let gives_way = self.missed >= PATIENCE || self.lost.0 >= LOSSES;
        if gives_way && codec != Codec::H264 {
            eprintln!("[stream] {why}; nothing else decodes {} here", encoder_named(codec.name()));
            (self.system, self.active_kind, self.refused, self.started_over) =
                (None, None, true, false);
        } else if gives_way {
            eprintln!("[stream] {why}; openh264 decodes from the next key frame");
            (self.system, self.active_kind) = (None, None);
            self.started_over = true;
        }
        Err(why)
    }

    fn reset(&mut self) {
        self.missed = 0;
        self.started_over = false;
        self.shape = None;
        match &mut self.system {
            Some(system) => system.reset(),
            None => self.software.reset(),
        }
    }

    fn started_over(&mut self) -> bool {
        std::mem::take(&mut self.started_over)
    }

    fn deliver(&mut self, to: Later) {
        if let Some(system) = &mut self.system {
            system.deliver(Later::clone(&to));
        }
        self.later = Some(to);
    }

    fn pending(&self) -> bool {
        self.system.as_ref().is_some_and(|system| system.pending())
    }

    fn in_memory(&mut self) {
        self.gpu = false;
        if let Some(system) = &mut self.system {
            system.in_memory();
        }
    }

    fn refused(&self) -> Option<(Codec, bool)> {
        self.refused.then(|| (self.codec, self.shape.is_some_and(|shape| shape.full_color)))
    }

    fn name(&self) -> &'static str {
        match &self.system {
            Some(system) => system.name(),
            None if self.refused => "none",
            None => "openh264",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn the_setting_chooses_the_kinds() {
        assert_eq!(Kind::chosen(None), Kind::platform());
        assert_eq!(Kind::chosen(Some("auto")), Kind::platform());
        assert!(Kind::chosen(Some("off")).is_empty());
        assert!(Kind::chosen(Some("openh264")).is_empty());
        assert_eq!(Kind::chosen(Some(" VAAPI ")), [Kind::Vaapi]);
        assert_eq!(Kind::chosen(Some("cuda")), [Kind::Nvdec]);
        assert_eq!(Kind::chosen(Some("videotoolbox")), [Kind::VideoToolbox]);
        assert_eq!(Kind::chosen(Some("mft")), [Kind::MediaFoundation]);
        assert_eq!(Kind::chosen(Some("mediafoundation")), [Kind::MediaFoundation]);
        assert_eq!(Kind::chosen(Some("mediacodec")), [Kind::MediaCodec]);
    }

    #[test]
    fn no_gpu_decoder_is_openh264() {
        let auto = Auto::trying(&[]).unwrap();
        assert!(!auto.on_system());
        assert_eq!(auto.name(), "openh264");
    }

    /// Frames of a moving picture, coded by openh264 as a stream's server codes them (less the
    /// ones its rate control skips, which a server does not send).
    fn coded(width: usize, height: usize, count: usize) -> Vec<VideoFrame> {
        use openh264::encoder::Encoder;
        use openh264::formats::{RgbSliceU8, YUVBuffer};
        let mut encoder = Encoder::new().unwrap();
        (0..count)
            .filter_map(|at| {
                let rgb: Vec<u8> = (0..width * height)
                    .flat_map(|i| {
                        let (x, y) = (i % width, i / width);
                        [
                            ((x + at * 4) % 256) as u8,
                            ((y * 2) % 256) as u8,
                            if x < width / 2 { 220 } else { 30 },
                        ]
                    })
                    .collect();
                let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (width, height)));
                let data = encoder.encode(&yuv).unwrap().to_vec();
                if data.is_empty() {
                    return None;
                }
                let mut message = vec![0; VIDEO_HEADER_LEN];
                message.extend_from_slice(&data);
                Some(VideoFrame {
                    header: VideoHeader {
                        codec: Codec::H264,
                        key: at == 0,
                        id: at as u16,
                        stripe_y: 0,
                        width: width as u16,
                        height: height as u16,
                        reference: at.saturating_sub(1) as u16,
                    },
                    message,
                })
            })
            .collect()
    }

    fn rgba(picture: &Picture) -> Vec<u8> {
        let mut out = vec![0; picture.width as usize * picture.height as usize * 4];
        picture.to_rgba(&mut out);
        out
    }

    /// Whatever this machine decodes with, every frame gives its picture, and nothing starts over.
    #[test]
    fn auto_decodes_every_frame_on_what_there_is() {
        let frames = coded(160, 96, 4);
        let mut auto = Auto::trying(Kind::platform()).unwrap();
        auto.start();
        for frame in &frames {
            assert!(auto.decode(frame).unwrap().is_some(), "{}", auto.name());
        }
        assert!(!auto.started_over());
        auto.reset();
        assert!(auto.decode(&frames[0]).unwrap().is_some(), "{} after a reset", auto.name());
    }

    fn key(codec: Codec, id: u16) -> VideoFrame {
        let mut message = vec![0; VIDEO_HEADER_LEN];
        message.extend_from_slice(sample(codec));
        let (width, height) = (320, 192);
        VideoFrame {
            header: VideoHeader { codec, key: true, id, stripe_y: 0, width, height, reference: id },
            message,
        }
    }

    /// The stream goes from codec to codec, as a host changes its encoder: each that this machine
    /// decodes has its picture at the first key frame, and the others are refused, with no key
    /// frame asked for. H.264 is there again after each.
    #[test]
    fn a_stream_changes_its_codec() {
        let there = decodes();
        let h264 = coded(160, 96, 1);
        let mut auto = Auto::trying(&Kind::chosen(None)).unwrap();
        for (at, codec) in [Codec::H265, Codec::Av1, Codec::Vp9].into_iter().enumerate() {
            let encoder = encoder_named(codec.name());
            let mut late = key(codec, at as u16);
            late.header.key = false;
            assert!(auto.decode(&late).is_err() && auto.started_over(), "it needs a key frame");
            let picture = auto.decode(&key(codec, at as u16)).unwrap();
            assert_eq!(picture.is_some(), there.plays(encoder), "{encoder}");
            assert_eq!(
                auto.refused(),
                (!there.plays(encoder)).then_some((codec, false)),
                "{encoder}"
            );
            assert!(!auto.started_over());
            assert!(auto.decode(&h264[0]).unwrap().is_some(), "H.264 after {encoder}");
            assert_eq!(auto.refused(), None);
        }
        eprintln!("this machine decodes {:?}", there.encoders());
    }

    /// A decoder of a codec that nothing else decodes stops: that is said, and no key frames are
    /// asked for over and over.
    #[test]
    fn a_codec_that_stops_decoding_is_refused() {
        let mut auto = watching(|_| Err("the driver is gone".into()));
        auto.codec = Codec::H265;
        for _ in 0..PATIENCE {
            assert_eq!(auto.refused(), None);
            assert!(auto.decode(&key(Codec::H265, 0)).is_err());
        }
        assert_eq!((auto.refused(), auto.name()), (Some((Codec::H265, false)), "none"));
        assert!(auto.decode(&key(Codec::H265, 1)).unwrap().is_none() && !auto.started_over());
    }

    /// A stream at 4:4:4 is refused as that, and the codec is there again at 4:2:0.
    #[test]
    fn full_color_is_refused_until_it_is_off() {
        // A VP9 key frame of profile 1, 320x192, up to its size.
        let full = [0xa0, 0x49, 0x83, 0x42, 0x20, 0x04, 0xfc, 0x0b, 0xf0];
        let mut frame = key(Codec::Vp9, 0);
        frame.message.truncate(VIDEO_HEADER_LEN);
        frame.message.extend_from_slice(&full);
        let mut auto = Auto::trying(&Kind::chosen(None)).unwrap();
        assert!(auto.decode(&frame).unwrap().is_none() && !auto.started_over());
        assert_eq!(auto.refused(), Some((Codec::Vp9, true)));
        let there = decodes().plays("VP9");
        assert_eq!(auto.decode(&key(Codec::Vp9, 1)).unwrap().is_some(), there);
        assert_eq!(auto.refused(), (!there).then_some((Codec::Vp9, false)));
    }

    /// Each GPU decoder this machine has gives the pictures openh264 gives. One that does not
    /// open here (no FFmpeg, no such GPU) is passed over, and says so.
    #[test]
    fn the_gpu_decodes_what_openh264_decodes() {
        let (width, height) = (320, 184);
        let frames = coded(width, height, 12);
        for kind in Kind::ALL {
            let mut hardware = match open(kind, Codec::H264, false) {
                Ok(decoder) => decoder,
                Err(why) => {
                    eprintln!("{}: not tried: {why}", kind.name());
                    continue;
                }
            };
            let mut software = OpenH264::new().unwrap();
            let mut compared = 0;
            let (mut on_gpu, mut on_cpu) = (Duration::ZERO, Duration::ZERO);
            for frame in &frames {
                let started = Instant::now();
                let gpu = hardware.decode(frame).unwrap();
                on_gpu += started.elapsed();
                let started = Instant::now();
                let cpu = software.decode(frame).unwrap();
                on_cpu += started.elapsed();
                let (Some(gpu), Some(cpu)) = (gpu, cpu) else { continue };
                assert_eq!((gpu.width, gpu.height), (width as u32, height as u32));
                let (a, b) = (rgba(&gpu), rgba(&cpu));
                let off = a.iter().zip(&b).map(|(x, y)| u64::from(x.abs_diff(*y))).sum::<u64>();
                let mean = off as f64 / a.len() as f64;
                assert!(mean < 0.5, "{} differs from openh264 by {mean} a byte", kind.name());
                compared += 1;
            }
            assert_eq!(compared, frames.len(), "{} gave a picture for every frame", kind.name());
            eprintln!(
                "{}: {compared} pictures as openh264 decodes them, in {:?} against {:?}",
                kind.name(),
                on_gpu / compared as u32,
                on_cpu / compared as u32
            );
        }
    }

    type Answer = Result<Option<Picture>, String>;

    /// A decoder that does as it is told, in place of the system's.
    struct Fake {
        does: Box<dyn FnMut(&VideoFrame) -> Answer + Send>,
        lost: bool,
    }

    impl Decoder for Fake {
        fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
            (self.does)(frame)
        }

        fn started_over(&mut self) -> bool {
            std::mem::take(&mut self.lost)
        }

        fn name(&self) -> &'static str {
            "fake"
        }
    }

    fn watching(does: impl FnMut(&VideoFrame) -> Answer + Send + 'static) -> Auto {
        Auto::watching(Box::new(Fake { does: Box::new(does), lost: false })).unwrap()
    }

    /// A picture of this size, with nothing on it.
    fn blank(width: u32, height: u32) -> Picture {
        Picture { width, height, ..Picture::default() }
    }

    /// The system's decoder fails on the first frame, says nothing, or gives another size: the
    /// player has the first picture all the same, and nothing is asked for.
    #[test]
    fn a_key_frame_that_the_system_cannot_decode_is_decoded_at_once() {
        let frames = coded(160, 96, 3);
        for answer in
            [|| Err("it decoded on the CPU".to_owned()), || Ok(None), || Ok(Some(blank(160, 112)))]
        {
            let mut auto = watching(move |_| answer());
            for frame in &frames {
                let picture = auto.decode(frame).unwrap().expect("a picture");
                assert_eq!((picture.width, picture.height), (160, 96));
            }
            assert_eq!(auto.name(), "openh264");
            assert!(!auto.started_over(), "no key frame is needed");
        }
    }

    /// It stops in the middle: openh264 takes over from a key frame, which is asked for once.
    #[test]
    fn a_decoder_that_stops_gives_way_and_asks_for_one_key_frame() {
        let frames = coded(160, 96, 8);
        for silent in [false, true] {
            let mut left = 3;
            let mut auto = watching(move |_| {
                left -= 1;
                match (left >= 0, silent) {
                    (true, _) => Ok(Some(blank(160, 96))),
                    (false, true) => Ok(None),
                    (false, false) => Err("the driver is gone".into()),
                }
            });
            let (mut asked, mut shown) = (0, 0);
            for frame in &frames {
                shown += usize::from(matches!(auto.decode(frame), Ok(Some(_))));
                asked += u32::from(auto.started_over());
            }
            assert!(shown >= 3, "what it decoded was shown");
            assert_eq!((asked, auto.name()), (1, "openh264"));
            assert!(auto.decode(&frames[0]).unwrap().is_some(), "the key frame that it asked for");
        }
    }

    /// One frame that fails is no reason to give up the GPU.
    #[test]
    fn one_failure_changes_nothing() {
        let frames = coded(160, 96, 8);
        let mut at = 0;
        let mut auto = watching(move |_| {
            at += 1;
            if at % 3 == 0 { Err("damaged".into()) } else { Ok(Some(blank(160, 96))) }
        });
        let failed = frames.iter().filter(|frame| auto.decode(frame).is_err()).count();
        assert!(failed >= 2);
        assert!(auto.on_system() && !auto.started_over());
    }

    /// One that lost what it had asks for a key frame, and goes on with it.
    #[test]
    fn a_decoder_that_lost_its_session_asks_for_a_key_frame_itself() {
        let frames = coded(160, 96, 2);
        let fake = Fake { does: Box::new(|_| Err("no session".into())), lost: true };
        let mut auto = Auto::watching(Box::new(fake)).unwrap();
        assert!(auto.decode(&frames[1]).is_err());
        assert!(auto.started_over());
        assert!(auto.on_system() && !auto.started_over());
    }

    /// One that is taken away over and over is given up, however well it starts again.
    #[test]
    fn a_decoder_that_keeps_losing_its_session_gives_way() {
        /// Every third frame finds the session gone.
        struct Taken(u32, bool);
        impl Decoder for Taken {
            fn decode(&mut self, _: &VideoFrame) -> Answer {
                self.0 += 1;
                self.1 = self.0.is_multiple_of(3);
                if self.1 { Err("taken".into()) } else { Ok(Some(blank(160, 96))) }
            }

            fn started_over(&mut self) -> bool {
                std::mem::take(&mut self.1)
            }
        }
        let mut frame = coded(160, 96, 1).remove(0);
        frame.header.key = false;
        let mut auto = Auto::watching(Box::new(Taken(0, false))).unwrap();
        let mut asked = 0;
        for _ in 0..20 {
            let _ = auto.decode(&frame);
            asked += u32::from(auto.started_over());
        }
        assert!(!auto.on_system());
        assert_eq!(asked, LOSSES, "a key frame for each time, the last one openh264's");
    }

    /// A decoder whose pictures come later is not at fault for a frame without one, and says itself
    /// when it is.
    #[test]
    fn a_picture_that_is_still_to_come_is_no_fault() {
        /// Gives pictures later, to a point.
        struct Slow {
            to: Option<Later>,
            left: u32,
        }
        impl Decoder for Slow {
            fn decode(&mut self, _: &VideoFrame) -> Answer {
                self.left = self.left.checked_sub(1).ok_or("behind")?;
                let to = self.to.as_ref().expect("where to put it");
                to(blank(160, 96), Duration::from_millis(20));
                Ok(None)
            }

            fn deliver(&mut self, to: Later) {
                self.to = Some(to);
            }

            fn pending(&self) -> bool {
                true
            }
        }
        let mut later = coded(160, 96, 1).remove(0);
        later.header.key = false;
        let mut auto = Auto::watching(Box::new(Slow { to: None, left: 10 })).unwrap();
        let came = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let count = std::sync::Arc::clone(&came);
        auto.deliver(std::sync::Arc::new(move |_, _| {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }));
        for _ in 0..10 {
            assert!(auto.decode(&later).unwrap().is_none());
        }
        assert_eq!(came.load(std::sync::atomic::Ordering::Relaxed), 10);
        assert!(auto.on_system());
        for _ in 0..PATIENCE {
            assert!(auto.decode(&later).is_err());
        }
        assert!(!auto.on_system() && auto.started_over());
    }

    /// A key frame that nothing can decode is the stream's fault, and not the decoder's.
    #[test]
    fn a_damaged_key_frame_is_not_held_against_the_decoder() {
        let mut frames = coded(160, 96, 1);
        let slice = h264::nals(frames[0].data()).find(|nal| h264::is_slice(nal)).unwrap().len();
        let cut = frames[0].message.len() - slice + 3;
        frames[0].message.truncate(cut);
        let mut auto = watching(|_| Err("damaged".into()));
        assert!(auto.decode(&frames[0]).is_err());
        assert!(auto.on_system() && !auto.started_over());
    }

    /// Every decoder that opens here, through a stream that is damaged and changes its size.
    #[test]
    fn a_damaged_stream_and_a_new_size_end_in_pictures() {
        let mut opened: Vec<Auto> = vec![Auto::trying(&[]).unwrap()];
        for kind in Kind::ALL {
            let mut auto = Auto::trying(&[kind]).unwrap();
            auto.start();
            if auto.on_system() {
                opened.push(auto);
            }
        }
        for mut auto in opened {
            let first = auto.name();
            let mut frames = coded(320, 192, 4);
            assert!(auto.decode(&frames[0]).unwrap().is_some(), "{first}");
            // Bytes that are no slice, a slice cut short, and nothing.
            for byte in &mut frames[1].message[VIDEO_HEADER_LEN + 6..] {
                *byte = byte.wrapping_mul(31) ^ 0x5a;
            }
            frames[2].message.truncate(VIDEO_HEADER_LEN + 9);
            frames[3].message.truncate(VIDEO_HEADER_LEN);
            for frame in &frames[1..] {
                eprintln!("{first}: {:?}", auto.decode(frame).map(|p| p.map(|p| p.width)));
            }
            // Larger, smaller, and no multiple of a block, with nothing said ahead of it.
            for (width, height) in [(640, 368), (176, 144), (322, 182)] {
                for frame in &coded(width, height, 3) {
                    let picture = auto.decode(frame).unwrap().expect("a picture");
                    assert_eq!(
                        (picture.width, picture.height),
                        (width as u32, height as u32),
                        "{first}, now {}",
                        auto.name()
                    );
                }
            }
            assert_eq!(auto.name(), first, "it did not have to give way");
        }
    }

    /// A stream that the GPU's driver does not take (a profile that it does not know): FFmpeg would
    /// decode it on the CPU, and openh264 does, from the first frame on.
    #[test]
    fn a_stream_that_the_gpu_does_not_take_has_its_first_picture() {
        let mut frames = coded(160, 96, 3);
        let message = &mut frames[0].message;
        let sps = message.windows(4).position(|w| w == [0, 0, 1, 0x67]).unwrap() + 4;
        // Baseline, and no longer said to be the part of it that every decoder has.
        (message[sps], message[sps + 1]) = (66, 0);
        for kind in [Kind::Nvdec, Kind::Vaapi] {
            let mut auto = Auto::trying(&[kind]).unwrap();
            for frame in &frames {
                assert!(auto.decode(frame).unwrap().is_some());
            }
            assert_eq!(auto.name(), "openh264");
            assert!(!auto.started_over());
        }
    }

    /// A system decoder that fails on its first key frame gets one fresh retry before falling back
    /// to openh264; one that fails twice falls back cleanly on the same key frame.
    #[test]
    fn a_first_key_frame_failure_retries_a_fresh_session_once() {
        let frames = coded(160, 96, 3);
        let opens = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let opens_ok = std::sync::Arc::clone(&opens);
        let mut auto = watching(|_| Err("transient busy failure".into()));
        auto.reopen_test = Some(Box::new(move || {
            opens_ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Box::new(Fake { does: Box::new(|_| Ok(Some(blank(160, 96)))), lost: false }))
        }));
        for frame in &frames {
            let picture = auto.decode(frame).unwrap().expect("a picture");
            assert_eq!((picture.width, picture.height), (160, 96));
        }
        assert_eq!(opens.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(auto.on_system(), "fresh session recovered without falling back to openh264");

        // A decoder that fails on both the initial session and the retry falls back to openh264.
        let opens2 = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let opens_fail = std::sync::Arc::clone(&opens2);
        let mut auto_fail = watching(|_| Err("still failing".into()));
        auto_fail.reopen_test = Some(Box::new(move || {
            opens_fail.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Box::new(Fake { does: Box::new(|_| Err("failed twice".into())), lost: false }))
        }));
        let picture = auto_fail.decode(&frames[0]).unwrap().expect("openh264 fallback picture");
        assert_eq!((picture.width, picture.height), (160, 96));
        assert_eq!(opens2.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(auto_fail.name(), "openh264");
        assert!(!auto_fail.started_over());
    }

    /// A stream of no size, of a codec that is not decoded here, or of nothing gives no picture, and
    /// nothing breaks.
    #[test]
    fn frames_of_nothing_are_answered() {
        let mut auto = Auto::trying(Kind::platform()).unwrap();
        let header = coded(160, 96, 1)[0].header;
        let frame = |codec, data: &[u8]| VideoFrame {
            header: VideoHeader { codec, ..header },
            message: [&[0; VIDEO_HEADER_LEN], data].concat(),
        };
        assert!(!matches!(auto.decode(&frame(Codec::Av1, &[1, 2, 3])), Ok(Some(_))));
        assert!(!matches!(auto.decode(&frame(Codec::H264, &[])), Ok(Some(_))));
        assert!(!matches!(auto.decode(&frame(Codec::H264, &[0, 0, 1])), Ok(Some(_))));
        assert!(!matches!(
            auto.decode(&frame(Codec::H264, &[0, 0, 0, 1, 0x67, 0x42])),
            Ok(Some(_))
        ));
    }
}
