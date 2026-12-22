//! **The stream on the GPU through the FFmpeg that the system has**, opened when a stream starts.
//!
//! FFmpeg's `libavcodec` and `libavutil` are opened at run time (`libloading`), as Firefox and
//! Chromium open them on Linux, so the app neither links them nor ships them: where the system has
//! no FFmpeg, or one whose GPU decoding does not start, [`super::Auto`] decodes with openh264.
//! Nothing of FFmpeg is built in. The few calls are declared here by hand, from its public API
//! (`avcodec.h`, `hwcontext.h`), and the only field of `AVCodecContext` set directly,
//! `hw_device_ctx`, is found through the option table FFmpeg itself publishes: it is the pointer
//! just before `hwaccel_flags` in every FFmpeg from 4.0 to 8.0 (`libavcodec` 58 to 62). The starts
//! of `AVFrame`, `AVPacket` and `AVOption` that are read here are the same in all of them too.
//!
//! The GPU decodes into its own memory. On Linux a VAAPI picture stays there for an app that draws it
//! from there ([`super::images`]); any other comes back as NV12 (`av_hwframe_transfer_data`) and
//! goes the same way as openh264's from there.

use std::ffi::{c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use super::auto::Kind;
use super::{Chroma, Decoder, Picture};
use crate::selkies::VideoFrame;
use crate::selkies::wire::Codec;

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
    #[cfg(target_os = "linux")]
    hwframe_map: unsafe extern "C" fn(Ptr, Ptr, c_int) -> c_int,
    hwframe_transfer_data: unsafe extern "C" fn(Ptr, Ptr, c_int) -> c_int,
    get_pix_fmt: unsafe extern "C" fn(*const c_char) -> c_int,
    opt_set: unsafe extern "C" fn(Ptr, *const c_char, *const c_char, c_int) -> c_int,
    opt_find:
        unsafe extern "C" fn(Ptr, *const c_char, *const c_char, c_int, c_int) -> *const c_void,
    /// Which FFmpeg: `libavcodec`'s major version.
    major: u32,
    /// Whether it waits for the GPU before it maps a surface: from 6.1 on (`libavcodec` 60.31).
    #[cfg(target_os = "linux")]
    waits_to_map: bool,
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
        let mut why = String::from("no FFmpeg (libavcodec 58 to 62) on this system");
        for (codec_major, util_major) in MAJORS {
            let Some(avutil) = open_library("avutil", util_major) else { continue };
            let Some(avcodec) = open_library("avcodec", codec_major) else { continue };
            match Self::bind(avcodec, avutil, codec_major) {
                Ok(ffmpeg) => return Ok(ffmpeg),
                Err(e) => why = e,
            }
        }
        Err(why)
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
            #[cfg(target_os = "linux")]
            hwframe_map: get!(avutil, "av_hwframe_map"),
            hwframe_transfer_data: get!(avutil, "av_hwframe_transfer_data"),
            get_pix_fmt: get!(avutil, "av_get_pix_fmt"),
            opt_set: get!(avutil, "av_opt_set"),
            opt_find: get!(avutil, "av_opt_find"),
            major,
            #[cfg(target_os = "linux")]
            waits_to_map: {
                let version: unsafe extern "C" fn() -> u32 = get!(avcodec, "avcodec_version");
                // SAFETY: it gives a number.
                (unsafe { version() }) >= (60 << 16 | 31 << 8)
            },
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

/// A decoded surface as FFmpeg gives it to others: the frame that holds its dma-bufs, and the surface
/// with them.
#[cfg(target_os = "linux")]
pub(super) struct Mapped {
    ff: &'static Ffmpeg,
    frame: Ptr,
}

// SAFETY: FFmpeg counts what a frame holds with atomics, its pool of surfaces has a lock, and the
// frame itself is only read until it is freed.
#[cfg(target_os = "linux")]
unsafe impl Send for Mapped {}
// SAFETY: as above.
#[cfg(target_os = "linux")]
unsafe impl Sync for Mapped {}

#[cfg(target_os = "linux")]
impl Mapped {
    /// Maps a decoded frame, once the GPU is done with it.
    ///
    /// # Safety
    /// `from` holds a frame that FFmpeg's VAAPI decoder gave.
    unsafe fn new(ff: &'static Ffmpeg, from: Ptr, drm: c_int) -> Result<Self, String> {
        /// `AV_HWFRAME_MAP_READ` and `AV_HWFRAME_MAP_DIRECT`.
        const READ_IN_PLACE: c_int = 1 | 8;
        // SAFETY: the calls are FFmpeg's, with its own frames; an AVFrame starts with `FrameHead`.
        unsafe {
            let this = Self { ff, frame: (ff.frame_alloc)() };
            if this.frame.is_null() {
                return Err("out of memory for FFmpeg's frames".into());
            }
            (*this.frame.cast::<FrameHead>()).format = drm;
            let mapped = (ff.hwframe_map)(this.frame, from, READ_IN_PLACE);
            if mapped < 0 || (*this.frame.cast::<FrameHead>()).data[0].is_null() {
                return Err(format!("VAAPI does not give its surface ({mapped})"));
            }
            Ok(this)
        }
    }

    pub(super) fn descriptor(&self) -> &super::images::Descriptor {
        // SAFETY: a mapped frame's first pointer is to its `AVDRMFrameDescriptor`, which it keeps.
        unsafe { &*(*self.frame.cast::<FrameHead>()).data[0].cast() }
    }
}

#[cfg(target_os = "linux")]
impl std::fmt::Debug for Mapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mapped").finish_non_exhaustive()
    }
}

#[cfg(target_os = "linux")]
impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: the frame is this one's own, and null is taken too.
        unsafe { (self.ff.frame_free)(&raw mut self.frame) };
    }
}

/// **The stream on the GPU**, through FFmpeg's decoder with a hardware device.
pub struct Hardware {
    ff: &'static Ffmpeg,
    kind: Kind,
    codec: Codec,
    context: Ptr,
    packet: Ptr,
    frame: Ptr,
    transfer: Ptr,
    device: Ptr,
    gpu_format: c_int,
    nv12: c_int,
    yuv420p: [c_int; 2],
    /// `AV_PIX_FMT_DRM_PRIME`, while pictures stay on the GPU.
    #[cfg(target_os = "linux")]
    drm: Option<c_int>,
}

// SAFETY: FFmpeg's decoder, its frames and its device are used from one thread at a time, which
// `&mut self` ensures; FFmpeg allows a context to move between threads.
unsafe impl Send for Hardware {}

impl Hardware {
    /// A decoder of this codec on this kind of GPU. With `gpu`, its pictures stay there where the system can.
    ///
    /// # Errors
    /// The system has no FFmpeg, or FFmpeg cannot open this kind of device.
    pub fn open(kind: Kind, codec: Codec, gpu: bool) -> Result<Self, String> {
        let ff = ffmpeg()?;
        let mut this = Self {
            ff,
            kind,
            codec,
            context: ptr::null_mut(),
            packet: ptr::null_mut(),
            frame: ptr::null_mut(),
            transfer: ptr::null_mut(),
            device: ptr::null_mut(),
            gpu_format: -1,
            nv12: -1,
            yuv420p: [-1; 2],
            #[cfg(target_os = "linux")]
            drm: None,
        };
        #[cfg(not(target_os = "linux"))]
        let _ = gpu;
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
            // FFmpeg's own ones, which decode on the device they are given.
            let codec = (ff.find_decoder_by_name)(name(match codec {
                Codec::H264 => b"h264\0",
                Codec::H265 => b"hevc\0",
                Codec::Av1 => b"av1\0",
                Codec::Vp9 => b"vp9\0",
                Codec::Vp8 => b"vp8\0",
            }));
            if codec.is_null() {
                return Err(format!("this FFmpeg has no {} decoder", this.codec.name()));
            }
            this.context = (ff.alloc_context3)(codec);
            if this.context.is_null() {
                return Err("FFmpeg's decoder did not start".into());
            }
            // A picture for every frame as it comes, as the stream is played: no frame threads.
            (ff.opt_set)(this.context, name(b"threads\0"), name(b"1\0"), 0);
            (ff.opt_set)(this.context, name(b"flags\0"), name(b"+low_delay\0"), 0);
            #[cfg(target_os = "linux")]
            if gpu && kind == Kind::Vaapi && ff.waits_to_map {
                let format = (ff.get_pix_fmt)(name(b"drm_prime\0"));
                this.drm = (format >= 0).then_some(format);
                // Surfaces for the pictures that the app has: one that is drawn, one that waits to
                // be, and those that the window's GPU is not done with.
                (ff.opt_set)(this.context, name(b"extra_hw_frames\0"), name(b"6\0"), 0);
            }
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
            return Err(format!("{} decoded on the CPU, not the GPU", self.kind.name()));
        }
        let (width, height) = (gpu.width, gpu.height);
        #[cfg(target_os = "linux")]
        if let Some(drm) = self.drm {
            // SAFETY: the caller sees to it.
            let image =
                unsafe { Mapped::new(ff, self.frame, drm) }.and_then(super::images::Image::new);
            match image {
                Ok(image) => {
                    return Ok(Picture {
                        width: u32::try_from(width).unwrap_or(0),
                        height: u32::try_from(height).unwrap_or(0),
                        image: Some(std::sync::Arc::new(image)),
                        ..Picture::default()
                    });
                }
                Err(why) => {
                    eprintln!("[stream] {why}: its pictures are copied");
                    self.drm = None;
                }
            }
        }
        // SAFETY: both are FFmpeg's frames; the transfer allocates the CPU's copy.
        let moved = unsafe {
            (ff.frame_unref)(self.transfer);
            (ff.hwframe_transfer_data)(self.transfer, self.frame, 0)
        };
        if moved < 0 {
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
        if frame.header.codec != self.codec {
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

    fn in_memory(&mut self) {
        #[cfg(target_os = "linux")]
        {
            self.drm = None;
        }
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
#[cfg(test)]
mod tests {
    use super::*;

    /// A library that is not there, or that is something else, is an error and no more.
    #[test]
    fn a_missing_or_wrong_library_is_said() {
        assert!(open_library("avcodec-that-nobody-has", 61).is_none());
        // Two copies of something that is no FFmpeg, as a half installed one is.
        #[cfg(target_os = "linux")]
        {
            // SAFETY: the C library is open already.
            let other = || unsafe { libloading::Library::new("libc.so.6") };
            if let (Ok(a), Ok(b)) = (other(), other()) {
                let why = Ffmpeg::bind(a, b, 61).err().expect("it is no FFmpeg");
                assert!(why.contains("FFmpeg has no av_log_set_level"), "{why}");
            }
        }
    }

    /// FFmpeg's own answers for each kind's names, where there is an FFmpeg: a kind that it does not
    /// have does not open.
    #[test]
    fn a_kind_that_is_not_built_in_does_not_open() {
        let why = Hardware::open(Kind::MediaCodec, Codec::H264, false)
            .err()
            .expect("FFmpeg has no such device");
        assert!(why.contains("no FFmpeg") || why.contains("this FFmpeg has no"), "{why}");
    }
}
