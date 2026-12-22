//! **Android NDK `MediaCodec` H.264 decoder**.
//!
//! Opens `libmediandk.so` at run time via `libloading`, so no NDK API-level link dependency is
//! required. Feeds Annex-B H.264 frames once SPS and PPS arrive, reads negotiated output
//! stride/slice-height/crop/color-format (`I420` planar 19 or `NV12` semi-planar 21), and copies
//! into a [`Picture`].

#![cfg(target_os = "android")]

use std::ffi::{CString, c_char, c_void};
use std::ptr;
use std::sync::OnceLock;

use super::{Chroma, Decoder, Picture};
use crate::selkies::VideoFrame;
use crate::selkies::wire::Codec;

type CodecPtr = *mut c_void;
type FormatPtr = *mut c_void;

const INFO_TRY_AGAIN_LATER: isize = -1;
const INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
const INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;
const COLOR_YUV420_PLANAR: i32 = 19;
const COLOR_YUV420_SEMIPLANAR: i32 = 21;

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
    flush: unsafe extern "C" fn(CodecPtr) -> i32,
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
            flush: get!("AMediaCodec_flush"),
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
            _lib: lib,
        })
    }
}

fn ndk() -> Result<&'static MediaNdk, String> {
    static NDK: OnceLock<Result<MediaNdk, String>> = OnceLock::new();
    NDK.get_or_init(MediaNdk::load).as_ref().map_err(Clone::clone)
}

#[derive(Clone, Copy, Debug)]
struct OutputLayout {
    width: usize,
    height: usize,
    stride: usize,
    slice_height: usize,
    crop_left: usize,
    crop_top: usize,
    color_format: i32,
}

impl Default for OutputLayout {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            stride: 0,
            slice_height: 0,
            crop_left: 0,
            crop_top: 0,
            color_format: COLOR_YUV420_SEMIPLANAR,
        }
    }
}

fn split_annexb(data: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut start = None;
    while i < data.len() {
        let sc = if i + 4 <= data.len() && data[i..i + 4] == [0, 0, 0, 1] {
            4
        } else if i + 3 <= data.len() && data[i..i + 3] == [0, 0, 1] {
            3
        } else {
            i += 1;
            continue;
        };
        if let Some(s) = start
            && s < i
        {
            out.push((s, i));
        }
        i += sc;
        start = Some(i);
    }
    if let Some(s) = start
        && s < data.len()
    {
        out.push((s, data.len()));
    }
    out
}

/// Android NDK `MediaCodec` H.264 decoder.
pub struct MediaCodec {
    ndk: &'static MediaNdk,
    codec: CodecPtr,
    layout: OutputLayout,
    pts_us: u64,
}

// SAFETY: `AMediaCodec` is used from one thread at a time via `&mut self`.
unsafe impl Send for MediaCodec {}

impl MediaCodec {
    /// Checks `libmediandk.so` and prepares a decoder; the codec starts once the first frame gives
    /// its dimensions.
    ///
    /// # Errors
    /// `libmediandk.so` is unavailable or missing required symbols.
    pub fn new() -> Result<Self, String> {
        let ndk = ndk()?;
        Ok(Self { ndk, codec: ptr::null_mut(), layout: OutputLayout::default(), pts_us: 0 })
    }

    fn stop_and_delete(&mut self) {
        if !self.codec.is_null() {
            // SAFETY: valid codec pointer owned by `self`.
            unsafe {
                let _ = (self.ndk.stop)(self.codec);
                let _ = (self.ndk.delete)(self.codec);
            }
            self.codec = ptr::null_mut();
        }
    }

    fn start_codec(
        &mut self,
        width: i32,
        height: i32,
        sps: &[u8],
        pps: &[u8],
    ) -> Result<(), String> {
        self.stop_and_delete();
        let mime = CString::new("video/avc").map_err(|e| e.to_string())?;
        // SAFETY: NDK MediaCodec lifecycle calls.
        unsafe {
            let codec = (self.ndk.create_decoder_by_type)(mime.as_ptr());
            if codec.is_null() {
                return Err("AMediaCodec_createDecoderByType(video/avc) failed".into());
            }
            let fmt = (self.ndk.format_new)();
            if fmt.is_null() {
                let _ = (self.ndk.delete)(codec);
                return Err("AMediaFormat_new failed".into());
            }
            (self.ndk.format_set_string)(fmt, c"mime".as_ptr(), mime.as_ptr());
            (self.ndk.format_set_int32)(fmt, c"width".as_ptr(), width.max(16));
            (self.ndk.format_set_int32)(fmt, c"height".as_ptr(), height.max(16));
            (self.ndk.format_set_buffer)(fmt, c"csd-0".as_ptr(), sps.as_ptr().cast(), sps.len());
            (self.ndk.format_set_buffer)(fmt, c"csd-1".as_ptr(), pps.as_ptr().cast(), pps.len());
            let cfg = (self.ndk.configure)(codec, fmt, ptr::null_mut(), ptr::null_mut(), 0);
            let _ = (self.ndk.format_delete)(fmt);
            if cfg != 0 {
                let _ = (self.ndk.delete)(codec);
                return Err(format!("AMediaCodec_configure failed ({cfg})"));
            }
            let started = (self.ndk.start)(codec);
            if started != 0 {
                let _ = (self.ndk.delete)(codec);
                return Err(format!("AMediaCodec_start failed ({started})"));
            }
            self.codec = codec;
            self.layout = OutputLayout {
                width: width.max(0) as usize,
                height: height.max(0) as usize,
                stride: width.max(0) as usize,
                slice_height: height.max(0) as usize,
                ..OutputLayout::default()
            };
        }
        Ok(())
    }

    fn read_output_format(&mut self) {
        // SAFETY: `self.codec` is started.
        let fmt = unsafe { (self.ndk.get_output_format)(self.codec) };
        if fmt.is_null() {
            return;
        }
        let get = |key: &std::ffi::CStr| -> Option<i32> {
            let mut val = 0i32;
            // SAFETY: valid format pointer and C string key.
            let ok = unsafe { (self.ndk.format_get_int32)(fmt, key.as_ptr(), &raw mut val) };
            ok.then_some(val)
        };
        let w = get(c"width").unwrap_or(self.layout.width as i32).max(0) as usize;
        let h = get(c"height").unwrap_or(self.layout.height as i32).max(0) as usize;
        let stride = get(c"stride").unwrap_or(w as i32).max(w as i32) as usize;
        let slice_h = get(c"slice-height").unwrap_or(h as i32).max(h as i32) as usize;
        let crop_l = get(c"crop-left").unwrap_or(0).max(0) as usize;
        let crop_t = get(c"crop-top").unwrap_or(0).max(0) as usize;
        let crop_r = get(c"crop-right").unwrap_or(w as i32 - 1);
        let crop_b = get(c"crop-bottom").unwrap_or(h as i32 - 1);
        let out_w = if crop_r >= crop_l as i32 { (crop_r - crop_l as i32 + 1) as usize } else { w };
        let out_h = if crop_b >= crop_t as i32 { (crop_b - crop_t as i32 + 1) as usize } else { h };
        let cf = get(c"color-format").unwrap_or(COLOR_YUV420_SEMIPLANAR);
        // SAFETY: release format returned by `get_output_format`.
        unsafe {
            let _ = (self.ndk.format_delete)(fmt);
        }
        self.layout = OutputLayout {
            width: out_w,
            height: out_h,
            stride,
            slice_height: slice_h,
            crop_left: crop_l,
            crop_top: crop_t,
            color_format: cf,
        };
    }

    fn copy_output(&self, data: &[u8]) -> Result<Picture, String> {
        let l = self.layout;
        if l.width == 0 || l.height == 0 || l.stride < l.width {
            return Err("MediaCodec output layout is empty".into());
        }
        let y_plane_size = l.stride * l.slice_height;
        if data.len() < y_plane_size {
            return Err("MediaCodec output buffer shorter than Y plane".into());
        }
        let mut y = Vec::with_capacity(l.width * l.height);
        for row in 0..l.height {
            let start = (l.crop_top + row) * l.stride + l.crop_left;
            let end = start + l.width;
            y.extend_from_slice(&data[start..end]);
        }
        let chroma_h = l.height.div_ceil(2);
        let chroma_w = l.width.div_ceil(2);
        if l.color_format == COLOR_YUV420_PLANAR {
            let uv_stride = l.stride.div_ceil(2);
            let uv_plane_size = uv_stride * l.slice_height.div_ceil(2);
            if data.len() < y_plane_size + uv_plane_size * 2 {
                return Err("MediaCodec planar output buffer too short".into());
            }
            let mut u = Vec::with_capacity(chroma_w * chroma_h);
            let mut v = Vec::with_capacity(chroma_w * chroma_h);
            for row in 0..chroma_h {
                let off_u = y_plane_size + (l.crop_top / 2 + row) * uv_stride + l.crop_left / 2;
                let off_v = y_plane_size
                    + uv_plane_size
                    + (l.crop_top / 2 + row) * uv_stride
                    + l.crop_left / 2;
                u.extend_from_slice(&data[off_u..off_u + chroma_w]);
                v.extend_from_slice(&data[off_v..off_v + chroma_w]);
            }
            Ok(Picture {
                width: l.width as u32,
                height: l.height as u32,
                y,
                u,
                v,
                y_stride: l.width,
                uv_stride: chroma_w,
                chroma: Chroma::Planar,
            })
        } else {
            let uv_row_bytes = chroma_w * 2;
            if data.len() < y_plane_size + l.stride * chroma_h {
                return Err("MediaCodec NV12 output buffer too short".into());
            }
            let mut uv = Vec::with_capacity(uv_row_bytes * chroma_h);
            for row in 0..chroma_h {
                let off = y_plane_size + (l.crop_top / 2 + row) * l.stride + (l.crop_left & !1);
                uv.extend_from_slice(&data[off..off + uv_row_bytes]);
            }
            Ok(Picture {
                width: l.width as u32,
                height: l.height as u32,
                y,
                u: uv,
                v: Vec::new(),
                y_stride: l.width,
                uv_stride: uv_row_bytes,
                chroma: Chroma::Interleaved,
            })
        }
    }
}

impl Decoder for MediaCodec {
    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        if frame.header.codec != Codec::H264 {
            return Err(format!("{} is not decoded here", frame.header.codec.name()));
        }
        let data = frame.data();
        if self.codec.is_null() {
            let (mut sps, mut pps) = (None, None);
            for (s, e) in split_annexb(data) {
                match data[s] & 0x1F {
                    7 => {
                        let start = s.saturating_sub(4);
                        sps = Some(&data[start..e]);
                    }
                    8 => {
                        let start = s.saturating_sub(4);
                        pps = Some(&data[start..e]);
                    }
                    _ => {}
                }
            }
            let (Some(sps), Some(pps)) = (sps, pps) else {
                return Ok(None);
            };
            self.start_codec(
                i32::from(frame.header.width),
                i32::from(frame.header.height),
                sps,
                pps,
            )?;
        }

        // SAFETY: `self.codec` is started and valid.
        let in_idx = unsafe { (self.ndk.dequeue_input_buffer)(self.codec, 5_000) };
        if in_idx >= 0 {
            let mut cap = 0usize;
            // SAFETY: valid input buffer index.
            let buf =
                unsafe { (self.ndk.get_input_buffer)(self.codec, in_idx as usize, &raw mut cap) };
            if buf.is_null() || cap < data.len() {
                return Err("MediaCodec input buffer too small".into());
            }
            // SAFETY: `cap >= data.len()`.
            unsafe {
                ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
                let q = (self.ndk.queue_input_buffer)(
                    self.codec,
                    in_idx as usize,
                    0,
                    data.len(),
                    self.pts_us,
                    0,
                );
                if q != 0 {
                    return Err(format!("AMediaCodec_queueInputBuffer failed ({q})"));
                }
            }
            self.pts_us += 16_667;
        }

        let mut last = None;
        for _ in 0..8 {
            let mut info = BufferInfo::default();
            // SAFETY: valid codec and output BufferInfo struct.
            let out_idx =
                unsafe { (self.ndk.dequeue_output_buffer)(self.codec, &raw mut info, 2_000) };
            if out_idx == INFO_OUTPUT_FORMAT_CHANGED {
                self.read_output_format();
                continue;
            }
            if out_idx == INFO_OUTPUT_BUFFERS_CHANGED {
                continue;
            }
            if out_idx == INFO_TRY_AGAIN_LATER || out_idx < 0 {
                break;
            }
            let mut cap = 0usize;
            // SAFETY: valid output buffer index.
            let ptr_out =
                unsafe { (self.ndk.get_output_buffer)(self.codec, out_idx as usize, &raw mut cap) };
            let copied = if !ptr_out.is_null() && info.size > 0 {
                let off = info.offset.max(0) as usize;
                let end = off.saturating_add(info.size as usize).min(cap);
                // SAFETY: `end <= cap`.
                let slice = unsafe { std::slice::from_raw_parts(ptr_out.add(off), end - off) };
                self.copy_output(slice)
            } else {
                Err("MediaCodec returned empty output buffer".into())
            };
            // SAFETY: release output buffer regardless of copy outcome.
            unsafe {
                let _ = (self.ndk.release_output_buffer)(self.codec, out_idx as usize, false);
            }
            last = Some(copied?);
        }
        Ok(last)
    }

    fn reset(&mut self) {
        if !self.codec.is_null() {
            // SAFETY: valid started codec.
            unsafe {
                let _ = (self.ndk.flush)(self.codec);
            }
        }
    }

    fn name(&self) -> &'static str {
        "MediaCodec"
    }
}

impl Drop for MediaCodec {
    fn drop(&mut self) {
        self.stop_and_delete();
    }
}
