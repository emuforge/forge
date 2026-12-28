//! **Windows Media Foundation's H.264 decoder** (`CMSH264DecoderMFT`), which every Windows but the
//! "N" editions has.
//!
//! It is opened at run time from `mfplat.dll` and `ole32.dll`. It is given no Direct3D device, so it
//! decodes on the CPU. It starts with the first frame, on the thread that decodes, as COM has an
//! object used in the apartment that made it.

#![cfg(target_os = "windows")]

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WinLibrary};

use super::h264::Sps;
use super::{Chroma, Decoder, Picture};
use crate::selkies::VideoFrame;
use crate::selkies::wire::Codec;

type HResult = i32;
type Ptr = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
    Guid { data1: d1, data2: d2, data3: d3, data4: d4 }
}

const CLSID_CMSH264_DECODER_MFT: Guid =
    guid(0x62ce_7e72, 0x4c71, 0x4d20, [0xb1, 0x5d, 0x45, 0x28, 0x31, 0xa8, 0x7d, 0x9d]);
const IID_IMF_TRANSFORM: Guid =
    guid(0xbf94_c121, 0x5b05, 0x4e6f, [0x80, 0x00, 0xba, 0x59, 0x89, 0x61, 0x41, 0x4d]);
const MF_MT_MAJOR_TYPE: Guid =
    guid(0x48eb_a18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f]);
const MF_MT_SUBTYPE: Guid =
    guid(0xf7e3_4c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5]);
const MF_MT_FRAME_SIZE: Guid =
    guid(0x1652_c33d, 0xd6b2, 0x4012, [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d]);
const MF_MT_DEFAULT_STRIDE: Guid =
    guid(0x644b_4e48, 0x1e02, 0x4516, [0xb0, 0xeb, 0xc0, 0x1c, 0xa9, 0xd4, 0x9a, 0xc6]);
const MF_MT_GEOMETRIC_APERTURE: Guid =
    guid(0x6675_8743, 0x7e5f, 0x400d, [0x98, 0x0a, 0xaa, 0x85, 0x96, 0xc8, 0x56, 0x96]);
const MF_MT_MINIMUM_DISPLAY_APERTURE: Guid =
    guid(0xd738_8766, 0x18fe, 0x48c6, [0xa1, 0x77, 0xee, 0x89, 0x48, 0x67, 0xc8, 0xc4]);
const MF_MEDIA_TYPE_VIDEO: Guid =
    guid(0x7364_6976, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
const MF_VIDEO_FORMAT_H264: Guid =
    guid(0x3436_3248, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
const MF_VIDEO_FORMAT_NV12: Guid =
    guid(0x3231_564e, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
const CODECAPI_AV_LOW_LATENCY_MODE: Guid =
    guid(0x9c27_891a, 0xed7a, 0x40e1, [0x88, 0xe8, 0xb2, 0x27, 0x27, 0xa0, 0x24, 0xee]);

const MF_VERSION: u32 = 0x0002_0070;
const MFSTARTUP_LITE: u32 = 1;
const CLSCTX_INPROC_SERVER: u32 = 1;
const COINIT_MULTITHREADED: u32 = 0;
const MFT_MESSAGE_COMMAND_FLUSH: u32 = 0x0000_0000;
const MFT_MESSAGE_NOTIFY_BEGIN_STREAMING: u32 = 0x1000_0000;
const MFT_MESSAGE_NOTIFY_START_OF_STREAM: u32 = 0x1000_0003;
const MF_E_NOTACCEPTING: HResult = 0xC00D_36B5u32 as i32;
const MF_E_TRANSFORM_STREAM_CHANGE: HResult = 0xC00D_6D61u32 as i32;
const MF_E_TRANSFORM_NEED_MORE_INPUT: HResult = 0xC00D_6D72u32 as i32;
const MF_E_NO_MORE_TYPES: HResult = 0xC00D_36B9u32 as i32;
const RPC_E_CHANGED_MODE: HResult = 0x8001_0106u32 as i32;
/// How often the output may be taken for one frame, which has one picture and may have a change of
/// the format ahead of it.
const TURNS: usize = 8;

#[repr(C)]
struct MftOutputDataBuffer {
    stream_id: u32,
    sample: Ptr,
    status: u32,
    events: Ptr,
}

#[repr(C)]
struct MftOutputStreamInfo {
    flags: u32,
    size: u32,
    alignment: u32,
}

const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES: u32 = 0x0000_0100;

struct MfLibs {
    co_initialize_ex: unsafe extern "system" fn(Ptr, u32) -> HResult,
    co_uninitialize: unsafe extern "system" fn(),
    co_create_instance:
        unsafe extern "system" fn(*const Guid, Ptr, u32, *const Guid, *mut Ptr) -> HResult,
    mf_startup: unsafe extern "system" fn(u32, u32) -> HResult,
    mf_shutdown: unsafe extern "system" fn() -> HResult,
    mf_create_media_type: unsafe extern "system" fn(*mut Ptr) -> HResult,
    mf_create_sample: unsafe extern "system" fn(*mut Ptr) -> HResult,
    mf_create_memory_buffer: unsafe extern "system" fn(u32, *mut Ptr) -> HResult,
    _ole32: libloading::Library,
    _mfplat: libloading::Library,
}

impl MfLibs {
    fn load() -> Result<Self, String> {
        // SAFETY: load only Windows' own system DLLs from System32.
        let ole32 =
            unsafe { WinLibrary::load_with_flags("ole32.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map(libloading::Library::from)
                .map_err(|e| format!("no ole32.dll: {e}"))?;
        let mfplat =
            unsafe { WinLibrary::load_with_flags("mfplat.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map(libloading::Library::from)
                .map_err(|e| format!("no mfplat.dll: {e}"))?;
        macro_rules! get {
            ($lib:expr, $name:literal) => {
                // SAFETY: symbol matches Windows SDK declaration; libs remain loaded.
                *unsafe { $lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("missing {}: {e}", $name))?
            };
        }
        Ok(Self {
            co_initialize_ex: get!(ole32, "CoInitializeEx"),
            co_uninitialize: get!(ole32, "CoUninitialize"),
            co_create_instance: get!(ole32, "CoCreateInstance"),
            mf_startup: get!(mfplat, "MFStartup"),
            mf_shutdown: get!(mfplat, "MFShutdown"),
            mf_create_media_type: get!(mfplat, "MFCreateMediaType"),
            mf_create_sample: get!(mfplat, "MFCreateSample"),
            mf_create_memory_buffer: get!(mfplat, "MFCreateMemoryBuffer"),
            _ole32: ole32,
            _mfplat: mfplat,
        })
    }
}

fn mf() -> Result<&'static MfLibs, String> {
    static MF: OnceLock<Result<MfLibs, String>> = OnceLock::new();
    MF.get_or_init(MfLibs::load).as_ref().map_err(Clone::clone)
}

#[inline]
unsafe fn vtable_fn<T: Copy>(obj: Ptr, index: usize) -> T {
    // SAFETY: COM object starts with a pointer to its vtable array.
    let vtbl = unsafe { *obj.cast::<*const Ptr>() };
    unsafe { ptr::read(vtbl.add(index).cast::<T>()) }
}

unsafe fn release(obj: Ptr) {
    if !obj.is_null() {
        let f: unsafe extern "system" fn(Ptr) -> u32 = unsafe { vtable_fn(obj, 2) };
        unsafe {
            let _ = f(obj);
        }
    }
}

unsafe fn set_u32(attrs: Ptr, key: &Guid, value: u32) -> HResult {
    // IMFAttributes::SetUINT32 = slot 21.
    let f: unsafe extern "system" fn(Ptr, *const Guid, u32) -> HResult =
        unsafe { vtable_fn(attrs, 21) };
    unsafe { f(attrs, key, value) }
}

unsafe fn set_guid(attrs: Ptr, key: &Guid, value: &Guid) -> HResult {
    // IMFAttributes::SetGUID = slot 24 (IUnknown 3 + 21).
    let f: unsafe extern "system" fn(Ptr, *const Guid, *const Guid) -> HResult =
        unsafe { vtable_fn(attrs, 24) };
    unsafe { f(attrs, key, value) }
}

unsafe fn get_guid(attrs: Ptr, key: &Guid) -> Result<Guid, HResult> {
    // IMFAttributes::GetGUID = slot 10.
    let f: unsafe extern "system" fn(Ptr, *const Guid, *mut Guid) -> HResult =
        unsafe { vtable_fn(attrs, 10) };
    let mut out = guid(0, 0, 0, [0; 8]);
    let hr = unsafe { f(attrs, key, &raw mut out) };
    if hr < 0 { Err(hr) } else { Ok(out) }
}

unsafe fn get_u64(attrs: Ptr, key: &Guid) -> Result<u64, HResult> {
    // IMFAttributes::GetUINT64 = slot 8.
    let f: unsafe extern "system" fn(Ptr, *const Guid, *mut u64) -> HResult =
        unsafe { vtable_fn(attrs, 8) };
    let mut out = 0u64;
    let hr = unsafe { f(attrs, key, &raw mut out) };
    if hr < 0 { Err(hr) } else { Ok(out) }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MfVideoArea {
    offset_x: u32,
    offset_y: u32,
    width: i32,
    height: i32,
}

unsafe fn get_blob(attrs: Ptr, key: &Guid, dst: &mut [u8]) -> Result<u32, HResult> {
    // IMFAttributes::GetBlob = slot 15.
    let f: unsafe extern "system" fn(Ptr, *const Guid, *mut u8, u32, *mut u32) -> HResult =
        unsafe { vtable_fn(attrs, 15) };
    let mut size = 0u32;
    let hr = unsafe { f(attrs, key, dst.as_mut_ptr(), dst.len() as u32, &raw mut size) };
    if hr < 0 { Err(hr) } else { Ok(size) }
}

unsafe fn get_u32(attrs: Ptr, key: &Guid) -> Result<u32, HResult> {
    // IMFAttributes::GetUINT32 = slot 7.
    let f: unsafe extern "system" fn(Ptr, *const Guid, *mut u32) -> HResult =
        unsafe { vtable_fn(attrs, 7) };
    let mut out = 0u32;
    let hr = unsafe { f(attrs, key, &raw mut out) };
    if hr < 0 { Err(hr) } else { Ok(out) }
}

/// Native Windows Media Foundation H.264 decoder MFT.
pub struct MediaFoundation {
    mf: &'static MfLibs,
    /// Null until the first frame.
    mft: Ptr,
    /// Whether this instance initialized COM on the decoding thread and must uninitialize it.
    co_owned: bool,
    width: u32,
    height: u32,
    coded_height: u32,
    /// The size that the stream's parameter set says.
    shown: Option<(u32, u32)>,
    stride: usize,
    provides_samples: bool,
    out_size: u32,
    pts_100ns: i64,
}

// SAFETY: accessed exclusively via `&mut self`; COM MTA object.
unsafe impl Send for MediaFoundation {}

impl MediaFoundation {
    /// A decoder, which starts with the first frame.
    ///
    /// # Errors
    /// This Windows has no Media Foundation.
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            mf: mf()?,
            mft: ptr::null_mut(),
            co_owned: false,
            width: 0,
            height: 0,
            coded_height: 0,
            shown: None,
            stride: 0,
            provides_samples: false,
            out_size: 0,
            pts_100ns: 0,
        })
    }

    /// Makes the decoder on this thread.
    fn open(&mut self) -> Result<(), String> {
        let libs = self.mf;
        // SAFETY: the calls are COM's and Media Foundation's, with the arguments they document.
        unsafe {
            let co = (libs.co_initialize_ex)(ptr::null_mut(), COINIT_MULTITHREADED);
            if co < 0 && co != RPC_E_CHANGED_MODE {
                return Err(format!("CoInitializeEx failed (0x{co:08x})"));
            }
            let co_owned = co >= 0;
            let started = (libs.mf_startup)(MF_VERSION, MFSTARTUP_LITE);
            if started < 0 {
                if co_owned {
                    (libs.co_uninitialize)();
                }
                return Err(format!("MFStartup failed (0x{started:08x})"));
            }
            let mut mft: Ptr = ptr::null_mut();
            let hr = (libs.co_create_instance)(
                &CLSID_CMSH264_DECODER_MFT,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IMF_TRANSFORM,
                &raw mut mft,
            );
            if hr < 0 || mft.is_null() {
                let _ = (libs.mf_shutdown)();
                if co_owned {
                    (libs.co_uninitialize)();
                }
                return Err(format!("CoCreateInstance(CMSH264DecoderMFT) failed (0x{hr:08x})"));
            }
            self.mft = mft;
            self.co_owned = co_owned;
        }
        self.configure().inspect_err(|_| self.close())
    }

    fn close(&mut self) {
        if !self.mft.is_null() {
            // SAFETY: the decoder is this one's own, and MFShutdown/CoUninitialize pair `open`.
            unsafe {
                release(self.mft);
                let _ = (self.mf.mf_shutdown)();
                if self.co_owned {
                    (self.mf.co_uninitialize)();
                }
            }
            self.mft = ptr::null_mut();
            self.co_owned = false;
            self.provides_samples = false;
            self.out_size = 0;
        }
    }

    fn configure(&mut self) -> Result<(), String> {
        // SAFETY: valid IMFTransform pointer.
        unsafe {
            // Ask for low-latency frame-by-frame output (no B-frame reorder buffer).
            // IMFTransform::GetAttributes = slot 8.
            let get_attrs: unsafe extern "system" fn(Ptr, *mut Ptr) -> HResult =
                vtable_fn(self.mft, 8);
            let mut attrs: Ptr = ptr::null_mut();
            if get_attrs(self.mft, &raw mut attrs) >= 0 && !attrs.is_null() {
                let _ = set_u32(attrs, &CODECAPI_AV_LOW_LATENCY_MODE, 1);
                release(attrs);
            }
            let mut in_type: Ptr = ptr::null_mut();
            let hr = (self.mf.mf_create_media_type)(&raw mut in_type);
            if hr < 0 {
                return Err(format!("MFCreateMediaType failed (0x{hr:08x})"));
            }
            set_guid(in_type, &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO);
            set_guid(in_type, &MF_MT_SUBTYPE, &MF_VIDEO_FORMAT_H264);
            // IMFTransform::SetInputType = slot 15.
            let set_in: unsafe extern "system" fn(Ptr, u32, Ptr, u32) -> HResult =
                vtable_fn(self.mft, 15);
            let hr_in = set_in(self.mft, 0, in_type, 0);
            release(in_type);
            if hr_in < 0 {
                return Err(format!("IMFTransform::SetInputType(H264) failed (0x{hr_in:08x})"));
            }
            self.pick_nv12_output()?;
            self.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING);
            self.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM);
            Ok(())
        }
    }

    fn message(&self, msg: u32) {
        // IMFTransform::ProcessMessage = slot 23.
        unsafe {
            let f: unsafe extern "system" fn(Ptr, u32, usize) -> HResult = vtable_fn(self.mft, 23);
            let _ = f(self.mft, msg, 0);
        }
    }

    fn pick_nv12_output(&mut self) -> Result<(), String> {
        // SAFETY: IMFTransform::GetOutputAvailableType = slot 14, SetOutputType = slot 16,
        // GetOutputStreamInfo = slot 7.
        unsafe {
            let get_avail: unsafe extern "system" fn(Ptr, u32, u32, *mut Ptr) -> HResult =
                vtable_fn(self.mft, 14);
            let set_out: unsafe extern "system" fn(Ptr, u32, Ptr, u32) -> HResult =
                vtable_fn(self.mft, 16);
            let mut idx = 0u32;
            loop {
                let mut ty: Ptr = ptr::null_mut();
                let hr = get_avail(self.mft, 0, idx, &raw mut ty);
                if hr == MF_E_NO_MORE_TYPES || hr < 0 {
                    return Err("MediaFoundation H.264 decoder offered no NV12 output".into());
                }
                let is_nv12 = get_guid(ty, &MF_MT_SUBTYPE).ok() == Some(MF_VIDEO_FORMAT_NV12);
                if is_nv12 {
                    let st = set_out(self.mft, 0, ty, 0);
                    if st >= 0 {
                        self.read_output_type(ty);
                        release(ty);
                        break;
                    }
                }
                release(ty);
                idx += 1;
            }
            let get_info: unsafe extern "system" fn(Ptr, u32, *mut MftOutputStreamInfo) -> HResult =
                vtable_fn(self.mft, 7);
            let mut info = MftOutputStreamInfo { flags: 0, size: 0, alignment: 0 };
            if get_info(self.mft, 0, &raw mut info) >= 0 {
                self.provides_samples = (info.flags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES) != 0;
                self.out_size = info.size;
            }
            Ok(())
        }
    }

    fn read_output_type(&mut self, ty: Ptr) {
        // SAFETY: valid IMFMediaType pointer.
        unsafe {
            if let Ok(packed) = get_u64(ty, &MF_MT_FRAME_SIZE) {
                self.width = (packed >> 32) as u32;
                self.height = (packed & 0xFFFF_FFFF) as u32;
                self.coded_height = self.height;
            }
            for key in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
                let mut area_bytes = [0u8; std::mem::size_of::<MfVideoArea>()];
                if get_blob(ty, key, &mut area_bytes).is_ok() {
                    let area: MfVideoArea = ptr::read_unaligned(area_bytes.as_ptr().cast());
                    if area.width > 0 && area.height > 0 {
                        self.width = area.width as u32;
                        self.height = area.height as u32;
                        break;
                    }
                }
            }
            // Some versions say no aperture, and the size is the coded one, in whole blocks.
            if let Some((width, height)) = self.shown
                && (width..width + 16).contains(&self.width)
                && (height..height + 16).contains(&self.height)
            {
                (self.width, self.height) = (width, height);
            }
            let default_stride = get_u32(ty, &MF_MT_DEFAULT_STRIDE)
                .map(|v| (v as i32).unsigned_abs() as usize)
                .unwrap_or(self.width as usize);
            self.stride = default_stride.max(self.width as usize);
        }
    }

    fn drain_output(&mut self) -> Result<Option<Picture>, String> {
        let mut last = None;
        for _ in 0..TURNS {
            let mut out_sample: Ptr = ptr::null_mut();
            // SAFETY: IMFTransform::ProcessOutput = slot 25.
            unsafe {
                if !self.provides_samples {
                    let size = self.out_size.max(self.stride as u32 * self.height.max(16) * 2);
                    let mut buf: Ptr = ptr::null_mut();
                    if (self.mf.mf_create_memory_buffer)(size, &raw mut buf) < 0 {
                        return Err("MFCreateMemoryBuffer failed for output".into());
                    }
                    if (self.mf.mf_create_sample)(&raw mut out_sample) < 0 {
                        release(buf);
                        return Err("MFCreateSample failed for output".into());
                    }
                    // IMFSample::AddBuffer = slot 42.
                    let add_buf: unsafe extern "system" fn(Ptr, Ptr) -> HResult =
                        vtable_fn(out_sample, 42);
                    let _ = add_buf(out_sample, buf);
                    release(buf);
                }
                let mut out_buf = MftOutputDataBuffer {
                    stream_id: 0,
                    sample: out_sample,
                    status: 0,
                    events: ptr::null_mut(),
                };
                let mut status = 0u32;
                let proc_out: unsafe extern "system" fn(
                    Ptr,
                    u32,
                    u32,
                    *mut MftOutputDataBuffer,
                    *mut u32,
                ) -> HResult = vtable_fn(self.mft, 25);
                let hr = proc_out(self.mft, 0, 1, &raw mut out_buf, &raw mut status);
                release(out_buf.events);
                if hr == MF_E_TRANSFORM_STREAM_CHANGE {
                    release(out_buf.sample);
                    self.pick_nv12_output()?;
                    continue;
                }
                if hr == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    release(out_buf.sample);
                    break;
                }
                if hr < 0 {
                    release(out_buf.sample);
                    return Err(format!("MediaFoundation ProcessOutput failed (0x{hr:08x})"));
                }
                let copied = self.copy_sample(out_buf.sample);
                release(out_buf.sample);
                if let Some(pic) = copied? {
                    last = Some(pic);
                }
            }
        }
        Ok(last)
    }

    unsafe fn copy_sample(&self, sample: Ptr) -> Result<Option<Picture>, String> {
        if sample.is_null() || self.width == 0 || self.height == 0 {
            return Ok(None);
        }
        // IMFSample::ConvertToContiguousBuffer = slot 41.
        let convert: unsafe extern "system" fn(Ptr, *mut Ptr) -> HResult =
            unsafe { vtable_fn(sample, 41) };
        let mut buf: Ptr = ptr::null_mut();
        if unsafe { convert(sample, &raw mut buf) } < 0 || buf.is_null() {
            return Err("IMFSample::ConvertToContiguousBuffer failed".into());
        }
        // IMFMediaBuffer::Lock = slot 3, Unlock = slot 4.
        let lock_fn: unsafe extern "system" fn(Ptr, *mut *mut u8, *mut u32, *mut u32) -> HResult =
            unsafe { vtable_fn(buf, 3) };
        let unlock_fn: unsafe extern "system" fn(Ptr) -> HResult = unsafe { vtable_fn(buf, 4) };
        let mut data_ptr: *mut u8 = ptr::null_mut();
        let mut cur_len = 0u32;
        if unsafe { lock_fn(buf, &raw mut data_ptr, ptr::null_mut(), &raw mut cur_len) } < 0 {
            unsafe { release(buf) };
            return Err("IMFMediaBuffer::Lock failed".into());
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let coded_h = self.coded_height.max(self.height) as usize;
        let stride = self.stride.max(w);
        let chroma_h = h.div_ceil(2);
        let need = stride * (coded_h + chroma_h);
        let out = if (cur_len as usize) < need || data_ptr.is_null() {
            Err("MediaFoundation NV12 buffer too short".into())
        } else {
            // SAFETY: locked buffer holds at least `need` bytes.
            let slice = unsafe { std::slice::from_raw_parts(data_ptr, cur_len as usize) };
            let y = slice[..stride * h].to_vec();
            let u = slice[stride * coded_h..stride * (coded_h + chroma_h)].to_vec();
            Ok(Some(Picture {
                width: self.width,
                height: self.height,
                y,
                u,
                v: Vec::new(),
                y_stride: stride,
                uv_stride: stride,
                chroma: Chroma::Interleaved,
                ..Picture::default()
            }))
        };
        unsafe {
            let _ = unlock_fn(buf);
            release(buf);
        }
        out
    }
}

impl Decoder for MediaFoundation {
    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        if frame.header.codec != Codec::H264 {
            return Err(format!("{} is not decoded here", frame.header.codec.name()));
        }
        let data = frame.data();
        if data.is_empty() {
            return Ok(None);
        }
        if frame.header.key
            && let Some(sps) = Sps::find(data)
        {
            let next = Some((sps.width, sps.height));
            if self.shown.is_some() && self.shown != next {
                // Reopen CMSH264DecoderMFT cleanly when stream dimensions change so the new
                // key frame is never copied using the previous size or stride.
                self.close();
                self.width = 0;
                self.height = 0;
                self.coded_height = 0;
                self.stride = 0;
            }
            self.shown = next;
        }
        if self.mft.is_null() {
            self.open()?;
        }
        let mut waited = None;
        // SAFETY: create input IMFSample with an IMFMediaBuffer holding a copy of `data`.
        unsafe {
            let mut buf: Ptr = ptr::null_mut();
            let Ok(len) = u32::try_from(data.len()) else {
                return Err("frame too large".into());
            };
            if (self.mf.mf_create_memory_buffer)(len, &raw mut buf) < 0 {
                return Err("MFCreateMemoryBuffer failed".into());
            }
            let lock_fn: unsafe extern "system" fn(
                Ptr,
                *mut *mut u8,
                *mut u32,
                *mut u32,
            ) -> HResult = vtable_fn(buf, 3);
            let unlock_fn: unsafe extern "system" fn(Ptr) -> HResult = vtable_fn(buf, 4);
            let set_len: unsafe extern "system" fn(Ptr, u32) -> HResult = vtable_fn(buf, 6);
            let mut dst: *mut u8 = ptr::null_mut();
            if lock_fn(buf, &raw mut dst, ptr::null_mut(), ptr::null_mut()) < 0 {
                release(buf);
                return Err("IMFMediaBuffer::Lock failed".into());
            }
            ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
            let _ = unlock_fn(buf);
            let _ = set_len(buf, len);

            let mut sample: Ptr = ptr::null_mut();
            if (self.mf.mf_create_sample)(&raw mut sample) < 0 {
                release(buf);
                return Err("MFCreateSample failed".into());
            }
            // IMFSample::AddBuffer = slot 42, SetSampleTime = slot 36.
            let add_buf: unsafe extern "system" fn(Ptr, Ptr) -> HResult = vtable_fn(sample, 42);
            let set_time: unsafe extern "system" fn(Ptr, i64) -> HResult = vtable_fn(sample, 36);
            let _ = add_buf(sample, buf);
            let _ = set_time(sample, self.pts_100ns);
            release(buf);
            self.pts_100ns += 166_667;

            // IMFTransform::ProcessInput = slot 24.
            let proc_in: unsafe extern "system" fn(Ptr, u32, Ptr, u32) -> HResult =
                vtable_fn(self.mft, 24);
            let mut hr = proc_in(self.mft, 0, sample, 0);
            if hr == MF_E_NOTACCEPTING {
                // It has pictures to give first.
                match self.drain_output() {
                    Ok(picture) => waited = picture,
                    Err(why) => {
                        release(sample);
                        return Err(why);
                    }
                }
                hr = proc_in(self.mft, 0, sample, 0);
            }
            release(sample);
            if hr < 0 {
                return Err(format!("IMFTransform::ProcessInput failed (0x{hr:08x})"));
            }
        }
        Ok(self.drain_output()?.or(waited))
    }

    fn reset(&mut self) {
        if !self.mft.is_null() {
            self.message(MFT_MESSAGE_COMMAND_FLUSH);
        }
    }

    fn name(&self) -> &'static str {
        "MediaFoundation"
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        self.close();
    }
}
