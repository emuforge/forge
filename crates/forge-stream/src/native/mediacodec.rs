//! **Android's `MediaCodec`**, through the NDK, for H.264.
//!
//! `libmediandk.so` is opened at run time (`libloading`), so that the app needs no newer Android
//! for it. The codec starts at the first key frame, with its parameter sets, and again when they
//! change. It is asked for its lowest latency.
//!
//! **Its pictures stay on the GPU** for an app that draws them from there ([`super::images`]). A
//! thread waits for them in the codec, and each goes to the app at once ([`Decoder::deliver`]),
//! while the next frames go in: a decoder's delay may be longer than a frame lasts. (The codec's own
//! callbacks come on the thread that its calls are answered on, where none can be made.) A key frame waits for its picture, so that a decoder that cannot do the stream is known at
//! once.
//!
//! **In memory**, for what needs the pixels, each frame waits for its own picture ([`ANSWER`]). It
//! is copied from the codec's buffer, whose layout differs from phone to phone: one in a color
//! format that is not known here is an error, and not a guess.

#![cfg(target_os = "android")]

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::h264::{self, PPS, SPS, Sps};
use super::images::{Image, Reader};
use super::{Chroma, Decoder, Later, Picture, lock};
use crate::selkies::VideoFrame;
use crate::selkies::wire::Codec;

type CodecPtr = *mut c_void;
type FormatPtr = *mut c_void;

const INFO_TRY_AGAIN_LATER: isize = -1;
const INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
const INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;
const COLOR_YUV420_PLANAR: i32 = 19;
const COLOR_YUV420_SEMIPLANAR: i32 = 21;
/// How long a frame waits for its picture: the first after a start, and the others.
const ANSWER: [Duration; 2] = [Duration::from_millis(500), Duration::from_millis(100)];
/// How long a frame waits for room to go in, in microseconds.
const ROOM: i64 = 50_000;
/// The pictures a second that the decoder's clock is set for: more than a stream has, as each
/// comes sooner on a faster one (at 1080p on a Pixel 8 Pro 14 ms after its frame, and 17 ms at
/// 120). A codec that does not take it has its own.
const RATE: i32 = 240;
/// How long a picture that is to come later may take.
const LATE: Duration = Duration::from_millis(250);

#[repr(C)]
#[derive(Default)]
struct BufferInfo {
    offset: i32,
    size: i32,
    presentation_time_us: i64,
    flags: u32,
}

struct MediaNdk {
    create_decoder_by_type: unsafe extern "C" fn(*const c_char) -> CodecPtr,
    configure: unsafe extern "C" fn(CodecPtr, FormatPtr, *mut c_void, *mut c_void, u32) -> i32,
    start: unsafe extern "C" fn(CodecPtr) -> i32,
    stop: unsafe extern "C" fn(CodecPtr) -> i32,
    delete: unsafe extern "C" fn(CodecPtr) -> i32,
    dequeue_input_buffer: unsafe extern "C" fn(CodecPtr, i64) -> isize,
    get_input_buffer: unsafe extern "C" fn(CodecPtr, usize, *mut usize) -> *mut u8,
    queue_input_buffer: unsafe extern "C" fn(CodecPtr, usize, isize, usize, u64, u32) -> i32,
    dequeue_output_buffer: unsafe extern "C" fn(CodecPtr, *mut BufferInfo, i64) -> isize,
    get_output_buffer: unsafe extern "C" fn(CodecPtr, usize, *mut usize) -> *mut u8,
    get_output_format: unsafe extern "C" fn(CodecPtr) -> FormatPtr,
    release_output_buffer: unsafe extern "C" fn(CodecPtr, usize, bool) -> i32,
    format_new: unsafe extern "C" fn() -> FormatPtr,
    format_delete: unsafe extern "C" fn(FormatPtr) -> i32,
    format_set_string: unsafe extern "C" fn(FormatPtr, *const c_char, *const c_char),
    format_set_int32: unsafe extern "C" fn(FormatPtr, *const c_char, i32),
    format_set_buffer: unsafe extern "C" fn(FormatPtr, *const c_char, *const c_void, usize),
    format_get_int32: unsafe extern "C" fn(FormatPtr, *const c_char, *mut i32) -> bool,
    /// From Android 9 on.
    format_get_rect: Option<
        unsafe extern "C" fn(
            FormatPtr,
            *const c_char,
            *mut i32,
            *mut i32,
            *mut i32,
            *mut i32,
        ) -> bool,
    >,
    _lib: libloading::Library,
}

impl MediaNdk {
    fn load() -> Result<Self, String> {
        // SAFETY: libmediandk.so is an Android system library.
        let lib = unsafe { libloading::Library::new("libmediandk.so") }
            .map_err(|e| format!("no libmediandk.so: {e}"))?;
        macro_rules! get {
            ($name:literal) => {
                // SAFETY: symbol matches Android NDK MediaCodec C API; `_lib` stays open.
                *unsafe { lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("libmediandk.so has no {}: {e}", $name))?
            };
        }
        Ok(Self {
            create_decoder_by_type: get!("AMediaCodec_createDecoderByType"),
            configure: get!("AMediaCodec_configure"),
            start: get!("AMediaCodec_start"),
            stop: get!("AMediaCodec_stop"),
            delete: get!("AMediaCodec_delete"),
            dequeue_input_buffer: get!("AMediaCodec_dequeueInputBuffer"),
            get_input_buffer: get!("AMediaCodec_getInputBuffer"),
            queue_input_buffer: get!("AMediaCodec_queueInputBuffer"),
            dequeue_output_buffer: get!("AMediaCodec_dequeueOutputBuffer"),
            get_output_buffer: get!("AMediaCodec_getOutputBuffer"),
            get_output_format: get!("AMediaCodec_getOutputFormat"),
            release_output_buffer: get!("AMediaCodec_releaseOutputBuffer"),
            format_new: get!("AMediaFormat_new"),
            format_delete: get!("AMediaFormat_delete"),
            format_set_string: get!("AMediaFormat_setString"),
            format_set_int32: get!("AMediaFormat_setInt32"),
            format_set_buffer: get!("AMediaFormat_setBuffer"),
            format_get_int32: get!("AMediaFormat_getInt32"),
            // SAFETY: as above.
            format_get_rect: unsafe { lib.get(b"AMediaFormat_getRect\0") }.ok().map(|f| *f),
            _lib: lib,
        })
    }
}

fn ndk() -> Result<&'static MediaNdk, String> {
    static NDK: OnceLock<Result<MediaNdk, String>> = OnceLock::new();
    NDK.get_or_init(MediaNdk::load).as_ref().map_err(Clone::clone)
}

/// Where the picture is in the codec's buffer.
#[derive(Clone, Copy, Debug, Default)]
struct Layout {
    width: usize,
    height: usize,
    stride: usize,
    slice_height: usize,
    left: usize,
    top: usize,
    color_format: i32,
}

impl Layout {
    /// The picture of a buffer.
    fn picture(&self, data: &[u8]) -> Result<Picture, String> {
        let l = self;
        let (across, down) = (l.width.div_ceil(2), l.height.div_ceil(2));
        let luma = l.stride * l.slice_height;
        // The rows of a plane, without the space after them.
        let plane =
            |start: usize, stride: usize, left: usize, top: usize, wide: usize, rows: usize| {
                let mut out = Vec::with_capacity(wide * rows);
                for row in 0..rows {
                    let at = start + (top + row) * stride + left;
                    let row = data.get(at..at + wide).ok_or("MediaCodec's buffer is too short")?;
                    out.extend_from_slice(row);
                }
                Ok::<_, String>(out)
            };
        let y = plane(0, l.stride, l.left, l.top, l.width, l.height)?;
        let (u, v, uv_stride, chroma) = match l.color_format {
            COLOR_YUV420_SEMIPLANAR => {
                let uv = plane(luma, l.stride, l.left & !1, l.top / 2, across * 2, down)?;
                (uv, Vec::new(), across * 2, Chroma::Interleaved)
            }
            COLOR_YUV420_PLANAR => {
                let stride = l.stride.div_ceil(2);
                let second = luma + stride * l.slice_height.div_ceil(2);
                let u = plane(luma, stride, l.left / 2, l.top / 2, across, down)?;
                let v = plane(second, stride, l.left / 2, l.top / 2, across, down)?;
                (u, v, across, Chroma::Planar)
            }
            other => return Err(format!("MediaCodec gave color format {other:#x}")),
        };
        Ok(Picture {
            width: l.width as u32,
            height: l.height as u32,
            y,
            u,
            v,
            y_stride: l.width,
            uv_stride,
            chroma,
            ..Picture::default()
        })
    }
}

/// What the stream's thread, the one that waits for pictures and the reader's share, for pictures
/// on the GPU.
struct Flow {
    ndk: &'static MediaNdk,
    /// What the parameter set says.
    sps: Sps,
    later: Option<Later>,
    now: Mutex<Now>,
    changed: Condvar,
}

#[derive(Default)]
struct Now {
    /// The frames whose pictures did not come yet: their times, and when they went in.
    sent: VecDeque<(i64, Instant)>,
    /// The frame whose picture the stream's thread waits for, and the picture.
    awaited: Option<i64>,
    answer: Option<Picture>,
    /// What is wrong with a picture.
    wrong: Option<String>,
    /// Why the codec stopped.
    stopped: Option<String>,
    /// It is about to be stopped.
    closing: bool,
}

impl Flow {
    /// Waits until `ready` gives something, or the codec stops.
    fn wait<T>(
        &self,
        most: Duration,
        mut ready: impl FnMut(&mut Now) -> Option<T>,
    ) -> Result<Option<T>, String> {
        let until = Instant::now() + most;
        let mut now = lock(&self.now);
        loop {
            if let Some(why) = &now.stopped {
                return Err(why.clone());
            }
            if let Some(got) = ready(&mut now) {
                return Ok(Some(got));
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            now = self.changed.wait_timeout(now, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn change(&self, change: impl FnOnce(&mut Now)) {
        change(&mut lock(&self.now));
        self.changed.notify_all();
    }

    /// A picture came.
    fn takes(&self, image: Result<Image, String>) {
        let image = match image {
            Ok(image) => image,
            Err(why) => return self.change(|now| now.wrong = Some(why)),
        };
        let at = image.time_us();
        let (width, height) = image.size();
        let mut now = lock(&self.now);
        let mut took = Duration::ZERO;
        while let Some(&(time, went)) = now.sent.front()
            && time <= at
        {
            took = went.elapsed();
            now.sent.pop_front();
        }
        if (width, height) != (self.sps.width, self.sps.height) {
            let Sps { width: w, height: h, .. } = self.sps;
            now.wrong = Some(format!("MediaCodec gave {width}x{height} for {w}x{h}"));
            now.awaited = None;
            drop(now);
            return self.changed.notify_all();
        }
        let picture = Picture {
            width,
            height,
            full_range: self.sps.full_range,
            image: Some(Arc::new(image)),
            ..Picture::default()
        };
        match (now.awaited, &self.later) {
            (Some(time), _) if time <= at => {
                now.awaited = None;
                now.answer = Some(picture);
                drop(now);
                self.changed.notify_all();
            }
            (None, Some(later)) => {
                drop(now);
                later(picture, took);
            }
            // An older one than the frame that is waited for.
            _ => {}
        }
    }
}

/// The codec, for the thread that waits for its pictures.
struct Handle(CodecPtr);

// SAFETY: a codec's calls may be made from any thread, and the thread is joined before it is
// deleted.
unsafe impl Send for Handle {}

/// Waits for the codec's pictures and has each drawn into the reader's window, until it stops.
fn draw(codec: &Handle, flow: &Flow) {
    loop {
        let mut info = BufferInfo::default();
        // SAFETY: the codec is started, and `info` is an `AMediaCodecBufferInfo`. Stopping it ends
        // the wait. A buffer that was dequeued is given back once.
        let (index, drawn) = unsafe {
            let index = (flow.ndk.dequeue_output_buffer)(codec.0, &raw mut info, 1_000_000);
            let drawn = usize::try_from(index)
                .map_or(0, |index| (flow.ndk.release_output_buffer)(codec.0, index, true));
            (index, drawn)
        };
        if lock(&flow.now).closing {
            return;
        }
        match index {
            INFO_OUTPUT_FORMAT_CHANGED | INFO_OUTPUT_BUFFERS_CHANGED | INFO_TRY_AGAIN_LATER => {}
            index if index < 0 => {
                let why = format!("MediaCodec stopped ({index})");
                return flow.change(|now| now.stopped = Some(why));
            }
            _ if drawn != 0 => {
                let why = format!("MediaCodec drew no picture ({drawn})");
                flow.change(|now| now.wrong = Some(why));
            }
            _ => {}
        }
    }
}

/// `MediaCodec`'s H.264 decoder.
pub struct MediaCodec {
    ndk: &'static MediaNdk,
    /// Null until the first key frame.
    codec: CodecPtr,
    sps: Vec<u8>,
    pps: Vec<u8>,
    /// The size that the parameter set says.
    shown: (u32, u32),
    layout: Layout,
    /// The last frame's time, by which its picture is known.
    pts_us: u64,
    /// Whether it gave a picture since it started.
    warm: bool,
    /// Whether pictures stay on the GPU.
    gpu: bool,
    /// Where they arrive then, and how they go on. The codec is closed before both.
    on_gpu: Option<(Arc<Reader>, Arc<Flow>)>,
    draws: Option<JoinHandle<()>>,
    later: Option<Later>,
    pending: bool,
    started_over: bool,
}

// SAFETY: `AMediaCodec` is used from one thread at a time via `&mut self`.
unsafe impl Send for MediaCodec {}

impl MediaCodec {
    /// A decoder, whose codec starts with the first key frame. With `gpu`, its pictures stay on
    /// the GPU.
    ///
    /// # Errors
    /// `libmediandk.so` is not there, or without a call that is needed.
    pub fn new(gpu: bool) -> Result<Self, String> {
        Ok(Self {
            ndk: ndk()?,
            codec: ptr::null_mut(),
            sps: Vec::new(),
            pps: Vec::new(),
            shown: (0, 0),
            layout: Layout::default(),
            pts_us: 0,
            warm: false,
            gpu,
            on_gpu: None,
            draws: None,
            later: None,
            pending: false,
            started_over: false,
        })
    }

    fn close(&mut self) {
        if !self.codec.is_null() {
            if let Some((_, flow)) = &self.on_gpu {
                lock(&flow.now).closing = true;
            }
            // SAFETY: the codec is this one's own, and the thread that waits in it ends when it
            // stops.
            unsafe {
                let _ = (self.ndk.stop)(self.codec);
                if let Some(draws) = self.draws.take() {
                    let _ = draws.join();
                }
                let _ = (self.ndk.delete)(self.codec);
            }
            self.codec = ptr::null_mut();
        }
        self.on_gpu = None;
    }

    /// Starts the codec for the stream that these parameter sets describe.
    fn open(&mut self) -> Result<(), String> {
        let sps = Sps::parse(&self.sps).ok_or("the stream's parameter set cannot be read")?;
        self.shown = (sps.width, sps.height);
        self.begin(sps, Some(RATE)).or_else(|_| self.begin(sps, None))
    }

    /// Starts the codec for pictures like these, on a clock for so many a second.
    fn begin(&mut self, sps: Sps, rate: Option<i32>) -> Result<(), String> {
        self.close();
        self.warm = false;
        let framed = |set: &[u8]| [&[0, 0, 0, 1], set].concat();
        let (csd_0, csd_1) = (framed(&self.sps), framed(&self.pps));
        if self.gpu {
            let flow = Arc::new(Flow {
                ndk: self.ndk,
                sps,
                later: self.later.clone(),
                now: Mutex::default(),
                changed: Condvar::new(),
            });
            // Weak: a picture that waits for the app holds the reader, and must not hold the app.
            let takes = Arc::downgrade(&flow);
            let takes = move |image| {
                if let Some(flow) = takes.upgrade() {
                    flow.takes(image);
                }
            };
            let reader = Reader::new(sps.width, sps.height, Box::new(takes))?;
            self.on_gpu = Some((reader, flow));
        }
        // SAFETY: the calls are the NDK's, with the arguments they document. The codec is closed by
        // `close` once it is `self.codec`; the format copies what it is given.
        unsafe {
            let codec = (self.ndk.create_decoder_by_type)(c"video/avc".as_ptr());
            if codec.is_null() {
                return Err("this Android has no H.264 decoder".into());
            }
            self.codec = codec;
            let fmt = (self.ndk.format_new)();
            if fmt.is_null() {
                return Err("AMediaFormat_new failed".into());
            }
            (self.ndk.format_set_string)(fmt, c"mime".as_ptr(), c"video/avc".as_ptr());
            let number = |key: &CStr, value| (self.ndk.format_set_int32)(fmt, key.as_ptr(), value);
            number(c"width", sps.width as i32);
            number(c"height", sps.height as i32);
            number(c"color-format", COLOR_YUV420_SEMIPLANAR);
            // Each picture as soon as it is decoded.
            number(c"low-latency", 1);
            number(c"priority", 0);
            if let Some(rate) = rate {
                number(c"operating-rate", rate);
            }
            // The colors that the stream has, for a GPU's driver that converts them itself.
            number(c"color-standard", 1);
            number(c"color-transfer", 3);
            number(c"color-range", if sps.full_range { 1 } else { 2 });
            // A key frame may be as large as the picture is before it is coded.
            number(c"max-input-size", (sps.width * sps.height * 3 / 2).max(1 << 20) as i32);
            (self.ndk.format_set_buffer)(
                fmt,
                c"csd-0".as_ptr(),
                csd_0.as_ptr().cast(),
                csd_0.len(),
            );
            (self.ndk.format_set_buffer)(
                fmt,
                c"csd-1".as_ptr(),
                csd_1.as_ptr().cast(),
                csd_1.len(),
            );
            let window =
                self.on_gpu.as_ref().map_or(ptr::null_mut(), |(reader, _)| reader.window());
            let configured = (self.ndk.configure)(codec, fmt, window, ptr::null_mut(), 0);
            let _ = (self.ndk.format_delete)(fmt);
            if configured != 0 {
                return Err(format!("AMediaCodec_configure failed ({configured})"));
            }
            let started = (self.ndk.start)(codec);
            if started != 0 {
                return Err(format!("AMediaCodec_start failed ({started})"));
            }
        }
        let Some((_, flow)) = &self.on_gpu else {
            self.read_format();
            return Ok(());
        };
        let (codec, flow) = (Handle(self.codec), Arc::clone(flow));
        self.draws = Some(
            std::thread::Builder::new()
                .name("stream-pictures".into())
                .spawn(move || draw(&codec, &flow))
                .map_err(|e| format!("no thread for the pictures: {e}"))?,
        );
        Ok(())
    }

    /// Reads the layout of the codec's pictures.
    fn read_format(&mut self) {
        // SAFETY: the codec is started.
        let fmt = unsafe { (self.ndk.get_output_format)(self.codec) };
        if fmt.is_null() {
            return;
        }
        let get = |key: &CStr| {
            let mut value = 0i32;
            // SAFETY: the format and the key are valid, and the value has its room.
            let found = unsafe { (self.ndk.format_get_int32)(fmt, key.as_ptr(), &raw mut value) };
            found.then_some(value).filter(|&v| v >= 0).map(|v| v as usize)
        };
        // The first shown column and row, and the last: a rectangle here, and numbers of their own
        // in older versions.
        let mut crop = [0i32; 4];
        let rectangle = self.ndk.format_get_rect.is_some_and(|get_rect| {
            let [left, top, right, bottom] = &mut crop;
            // SAFETY: as above.
            unsafe { get_rect(fmt, c"crop".as_ptr(), left, top, right, bottom) }
        });
        let crop = if rectangle && crop.iter().all(|&v| v >= 0) {
            Some(crop.map(|v| v as usize))
        } else {
            (|| {
                Some([
                    get(c"crop-left")?,
                    get(c"crop-top")?,
                    get(c"crop-right")?,
                    get(c"crop-bottom")?,
                ])
            })()
        };
        let shown = (self.shown.0 as usize, self.shown.1 as usize);
        let (wide, high) = (get(c"width").unwrap_or(shown.0), get(c"height").unwrap_or(shown.1));
        let [left, top, right, bottom] = crop.filter(|c| c[2] >= c[0] && c[3] >= c[1]).unwrap_or([
            0,
            0,
            // Without one, the size may be the coded one, in whole blocks.
            wide.min(shown.0).max(1) - 1,
            high.min(shown.1).max(1) - 1,
        ]);
        self.layout = Layout {
            width: right + 1 - left,
            height: bottom + 1 - top,
            stride: get(c"stride").unwrap_or(0).max(wide),
            slice_height: get(c"slice-height").unwrap_or(0).max(high),
            left,
            top,
            color_format: get(c"color-format").unwrap_or(0) as i32,
        };
        // SAFETY: `get_output_format` gave it to be deleted here.
        unsafe {
            let _ = (self.ndk.format_delete)(fmt);
        }
    }

    /// Gives the codec a frame.
    fn put(&mut self, data: &[u8]) -> Result<(), String> {
        // SAFETY: the codec is started.
        let index = unsafe { (self.ndk.dequeue_input_buffer)(self.codec, ROOM) };
        let index = usize::try_from(index)
            .map_err(|_| format!("MediaCodec has no room for the frame ({index})"))?;
        self.pts_us += 1000;
        if let Some((_, flow)) = &self.on_gpu {
            lock(&flow.now).sent.push_back((self.pts_us as i64, Instant::now()));
        }
        // SAFETY: the codec is started. The buffer is this one's until it is queued, and it is
        // queued (empty, where the frame does not fit) in every case.
        unsafe {
            let mut room = 0;
            let buffer = (self.ndk.get_input_buffer)(self.codec, index, &raw mut room);
            let fits = !buffer.is_null() && room >= data.len();
            let size = if fits { data.len() } else { 0 };
            if fits {
                ptr::copy_nonoverlapping(data.as_ptr(), buffer, size);
            }
            let queued = (self.ndk.queue_input_buffer)(self.codec, index, 0, size, self.pts_us, 0);
            if queued != 0 {
                return Err(format!("AMediaCodec_queueInputBuffer failed ({queued})"));
            }
            if !fits {
                return Err(format!("a frame of {} bytes, with room for {room}", data.len()));
            }
        }
        Ok(())
    }

    /// Waits for the picture of the frame that went in last. An older one that comes first is
    /// late, and is only given where the frame's own does not come.
    fn take(&mut self) -> Result<Option<Picture>, String> {
        let until = Instant::now() + ANSWER[usize::from(self.warm)];
        let mut late = None;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(late);
            }
            let mut info = BufferInfo::default();
            // SAFETY: the codec is started, and `info` is an `AMediaCodecBufferInfo`.
            let index = unsafe {
                (self.ndk.dequeue_output_buffer)(self.codec, &raw mut info, left.as_micros() as i64)
            };
            match index {
                INFO_OUTPUT_FORMAT_CHANGED => self.read_format(),
                INFO_OUTPUT_BUFFERS_CHANGED => {}
                INFO_TRY_AGAIN_LATER => return Ok(late),
                index if index < 0 => return Err(format!("MediaCodec stopped ({index})")),
                index => {
                    let picture = self.copy(index as usize, &info);
                    // SAFETY: the buffer was dequeued above, and is given back once.
                    unsafe {
                        let _ = (self.ndk.release_output_buffer)(self.codec, index as usize, false);
                    }
                    self.warm = true;
                    late = Some(picture?);
                    if info.presentation_time_us as u64 >= self.pts_us {
                        return Ok(late);
                    }
                }
            }
        }
    }

    /// The picture of the frame that went in last, on the GPU: now, where it is `awaited`, and
    /// later otherwise.
    fn take_later(&mut self, awaited: bool) -> Result<Option<Picture>, String> {
        let Some((_, flow)) = &self.on_gpu else { return Ok(None) };
        if awaited {
            let wait = ANSWER[usize::from(self.warm)];
            let picture =
                flow.wait(wait, |now| now.answer.take().map(Ok).or(now.wrong.take().map(Err)));
            lock(&flow.now).awaited = None;
            self.warm = true;
            return picture?.transpose();
        }
        let mut now = lock(&flow.now);
        if let Some(why) = now.wrong.take() {
            return Err(why);
        }
        if let Some((_, went)) = now.sent.front()
            && went.elapsed() > LATE
        {
            return Err(format!("MediaCodec is {} frames behind", now.sent.len()));
        }
        self.pending = true;
        Ok(None)
    }

    fn copy(&self, index: usize, info: &BufferInfo) -> Result<Picture, String> {
        let mut size = 0;
        // SAFETY: the buffer was dequeued, and is not given back yet.
        let buffer = unsafe { (self.ndk.get_output_buffer)(self.codec, index, &raw mut size) };
        let from = usize::try_from(info.offset).unwrap_or(0);
        let to = from.saturating_add(usize::try_from(info.size).unwrap_or(0)).min(size);
        if buffer.is_null() || from >= to {
            return Err("MediaCodec gave an empty buffer".into());
        }
        // SAFETY: the buffer has `size` bytes, and `to` is not past them.
        self.layout.picture(unsafe { std::slice::from_raw_parts(buffer.add(from), to - from) })
    }
}

impl Decoder for MediaCodec {
    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        if frame.header.codec != Codec::H264 {
            return Err(format!("{} is not decoded here", frame.header.codec.name()));
        }
        let data = frame.data();
        if frame.header.key {
            if self.on_gpu.as_ref().is_some_and(|(_, flow)| lock(&flow.now).stopped.is_some()) {
                self.close();
            }
            let find = |kind| h264::nals(data).find(|nal| h264::kind(nal) == kind);
            if let (Some(sps), Some(pps)) = (find(SPS), find(PPS))
                && (self.codec.is_null() || sps != self.sps || pps != self.pps)
            {
                (self.sps, self.pps) = (sps.to_vec(), pps.to_vec());
                self.open().inspect_err(|_| self.close())?;
            }
        }
        if self.codec.is_null() {
            return Ok(None);
        }
        self.pending = false;
        let Some((_, flow)) = &self.on_gpu else {
            self.put(data)?;
            return self.take();
        };
        let flow = Arc::clone(flow);
        let awaited = frame.header.key || flow.later.is_none();
        if awaited {
            let mut now = lock(&flow.now);
            (now.awaited, now.answer) = (Some(self.pts_us as i64 + 1000), None);
        }
        let answer = self.put(data).and_then(|()| self.take_later(awaited));
        if answer.is_err() && lock(&flow.now).stopped.is_some() {
            // The system took the codec, or it broke: it starts again with the next key frame.
            self.close();
            self.started_over = true;
        }
        answer
    }

    fn deliver(&mut self, to: Later) {
        self.later = Some(to);
    }

    fn pending(&self) -> bool {
        self.pending
    }

    fn in_memory(&mut self) {
        if std::mem::take(&mut self.gpu) && !self.codec.is_null() {
            self.close();
            self.started_over = true;
        }
    }

    fn started_over(&mut self) -> bool {
        std::mem::take(&mut self.started_over)
    }

    fn reset(&mut self) {
        // The next key frame starts it again.
        self.close();
    }

    fn name(&self) -> &'static str {
        "MediaCodec"
    }
}

impl Drop for MediaCodec {
    fn drop(&mut self) {
        self.close();
    }
}
