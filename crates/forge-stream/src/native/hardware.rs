//! **The GPU's H.264 decoder**, through the FFmpeg the system has, loaded when the stream starts.
//!
//! FFmpeg's `libavcodec` and `libavutil` are opened at run time (`libloading`), as Firefox and
//! Chromium open them on Linux, so the app neither links them nor ships them: where the system has
//! no FFmpeg, or one whose GPU decoding does not start, the stream decodes on the CPU with openh264
//! ([`Auto`]). Nothing of FFmpeg is built in. The few calls are declared here by hand, from its
//! public API (`avcodec.h`, `hwcontext.h`), and the only field of `AVCodecContext` set directly,
//! `hw_device_ctx`, is found through the option table FFmpeg itself publishes: it is the pointer
//! just before `hwaccel_flags` in every FFmpeg from 4 (`libavcodec` 58) on.
//!
//! The GPU decodes into its own memory; the picture comes back as NV12 (`av_hwframe_transfer_data`)
//! and goes the same way as openh264's from there. Which decoder is tried, in turn:
//!
//! - **Linux and the BSDs:** NVDEC (FFmpeg's `cuda` device), then VAAPI (Intel, AMD, and NVIDIA
//!   through `nvidia-vaapi-driver`).
//! - **Windows:** NVDEC, then D3D11VA, then DXVA2, where FFmpeg's DLLs (`avcodec-61.dll` and so
//!   on) are on the DLL search path.
//! - **macOS:** VideoToolbox, where FFmpeg is installed (Homebrew or MacPorts).
//! - **Elsewhere** (Android): none; openh264.
//!
//! `EMUFORGE_HWDEC` chooses: `off` (or `software`, `openh264`) for openh264 alone, or one of
//! `nvdec`, `vaapi`, `d3d11va`, `dxva2`, `videotoolbox` for that one alone; unset or `auto` for the
//! list above.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use super::{Chroma, Decoder, OpenH264, Picture};
use crate::selkies::VideoFrame;
use crate::selkies::wire::Codec;

/// A GPU's decoder (or built-in OS hardware decoder) that [`Auto`] can try.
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
    /// Apple's VideoToolbox (built-in frameworks on macOS and iOS; FFmpeg fallback on macOS).
    VideoToolbox,
    /// Windows Media Foundation H.264 decoder MFT (built-in `mfplat.dll`).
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

    /// The ones this platform tries, in turn.
    #[must_use]
    pub fn platform() -> &'static [Self] {
        if cfg!(target_os = "android") {
            &[Self::MediaCodec]
        } else if cfg!(target_os = "windows") {
            &[Self::MediaFoundation, Self::Nvdec, Self::D3d11va, Self::Dxva2]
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
    const fn device(self) -> &'static [u8] {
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
    const fn format(self) -> &'static [u8] {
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

// FFmpeg's error codes: AVERROR(EAGAIN), whose errno differs on Apple's and the BSDs' systems, and
// AVERROR_EOF (FFERRTAG('E', 'O', 'F', ' ')).
#[cfg(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const AGAIN: c_int = -35;
#[cfg(not(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
const AGAIN: c_int = -11;
const END: c_int = -0x2046_4F45;
/// `AV_LOG_FATAL`: FFmpeg says nothing of a device it could not open; the stream says what it uses.
const LOG_FATAL: c_int = 8;

type Ptr = *mut c_void;

/// The start of `AVPacket`, the same in every FFmpeg since 1.
#[repr(C)]
#[allow(dead_code)]
struct PacketHead {
    buf: Ptr,
    pts: i64,
    dts: i64,
    data: *mut u8,
    size: c_int,
}

/// The start of `AVFrame`, the same in every FFmpeg since 1.
#[repr(C)]
#[allow(dead_code)]
struct FrameHead {
    data: [*mut u8; 8],
    linesize: [c_int; 8],
    extended_data: *mut *mut u8,
    width: c_int,
    height: c_int,
    nb_samples: c_int,
    format: c_int,
}

/// The start of `AVOption`.
#[repr(C)]
#[allow(dead_code)]
struct OptionHead {
    name: *const c_char,
    help: *const c_char,
    offset: c_int,
}

/// The calls of FFmpeg's that decoding takes.
struct Ffmpeg {
    find_decoder_by_name: unsafe extern "C" fn(*const c_char) -> *const c_void,
    alloc_context3: unsafe extern "C" fn(*const c_void) -> Ptr,
    open2: unsafe extern "C" fn(Ptr, *const c_void, *mut Ptr) -> c_int,
    free_context: unsafe extern "C" fn(*mut Ptr),
    send_packet: unsafe extern "C" fn(Ptr, Ptr) -> c_int,
    receive_frame: unsafe extern "C" fn(Ptr, Ptr) -> c_int,
    flush_buffers: unsafe extern "C" fn(Ptr),
    packet_alloc: unsafe extern "C" fn() -> Ptr,
    packet_free: unsafe extern "C" fn(*mut Ptr),
    frame_alloc: unsafe extern "C" fn() -> Ptr,
    frame_free: unsafe extern "C" fn(*mut Ptr),
    frame_unref: unsafe extern "C" fn(Ptr),
    hwdevice_find_type_by_name: unsafe extern "C" fn(*const c_char) -> c_int,
    hwdevice_ctx_create: unsafe extern "C" fn(*mut Ptr, c_int, *const c_char, Ptr, c_int) -> c_int,
    buffer_ref: unsafe extern "C" fn(Ptr) -> Ptr,
    buffer_unref: unsafe extern "C" fn(*mut Ptr),
    hwframe_transfer_data: unsafe extern "C" fn(Ptr, Ptr, c_int) -> c_int,
    get_pix_fmt: unsafe extern "C" fn(*const c_char) -> c_int,
    opt_set: unsafe extern "C" fn(Ptr, *const c_char, *const c_char, c_int) -> c_int,
    opt_find:
        unsafe extern "C" fn(Ptr, *const c_char, *const c_char, c_int, c_int) -> *const c_void,
    /// Which FFmpeg: `libavcodec`'s major version.
    major: u32,
    // Last, so that they close after the calls above are gone.
    _avcodec: libloading::Library,
    _avutil: libloading::Library,
}

/// `libavcodec`'s major versions with `libavutil`'s that go with them: FFmpeg 8 down to 4.
const MAJORS: [(u32, u32); 5] = [(62, 60), (61, 59), (60, 58), (59, 57), (58, 56)];

fn library_names(lib: &str, major: u32) -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec![format!("{lib}-{major}.dll")]
    } else if cfg!(target_vendor = "apple") {
        ["", "/opt/homebrew/lib/", "/usr/local/lib/", "/opt/local/lib/"]
            .iter()
            .map(|dir| format!("{dir}lib{lib}.{major}.dylib"))
            .collect()
    } else {
        vec![format!("lib{lib}.so.{major}")]
    }
}

fn open_library(lib: &str, major: u32) -> Option<libloading::Library> {
    library_names(lib, major).into_iter().find_map(|name| {
        // SAFETY: FFmpeg's libraries run no code of ours as they load.
        unsafe { libloading::Library::new(name) }.ok()
    })
}

impl Ffmpeg {
    fn load() -> Result<Self, String> {
        for (codec_major, util_major) in MAJORS {
            let Some(avutil) = open_library("avutil", util_major) else { continue };
            let Some(avcodec) = open_library("avcodec", codec_major) else { continue };
            return Self::bind(avcodec, avutil, codec_major);
        }
        Err("no FFmpeg (libavcodec 58 to 62) on this system".into())
    }

    fn bind(
        avcodec: libloading::Library,
        avutil: libloading::Library,
        major: u32,
    ) -> Result<Self, String> {
        macro_rules! get {
            ($lib:expr, $name:literal) => {
                // SAFETY: the symbol is FFmpeg's, of the signature declared for it in `Ffmpeg`,
                // and the library stays open as long as the pointer (both are in `Ffmpeg`).
                *unsafe { $lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("FFmpeg has no {}: {e}", $name))?
            };
        }
        let log_set_level: unsafe extern "C" fn(c_int) = get!(avutil, "av_log_set_level");
        // SAFETY: av_log_set_level only sets a level.
        unsafe { log_set_level(LOG_FATAL) };
        Ok(Self {
            find_decoder_by_name: get!(avcodec, "avcodec_find_decoder_by_name"),
            alloc_context3: get!(avcodec, "avcodec_alloc_context3"),
            open2: get!(avcodec, "avcodec_open2"),
            free_context: get!(avcodec, "avcodec_free_context"),
            send_packet: get!(avcodec, "avcodec_send_packet"),
            receive_frame: get!(avcodec, "avcodec_receive_frame"),
            flush_buffers: get!(avcodec, "avcodec_flush_buffers"),
            packet_alloc: get!(avcodec, "av_packet_alloc"),
            packet_free: get!(avcodec, "av_packet_free"),
            frame_alloc: get!(avutil, "av_frame_alloc"),
            frame_free: get!(avutil, "av_frame_free"),
            frame_unref: get!(avutil, "av_frame_unref"),
            hwdevice_find_type_by_name: get!(avutil, "av_hwdevice_find_type_by_name"),
            hwdevice_ctx_create: get!(avutil, "av_hwdevice_ctx_create"),
            buffer_ref: get!(avutil, "av_buffer_ref"),
            buffer_unref: get!(avutil, "av_buffer_unref"),
            hwframe_transfer_data: get!(avutil, "av_hwframe_transfer_data"),
            get_pix_fmt: get!(avutil, "av_get_pix_fmt"),
            opt_set: get!(avutil, "av_opt_set"),
            opt_find: get!(avutil, "av_opt_find"),
            major,
            _avcodec: avcodec,
            _avutil: avutil,
        })
    }
}

/// FFmpeg, opened once for the app's life.
fn ffmpeg() -> Result<&'static Ffmpeg, String> {
    static FFMPEG: OnceLock<Result<Ffmpeg, String>> = OnceLock::new();
    FFMPEG.get_or_init(Ffmpeg::load).as_ref().map_err(Clone::clone)
}

fn name(bytes: &[u8]) -> *const c_char {
    bytes.as_ptr().cast()
}

/// **H.264 on the GPU**, through FFmpeg's decoder with a hardware device.
pub struct Hardware {
    ff: &'static Ffmpeg,
    kind: Kind,
    context: Ptr,
    packet: Ptr,
    frame: Ptr,
    transfer: Ptr,
    device: Ptr,
    gpu_format: c_int,
    nv12: c_int,
    yuv420p: [c_int; 2],
    /// It cannot decode on the GPU at all (its pictures came on the CPU, or would not come back
    /// from the GPU): [`Auto`] gives way to openh264 at once.
    broken: bool,
}

// SAFETY: FFmpeg's decoder, its frames and its device are used from one thread at a time, which
// `&mut self` ensures; FFmpeg allows a context to move between threads.
unsafe impl Send for Hardware {}

impl Hardware {
    /// A decoder on this kind of GPU.
    ///
    /// # Errors
    /// The system has no FFmpeg, or FFmpeg cannot open this kind of device.
    pub fn open(kind: Kind) -> Result<Self, String> {
        let ff = ffmpeg()?;
        let mut this = Self {
            ff,
            kind,
            context: ptr::null_mut(),
            packet: ptr::null_mut(),
            frame: ptr::null_mut(),
            transfer: ptr::null_mut(),
            device: ptr::null_mut(),
            gpu_format: -1,
            nv12: -1,
            yuv420p: [-1; 2],
            broken: false,
        };
        // SAFETY: each call is FFmpeg's public API with the arguments it documents; what it
        // allocates is freed in `Drop`, which takes null pointers too.
        unsafe {
            let device_type = (ff.hwdevice_find_type_by_name)(name(kind.device()));
            this.gpu_format = (ff.get_pix_fmt)(name(kind.format()));
            this.nv12 = (ff.get_pix_fmt)(name(b"nv12\0"));
            this.yuv420p =
                [(ff.get_pix_fmt)(name(b"yuv420p\0")), (ff.get_pix_fmt)(name(b"yuvj420p\0"))];
            if device_type <= 0 || this.gpu_format < 0 || this.nv12 < 0 {
                return Err(format!("this FFmpeg has no {}", kind.name()));
            }
            let made = (ff.hwdevice_ctx_create)(
                &raw mut this.device,
                device_type,
                ptr::null(),
                ptr::null_mut(),
                0,
            );
            if made < 0 || this.device.is_null() {
                return Err(format!("no {} device ({made})", kind.name()));
            }
            let codec = (ff.find_decoder_by_name)(name(b"h264\0"));
            if codec.is_null() {
                return Err("this FFmpeg has no H.264 decoder".into());
            }
            this.context = (ff.alloc_context3)(codec);
            if this.context.is_null() {
                return Err("FFmpeg's decoder did not start".into());
            }
            // A picture for every frame as it comes, as the stream is played: no frame threads.
            (ff.opt_set)(this.context, name(b"threads\0"), name(b"1\0"), 0);
            (ff.opt_set)(this.context, name(b"flags\0"), name(b"+low_delay\0"), 0);
            let slot = this.device_slot()?;
            *slot = (ff.buffer_ref)(this.device);
            if (*slot).is_null() {
                return Err("FFmpeg's device would not attach".into());
            }
            let opened = (ff.open2)(this.context, codec, ptr::null_mut());
            if opened < 0 {
                return Err(format!("FFmpeg's decoder did not open on {} ({opened})", kind.name()));
            }
            this.packet = (ff.packet_alloc)();
            this.frame = (ff.frame_alloc)();
            this.transfer = (ff.frame_alloc)();
            if this.packet.is_null() || this.frame.is_null() || this.transfer.is_null() {
                return Err("out of memory for FFmpeg's frames".into());
            }
        }
        Ok(this)
    }

    /// The first of these kinds that opens, with why each did not.
    ///
    /// # Errors
    /// None of them opened.
    pub fn first(kinds: &[Kind]) -> Result<Self, String> {
        let mut why = Vec::new();
        for &kind in kinds {
            match Self::open(kind) {
                Ok(hardware) => return Ok(hardware),
                Err(e) => why.push(e),
            }
        }
        Err(if why.is_empty() { "no GPU decoder to try".into() } else { why.join("; ") })
    }

    /// The kind it decodes on.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// `AVCodecContext.hw_device_ctx`: the pointer just before `hwaccel_flags`, whose place
    /// FFmpeg's own option table gives, in every FFmpeg from 4 on.
    ///
    /// # Safety
    /// `self.context` is an `AVCodecContext` that is not open yet.
    unsafe fn device_slot(&self) -> Result<*mut Ptr, String> {
        // SAFETY: av_opt_find reads the context's class; its answer is an AVOption, whose start
        // is `OptionHead`.
        let option = unsafe {
            (self.ff.opt_find)(self.context, name(b"hwaccel_flags\0"), ptr::null(), 0, 0)
        };
        if option.is_null() {
            return Err(format!("FFmpeg {} has no hwaccel_flags", self.ff.major));
        }
        // SAFETY: as above.
        let flags_at = unsafe { (*option.cast::<OptionHead>()).offset };
        let pointer = std::mem::size_of::<Ptr>();
        let at = usize::try_from(flags_at).unwrap_or(0).wrapping_sub(pointer);
        if at == 0 || at > 1 << 16 || at % std::mem::align_of::<Ptr>() != 0 {
            return Err(format!("FFmpeg {}'s hw_device_ctx is not where it was", self.ff.major));
        }
        // SAFETY: `at` is inside the context, before hwaccel_flags, and aligned for a pointer.
        let slot = unsafe { self.context.cast::<u8>().add(at).cast::<Ptr>() };
        // SAFETY: as above; a context not opened yet has no device.
        if unsafe { !(*slot).is_null() } {
            return Err(format!("FFmpeg {}'s hw_device_ctx is not where it was", self.ff.major));
        }
        Ok(slot)
    }

    /// The picture in `self.frame`, brought back from the GPU.
    ///
    /// # Safety
    /// `self.frame` holds a frame FFmpeg's decoder gave.
    unsafe fn picture(&mut self) -> Result<Picture, String> {
        let ff = self.ff;
        // SAFETY: an AVFrame starts with `FrameHead`.
        let gpu = unsafe { &*self.frame.cast::<FrameHead>() };
        if gpu.format != self.gpu_format {
            self.broken = true;
            return Err(format!("{} decoded on the CPU, not the GPU", self.kind.name()));
        }
        let (width, height) = (gpu.width, gpu.height);
        // SAFETY: both are FFmpeg's frames; the transfer allocates the CPU's copy.
        let moved = unsafe {
            (ff.frame_unref)(self.transfer);
            (ff.hwframe_transfer_data)(self.transfer, self.frame, 0)
        };
        if moved < 0 {
            self.broken = true;
            return Err(format!(
                "the picture did not come back from {} ({moved})",
                self.kind.name()
            ));
        }
        // SAFETY: as above.
        let cpu = unsafe { &*self.transfer.cast::<FrameHead>() };
        let chroma = if cpu.format == self.nv12 {
            Chroma::Interleaved
        } else if self.yuv420p.contains(&cpu.format) {
            Chroma::Planar
        } else {
            self.broken = true;
            return Err(format!("{} gave pixel format {}", self.kind.name(), cpu.format));
        };
        let (Ok(w), Ok(h)) = (usize::try_from(width), usize::try_from(height)) else {
            return Err("a picture of no size".into());
        };
        if w == 0 || h == 0 || cpu.width < width || cpu.height < height {
            return Err("a picture of no size".into());
        }
        let chroma_rows = h.div_ceil(2);
        let plane = |at: usize, rows: usize, least: usize| -> Result<(Vec<u8>, usize), String> {
            let stride = usize::try_from(cpu.linesize[at]).unwrap_or(0);
            if stride < least || cpu.data[at].is_null() {
                return Err(format!("{} gave a plane of {stride} bytes a row", self.kind.name()));
            }
            // SAFETY: FFmpeg's frame has `stride` bytes for each of its rows, and at least `rows`
            // rows, as its height is at least the picture's.
            let bytes = unsafe { std::slice::from_raw_parts(cpu.data[at], stride * rows) };
            Ok((bytes.to_vec(), stride))
        };
        let (y, y_stride) = plane(0, h, w)?;
        let picture = match chroma {
            Chroma::Interleaved => {
                let (u, uv_stride) = plane(1, chroma_rows, w.div_ceil(2) * 2)?;
                Picture { y, u, v: Vec::new(), y_stride, uv_stride, chroma, ..Picture::default() }
            }
            Chroma::Planar => {
                let (u, uv_stride) = plane(1, chroma_rows, w.div_ceil(2))?;
                let (v, _) = plane(2, chroma_rows, uv_stride)?;
                Picture { y, u, v, y_stride, uv_stride, chroma, ..Picture::default() }
            }
        };
        Ok(Picture { width: width as u32, height: height as u32, ..picture })
    }

    /// Takes every picture the decoder has ready, keeping the last.
    fn drain(&mut self, last: &mut Option<Picture>) -> Result<(), String> {
        loop {
            // SAFETY: both are FFmpeg's, allocated in `open`.
            let got = unsafe { (self.ff.receive_frame)(self.context, self.frame) };
            if got == AGAIN || got == END {
                return Ok(());
            }
            if got < 0 {
                return Err(format!("{} could not decode the frame ({got})", self.kind.name()));
            }
            // SAFETY: the decoder just gave this frame.
            let picture = unsafe { self.picture() };
            // SAFETY: as above.
            unsafe { (self.ff.frame_unref)(self.frame) };
            *last = Some(picture?);
        }
    }

    fn send(&mut self, data: &[u8]) -> c_int {
        let Ok(size) = c_int::try_from(data.len()) else { return -22 };
        // SAFETY: an AVPacket starts with `PacketHead`. The packet holds no buffer of its own, so
        // FFmpeg copies the data before avcodec_send_packet returns; the pointer is cleared after.
        unsafe {
            let head = &mut *self.packet.cast::<PacketHead>();
            head.data = data.as_ptr().cast_mut();
            head.size = size;
            let sent = (self.ff.send_packet)(self.context, self.packet);
            let head = &mut *self.packet.cast::<PacketHead>();
            head.data = ptr::null_mut();
            head.size = 0;
            sent
        }
    }
}

impl Decoder for Hardware {
    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        if frame.header.codec != Codec::H264 {
            return Err(format!("{} is not decoded here", frame.header.codec.name()));
        }
        let mut last = None;
        if frame.data().is_empty() {
            // FFmpeg takes an empty packet with data as a mistake (and one without as the end).
            return Ok(None);
        }
        let mut sent = self.send(frame.data());
        if sent == AGAIN {
            self.drain(&mut last)?;
            sent = self.send(frame.data());
        }
        if sent < 0 {
            return Err(format!("{} could not take the frame ({sent})", self.kind.name()));
        }
        self.drain(&mut last)?;
        Ok(last)
    }

    fn reset(&mut self) {
        // SAFETY: an open decoder.
        unsafe { (self.ff.flush_buffers)(self.context) };
    }

    fn name(&self) -> &'static str {
        self.kind.name()
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        // SAFETY: each is FFmpeg's or null, and each free takes null; the context drops its own
        // reference to the device.
        unsafe {
            (self.ff.frame_free)(&raw mut self.transfer);
            (self.ff.frame_free)(&raw mut self.frame);
            (self.ff.packet_free)(&raw mut self.packet);
            (self.ff.free_context)(&raw mut self.context);
            (self.ff.buffer_unref)(&raw mut self.device);
        }
    }
}

/// Failures in a row after which the GPU's decoder gives way to openh264, where none was a sign
/// that it cannot decode at all.
const FAILURES: u32 = 3;

enum Inner {
    #[allow(dead_code)]
    Native(Box<dyn Decoder>),
    Hardware(Hardware),
    Software(OpenH264),
}

fn open_any(kind: Kind) -> Result<Inner, String> {
    match kind {
        #[cfg(target_vendor = "apple")]
        Kind::VideoToolbox => match super::videotoolbox::VideoToolbox::new() {
            Ok(vt) => Ok(Inner::Native(Box::new(vt))),
            #[cfg(target_os = "macos")]
            Err(why) => {
                Hardware::open(kind).map(Inner::Hardware).map_err(|ff| format!("{why}; {ff}"))
            }
            #[cfg(not(target_os = "macos"))]
            Err(why) => Err(why),
        },
        #[cfg(target_os = "windows")]
        Kind::MediaFoundation => {
            super::mediafoundation::MediaFoundation::new().map(|mf| Inner::Native(Box::new(mf)))
        }
        #[cfg(target_os = "android")]
        Kind::MediaCodec => {
            super::mediacodec::MediaCodec::new().map(|mc| Inner::Native(Box::new(mc)))
        }
        #[cfg(not(target_os = "windows"))]
        Kind::MediaFoundation => Err(format!("{} is not built on this platform", kind.name())),
        #[cfg(not(target_os = "android"))]
        Kind::MediaCodec => Err(format!("{} is not built on this platform", kind.name())),
        _ => Hardware::open(kind).map(Inner::Hardware),
    }
}

fn first_any(kinds: &[Kind]) -> Result<Inner, String> {
    let mut why = Vec::new();
    for &kind in kinds {
        match open_any(kind) {
            Ok(inner) => return Ok(inner),
            Err(e) => why.push(e),
        }
    }
    Err(if why.is_empty() { "no GPU decoder to try".into() } else { why.join("; ") })
}

/// **The decoder to use**: the platform's built-in hardware decoder or FFmpeg GPU decoder
/// ([`Kind::platform`], or the one `EMUFORGE_HWDEC` names), else openh264 on the CPU. A hardware
/// decoder that decodes on the CPU after all, or fails [`FAILURES`] frames in a row, gives way to
/// openh264 for the rest of the stream, which then asks for a key frame
/// ([`Decoder::started_over`]).
pub struct Auto {
    inner: Inner,
    failures: u32,
    started_over: bool,
}

impl Auto {
    /// The GPU's decoder that `EMUFORGE_HWDEC` chooses (by default the platform's first that
    /// opens), else openh264.
    ///
    /// # Errors
    /// Not even openh264 started.
    pub fn new() -> Result<Self, String> {
        Self::trying(&Kind::chosen(std::env::var("EMUFORGE_HWDEC").ok().as_deref()))
    }

    /// The first of these GPU decoders that opens, else openh264.
    ///
    /// # Errors
    /// Not even openh264 started.
    pub fn trying(kinds: &[Kind]) -> Result<Self, String> {
        let inner = if kinds.is_empty() {
            Inner::Software(OpenH264::new()?)
        } else {
            match first_any(kinds) {
                Ok(found) => {
                    let label = match &found {
                        Inner::Native(d) => d.name(),
                        Inner::Hardware(h) => h.name(),
                        Inner::Software(s) => s.name(),
                    };
                    eprintln!("[stream] decoding H.264 on the GPU: {label}");
                    found
                }
                Err(why) => {
                    eprintln!("[stream] decoding H.264 with openh264: {why}");
                    Inner::Software(OpenH264::new()?)
                }
            }
        };
        Ok(Self { inner, failures: 0, started_over: false })
    }

    /// Whether it decodes on a GPU.
    #[must_use]
    pub const fn on_gpu(&self) -> bool {
        !matches!(self.inner, Inner::Software(_))
    }

    fn give_way(&mut self, why: &str) {
        match OpenH264::new() {
            Ok(software) => {
                eprintln!("[stream] {why}; decoding with openh264 from the next key frame");
                self.inner = Inner::Software(software);
                self.started_over = true;
            }
            Err(e) => eprintln!("[stream] {why}, and openh264 did not start: {e}"),
        }
    }
}

impl Decoder for Auto {
    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        let (result, broken) = match &mut self.inner {
            Inner::Software(software) => return software.decode(frame),
            Inner::Native(native) => (native.decode(frame), false),
            Inner::Hardware(hardware) => (hardware.decode(frame), hardware.broken),
        };
        match result {
            Ok(picture) => {
                self.failures = 0;
                Ok(picture)
            }
            Err(why) => {
                self.failures += 1;
                if broken || self.failures >= FAILURES {
                    self.give_way(&why);
                }
                Err(why)
            }
        }
    }

    fn reset(&mut self) {
        self.failures = 0;
        match &mut self.inner {
            Inner::Native(native) => native.reset(),
            Inner::Hardware(hardware) => hardware.reset(),
            Inner::Software(software) => software.reset(),
        }
    }

    fn started_over(&mut self) -> bool {
        std::mem::take(&mut self.started_over)
    }

    fn name(&self) -> &'static str {
        match &self.inner {
            Inner::Native(native) => native.name(),
            Inner::Hardware(hardware) => hardware.name(),
            Inner::Software(software) => software.name(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selkies::wire::{VIDEO_HEADER_LEN, VideoHeader};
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
        assert!(!auto.on_gpu());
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

    /// Whatever this machine decodes on, every frame gives its picture, and nothing starts over.
    #[test]
    fn auto_decodes_every_frame_on_what_there_is() {
        let frames = coded(160, 96, 4);
        let mut auto = Auto::trying(Kind::platform()).unwrap();
        for frame in &frames {
            assert!(auto.decode(frame).unwrap().is_some(), "{}", auto.name());
        }
        assert!(!auto.started_over());
        auto.reset();
        assert!(auto.decode(&frames[0]).unwrap().is_some(), "{} after a reset", auto.name());
    }

    /// Each GPU decoder this machine has gives the pictures openh264 gives. One that does not
    /// open here (no FFmpeg, no such GPU) is passed over, and says so.
    #[test]
    fn the_gpu_decodes_what_openh264_decodes() {
        let (width, height) = (320, 184);
        let frames = coded(width, height, 12);
        for &kind in Kind::platform() {
            let mut hardware = match open_any(kind) {
                Ok(Inner::Native(d)) => d,
                Ok(Inner::Hardware(h)) => Box::new(h),
                Ok(Inner::Software(_)) => continue,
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
                assert!(mean < 2.0, "{} differs from openh264 by {mean} a byte", kind.name());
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
}
