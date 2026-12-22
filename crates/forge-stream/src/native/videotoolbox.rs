//! **Apple's VideoToolbox**, for macOS and iOS.
//!
//! It links only the system's frameworks (`CoreFoundation`, `CoreMedia`, `CoreVideo`,
//! `VideoToolbox`), which are on every Mac, iPhone and iPad. The stream's parameter sets (for VP9, its
//! key frame's header) make a `CMVideoFormatDescription` and with it a `VTDecompressionSession`, and
//! new ones make new ones. A frame of H.264 or H.265 goes in as its slices with their lengths ahead of
//! them, as Apple's containers have them, a VP9 frame goes in as it is, and
//! the call returns once the picture is there, as NV12 at the range the stream was coded in, so that
//! nothing converts it. A session that the system took away (an app that was in the background) is
//! made again at the next key frame.

#![cfg(target_vendor = "apple")]

use std::ffi::{c_int, c_void};
use std::ptr;

use super::h264::{self, PPS, SPS};
use super::shape::{HEVC_PPS, HEVC_SPS, HEVC_VPS, hevc_kind};
use super::{Chroma, Decoder, Picture, Shape};
use crate::selkies::VideoFrame;
use crate::selkies::wire::Codec;

type CfTypeRef = *const c_void;
type CfAllocatorRef = *const c_void;
type CfDictionaryRef = *const c_void;
type CfNumberRef = *const c_void;
type CmFormatDescRef = *const c_void;
type CmBlockBufferRef = *mut c_void;
type CmSampleBufferRef = *mut c_void;
type CvPixelBufferRef = *mut c_void;
type CvImageBufferRef = *mut c_void;
type VtSessionRef = *mut c_void;
type OsStatus = i32;
type CfIndex = isize;
type FourCc = u32;

const K_CF_NUMBER_SINT32_TYPE: CfIndex = 3;
const K_CV_PIXEL_FORMAT_NV12_VIDEO: u32 = 0x3432_3076; // '420v'
const K_CV_PIXEL_FORMAT_NV12_FULL: u32 = 0x3432_3066; // '420f'
const K_CM_VIDEO_CODEC_VP9: FourCc = 0x7670_3039; // 'vp09'
const K_CM_VIDEO_CODEC_HEVC: FourCc = 0x6876_6331; // 'hvc1'
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;
const K_CM_TIME_FLAGS_VALID: u32 = 1;
/// The session is gone: `kVTInvalidSessionErr`, `kVTVideoDecoderMalfunctionErr`,
/// `kVTVideoDecoderRemovedErr` and `kVTSessionMalfunctionErr`.
const SESSION_GONE: [OsStatus; 4] = [-12903, -12911, -17690, -17691];

#[repr(C)]
#[derive(Clone, Copy)]
struct CmTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

const K_CM_TIME_INVALID: CmTime = CmTime { value: 0, timescale: 0, flags: 0, epoch: 0 };

#[repr(C)]
#[derive(Clone, Copy)]
struct CmSampleTimingInfo {
    duration: CmTime,
    presentation_time_stamp: CmTime,
    decode_time_stamp: CmTime,
}

#[repr(C)]
struct VtDecompressionOutputCallbackRecord {
    callback: unsafe extern "C" fn(
        decompression_output_ref_con: *mut c_void,
        source_frame_ref_con: *mut c_void,
        status: OsStatus,
        info_flags: u32,
        image_buffer: CvImageBufferRef,
        presentation_time_stamp: CmTime,
        presentation_duration: CmTime,
    ),
    ref_con: *mut c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorDefault: CfAllocatorRef;
    static kCFAllocatorNull: CfAllocatorRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFRelease(cf: CfTypeRef);
    fn CFNumberCreate(
        allocator: CfAllocatorRef,
        the_type: CfIndex,
        value_ptr: *const c_void,
    ) -> CfNumberRef;
    fn CFDataCreate(allocator: CfAllocatorRef, bytes: *const u8, length: CfIndex) -> CfTypeRef;
    fn CFStringCreateWithCString(
        allocator: CfAllocatorRef,
        text: *const std::ffi::c_char,
        encoding: u32,
    ) -> CfTypeRef;
    fn CFDictionaryCreate(
        allocator: CfAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: CfIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CfDictionaryRef;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        allocator: CfAllocatorRef,
        parameter_set_count: usize,
        parameter_set_pointers: *const *const u8,
        parameter_set_sizes: *const usize,
        nal_unit_header_length: c_int,
        format_description_out: *mut CmFormatDescRef,
    ) -> OsStatus;
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        allocator: CfAllocatorRef,
        parameter_set_count: usize,
        parameter_set_pointers: *const *const u8,
        parameter_set_sizes: *const usize,
        nal_unit_header_length: c_int,
        extensions: CfDictionaryRef,
        format_description_out: *mut CmFormatDescRef,
    ) -> OsStatus;
    fn CMVideoFormatDescriptionCreate(
        allocator: CfAllocatorRef,
        codec_type: FourCc,
        width: i32,
        height: i32,
        extensions: CfDictionaryRef,
        format_description_out: *mut CmFormatDescRef,
    ) -> OsStatus;
    static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: CfTypeRef;
    fn CMBlockBufferCreateWithMemoryBlock(
        structure_allocator: CfAllocatorRef,
        memory_block: *mut c_void,
        block_length: usize,
        block_allocator: CfAllocatorRef,
        custom_block_source: *const c_void,
        offset_to_data: usize,
        data_length: usize,
        flags: u32,
        block_buffer_out: *mut CmBlockBufferRef,
    ) -> OsStatus;
    fn CMSampleBufferCreateReady(
        allocator: CfAllocatorRef,
        data_buffer: CmBlockBufferRef,
        format_description: CmFormatDescRef,
        num_samples: CfIndex,
        num_sample_timing_entries: CfIndex,
        sample_timing_array: *const CmSampleTimingInfo,
        num_sample_size_entries: CfIndex,
        sample_size_array: *const usize,
        sample_buffer_out: *mut CmSampleBufferRef,
    ) -> OsStatus;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CfTypeRef;
    fn CVPixelBufferGetPixelFormatType(pixel_buffer: CvPixelBufferRef) -> FourCc;
    fn CVPixelBufferGetWidth(pixel_buffer: CvPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pixel_buffer: CvPixelBufferRef) -> usize;
    fn CVPixelBufferGetPlaneCount(pixel_buffer: CvPixelBufferRef) -> usize;
    fn CVPixelBufferLockBaseAddress(pixel_buffer: CvPixelBufferRef, lock_flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pixel_buffer: CvPixelBufferRef, unlock_flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(
        pixel_buffer: CvPixelBufferRef,
        plane_index: usize,
    ) -> *const u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(
        pixel_buffer: CvPixelBufferRef,
        plane_index: usize,
    ) -> usize;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTIsHardwareDecodeSupported(codec_type: FourCc) -> u8;
    fn VTDecompressionSessionCreate(
        allocator: CfAllocatorRef,
        video_format_description: CmFormatDescRef,
        video_decoder_specification: CfDictionaryRef,
        destination_image_buffer_attributes: CfDictionaryRef,
        output_callback: *const VtDecompressionOutputCallbackRecord,
        decompression_session_out: *mut VtSessionRef,
    ) -> OsStatus;
    fn VTDecompressionSessionDecodeFrame(
        session: VtSessionRef,
        sample_buffer: CmSampleBufferRef,
        decode_flags: u32,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OsStatus;
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: VtSessionRef) -> OsStatus;
    fn VTDecompressionSessionInvalidate(session: VtSessionRef);
}

struct OutputSlot {
    status: OsStatus,
    picture: Option<Picture>,
    error: Option<String>,
}

unsafe extern "C" fn on_frame(
    _decompression_output_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: OsStatus,
    _info_flags: u32,
    image_buffer: CvImageBufferRef,
    _pts: CmTime,
    _duration: CmTime,
) {
    if source_frame_ref_con.is_null() {
        return;
    }
    // SAFETY: `source_frame_ref_con` points to the caller's stack `OutputSlot` for the duration of
    // the synchronous `VTDecompressionSessionDecodeFrame` call.
    let slot = unsafe { &mut *source_frame_ref_con.cast::<OutputSlot>() };
    if status != 0 {
        slot.status = status;
        slot.error = Some(format!("VideoToolbox decode callback failed ({status})"));
        return;
    }
    if image_buffer.is_null() {
        return;
    }
    // SAFETY: `image_buffer` is a valid CVPixelBuffer for the duration of the callback.
    let copied = unsafe { copy_pixel_buffer(image_buffer) };
    match copied {
        Ok(pic) => slot.picture = Some(pic),
        Err(why) => slot.error = Some(why),
    }
}

/// Copies a bi-planar NV12 `CVPixelBuffer` into a [`Picture`].
///
/// # Safety
/// `buffer` must be a valid `CVPixelBufferRef`.
unsafe fn copy_pixel_buffer(buffer: CvPixelBufferRef) -> Result<Picture, String> {
    // SAFETY: read-only metadata queries on a valid CVPixelBufferRef.
    let format = unsafe { CVPixelBufferGetPixelFormatType(buffer) };
    if format != K_CV_PIXEL_FORMAT_NV12_VIDEO && format != K_CV_PIXEL_FORMAT_NV12_FULL {
        return Err(format!("VideoToolbox returned unexpected pixel format 0x{format:08x}"));
    }
    // SAFETY: read-only metadata queries.
    let width = unsafe { CVPixelBufferGetWidth(buffer) };
    let height = unsafe { CVPixelBufferGetHeight(buffer) };
    let planes = unsafe { CVPixelBufferGetPlaneCount(buffer) };
    if width == 0 || height == 0 || planes < 2 {
        return Err("VideoToolbox returned an empty pixel buffer".into());
    }
    // SAFETY: lock paired with unlock below before returning.
    let locked = unsafe { CVPixelBufferLockBaseAddress(buffer, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY) };
    if locked != 0 {
        return Err(format!("CVPixelBufferLockBaseAddress failed ({locked})"));
    }
    let result = (|| {
        // SAFETY: buffer is locked read-only above.
        let y_ptr = unsafe { CVPixelBufferGetBaseAddressOfPlane(buffer, 0) };
        let y_stride = unsafe { CVPixelBufferGetBytesPerRowOfPlane(buffer, 0) };
        let uv_ptr = unsafe { CVPixelBufferGetBaseAddressOfPlane(buffer, 1) };
        let uv_stride = unsafe { CVPixelBufferGetBytesPerRowOfPlane(buffer, 1) };
        let chroma_rows = height.div_ceil(2);
        if y_ptr.is_null()
            || uv_ptr.is_null()
            || y_stride < width
            || uv_stride < width.div_ceil(2) * 2
        {
            return Err("VideoToolbox returned invalid plane pointers or strides".into());
        }
        // SAFETY: locked planes have `stride * rows` readable bytes.
        let y = unsafe { std::slice::from_raw_parts(y_ptr, y_stride * height) }.to_vec();
        let u = unsafe { std::slice::from_raw_parts(uv_ptr, uv_stride * chroma_rows) }.to_vec();
        Ok(Picture {
            width: width as u32,
            height: height as u32,
            y,
            u,
            v: Vec::new(),
            y_stride,
            uv_stride,
            chroma: Chroma::Interleaved,
            full_range: format == K_CV_PIXEL_FORMAT_NV12_FULL,
        })
    })();
    // SAFETY: matches lock call above.
    unsafe {
        CVPixelBufferUnlockBaseAddress(buffer, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
    }
    result
}

/// A dictionary of one entry, which holds the value from then on; the caller releases it.
///
/// # Safety
/// `key` and `value` are Core Foundation's objects, and the caller gives up its value.
unsafe fn one_entry(key: CfTypeRef, value: CfTypeRef) -> CfDictionaryRef {
    // SAFETY: the caller sees to the objects; the dictionary keeps references of its own.
    unsafe {
        let dict = CFDictionaryCreate(
            kCFAllocatorDefault,
            &raw const key,
            &raw const value,
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
        if !value.is_null() {
            CFRelease(value);
        }
        dict
    }
}

/// Whether the system decodes VP9 on its hardware, which an app has to ask for once. The call is
/// macOS' from 11 on, and is looked for as iOS had it only later.
fn vp9_there() -> bool {
    static THERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *THERE.get_or_init(|| {
        const TOOLBOX: &str = "/System/Library/Frameworks/VideoToolbox.framework/VideoToolbox";
        type Register = unsafe extern "C" fn(FourCc);
        // SAFETY: a library of the system's that this links already, and its call, which takes a
        // number.
        unsafe {
            let Ok(toolbox) = libloading::Library::new(TOOLBOX) else { return false };
            let Ok(register) =
                toolbox.get::<Register>(b"VTRegisterSupplementalVideoDecoderIfAvailable\0")
            else {
                return false;
            };
            register(K_CM_VIDEO_CODEC_VP9);
            VTIsHardwareDecodeSupported(K_CM_VIDEO_CODEC_VP9) != 0
        }
    })
}

/// A format description for VP9 of 4:2:0 and eight bits, with the box (`vpcC`) that an MP4 file has.
///
/// # Safety
/// `out` has room for a reference.
unsafe fn vp9_format(shape: Shape, profile: u8, out: *mut CmFormatDescRef) -> OsStatus {
    // Version 1; the profile and the highest level; 8 bits, 4:2:0, the range; BT.709 three times;
    // and nothing to begin a decoder with.
    let depth = 8 << 4 | 1 << 1 | u8::from(shape.full_range);
    let vpcc = [1, 0, 0, 0, profile, 62, depth, 1, 1, 1, 0, 0];
    // SAFETY: Core Foundation's calls with their arguments; what they make is released once.
    unsafe {
        let data = CFDataCreate(kCFAllocatorDefault, vpcc.as_ptr(), vpcc.len() as CfIndex);
        let name = CFStringCreateWithCString(
            kCFAllocatorDefault,
            c"vpcC".as_ptr(),
            K_CF_STRING_ENCODING_UTF8,
        );
        let atoms = one_entry(name, data);
        CFRelease(name);
        let extensions =
            one_entry(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms, atoms);
        let status = CMVideoFormatDescriptionCreate(
            kCFAllocatorDefault,
            K_CM_VIDEO_CODEC_VP9,
            shape.width as i32,
            shape.height as i32,
            extensions,
            out,
        );
        CFRelease(extensions);
        status
    }
}

/// VideoToolbox's decoder of H.264, H.265 or VP9.
pub struct VideoToolbox {
    codec: Codec,
    session: VtSessionRef,
    format: CmFormatDescRef,
    /// The parameter sets, each by its kind and id, in the order they are given to the system: for
    /// VP9 its key frame's shape stands for them.
    sets: Vec<((u8, u32), Vec<u8>)>,
    shape: Option<Shape>,
    /// VP9's profile.
    profile: u8,
    pts: i64,
    started_over: bool,
}

// SAFETY: `VTDecompressionSession` is accessed exclusively via `&mut self` (one thread at a time)
// and Apple permits moving a session across threads when serialized.
unsafe impl Send for VideoToolbox {}

impl VideoToolbox {
    /// A decoder of this codec. Its session starts with the parameter sets of the first key frame.
    ///
    /// # Errors
    /// This system decodes no such codec, or not on its hardware.
    pub fn new(codec: Codec) -> Result<Self, String> {
        let there = match codec {
            Codec::H264 => true,
            // SAFETY: it takes a number and gives one.
            Codec::H265 => unsafe { VTIsHardwareDecodeSupported(K_CM_VIDEO_CODEC_HEVC) != 0 },
            Codec::Vp9 => vp9_there(),
            Codec::Av1 | Codec::Vp8 => false,
        };
        if !there {
            return Err(format!("VideoToolbox decodes no {} here", codec.name()));
        }
        Ok(Self {
            codec,
            session: ptr::null_mut(),
            format: ptr::null(),
            sets: Vec::new(),
            shape: None,
            profile: 0,
            pts: 0,
            started_over: false,
        })
    }

    fn destroy_session(&mut self) {
        // SAFETY: invalidate and release owned CoreFoundation objects.
        unsafe {
            if !self.session.is_null() {
                VTDecompressionSessionWaitForAsynchronousFrames(self.session);
                VTDecompressionSessionInvalidate(self.session);
                CFRelease(self.session);
                self.session = ptr::null_mut();
            }
            if !self.format.is_null() {
                CFRelease(self.format);
                self.format = ptr::null();
            }
        }
    }

    fn ensure_session(&mut self) -> Result<bool, String> {
        if !self.session.is_null() {
            return Ok(true);
        }
        let has = |kind| self.sets.iter().any(|((k, _), _)| *k == kind);
        let whole = match self.codec {
            Codec::H264 => has(SPS) && has(PPS),
            Codec::H265 => has(HEVC_VPS) && has(HEVC_SPS) && has(HEVC_PPS),
            _ => self.shape.is_some(),
        };
        if !whole {
            return Ok(false);
        }
        let shape = self.shape.unwrap_or_default();
        let ptrs: Vec<*const u8> = self.sets.iter().map(|(_, set)| set.as_ptr()).collect();
        let sizes: Vec<usize> = self.sets.iter().map(|(_, set)| set.len()).collect();
        let mut format: CmFormatDescRef = ptr::null();
        // SAFETY: valid parameter set pointers and sizes; 4 bytes of length ahead of each NAL unit.
        let status = unsafe {
            match self.codec {
                Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    kCFAllocatorDefault,
                    ptrs.len(),
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    &raw mut format,
                ),
                Codec::H265 => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    kCFAllocatorDefault,
                    ptrs.len(),
                    ptrs.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    ptr::null(),
                    &raw mut format,
                ),
                _ => vp9_format(shape, self.profile, &raw mut format),
            }
        };
        if status != 0 || format.is_null() {
            return Err(format!("no format description for {} ({status})", self.codec.name()));
        }

        // The stream's own range: another one would be converted to.
        let full_range = shape.full_range;
        let pix_fmt =
            if full_range { K_CV_PIXEL_FORMAT_NV12_FULL } else { K_CV_PIXEL_FORMAT_NV12_VIDEO };
        let pix_fmt = pix_fmt as i32;
        // SAFETY: create CFDictionary { kCVPixelBufferPixelFormatTypeKey: pix_fmt }.
        let attrs = unsafe {
            let num = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_SINT32_TYPE,
                (&raw const pix_fmt).cast(),
            );
            one_entry(kCVPixelBufferPixelFormatTypeKey, num)
        };
        let callback =
            VtDecompressionOutputCallbackRecord { callback: on_frame, ref_con: ptr::null_mut() };
        let mut session: VtSessionRef = ptr::null_mut();
        // SAFETY: valid format description, optional attrs dict, and callback record.
        let created = unsafe {
            let st = VTDecompressionSessionCreate(
                kCFAllocatorDefault,
                format,
                ptr::null(),
                attrs,
                &raw const callback,
                &raw mut session,
            );
            if !attrs.is_null() {
                CFRelease(attrs);
            }
            st
        };
        if created != 0 || session.is_null() {
            // SAFETY: release format description on failure.
            unsafe { CFRelease(format) };
            return Err(format!("VTDecompressionSessionCreate failed ({created})"));
        }
        self.format = format;
        self.session = session;
        Ok(true)
    }
}

impl Decoder for VideoToolbox {
    fn decode(&mut self, frame: &VideoFrame) -> Result<Option<Picture>, String> {
        if frame.header.codec != self.codec {
            return Err(format!("{} is not decoded here", frame.header.codec.name()));
        }
        let mut params_changed = false;
        if frame.header.key
            && let Some(shape) = Shape::find(self.codec, frame.data())
            && self.shape != Some(shape)
        {
            self.shape = Some(shape);
            params_changed = true;
        }
        let mut sample_data = Vec::with_capacity(frame.data().len() + 16);
        if self.codec == Codec::Vp9 {
            if frame.header.key {
                let bits = frame.data().first().map_or(0, |b| b >> 4 & 3);
                self.profile = bits >> 1 | (bits & 1) << 1;
            }
            sample_data.extend_from_slice(frame.data());
        }
        for nal in h264::nals(frame.data()).filter(|_| self.codec != Codec::Vp9) {
            let (kind, set, slice, id) = if self.codec == Codec::H264 {
                let kind = h264::kind(nal);
                (kind, matches!(kind, SPS | PPS), h264::is_slice(nal), h264::pps_id(nal))
            } else {
                let kind = hevc_kind(nal);
                let set = matches!(kind, HEVC_VPS | HEVC_SPS | HEVC_PPS);
                // Its header has a byte more.
                (kind, set, kind < 32, nal.get(1..).and_then(h264::pps_id))
            };
            if slice {
                let len = u32::try_from(nal.len()).map_err(|_| "a slice of over 4 GB")?;
                sample_data.extend_from_slice(&len.to_be_bytes());
                sample_data.extend_from_slice(nal);
            } else if set {
                let picture = matches!((self.codec, kind), (Codec::H264, PPS) | (_, HEVC_PPS));
                let key = (kind, if picture { id.unwrap_or(0) } else { 0 });
                match self.sets.iter_mut().find(|(known, _)| *known == key) {
                    Some((_, known)) if known == nal => continue,
                    Some((_, known)) => *known = nal.to_vec(),
                    None => {
                        self.sets.push((key, nal.to_vec()));
                        self.sets.sort_by_key(|(key, _)| *key);
                    }
                }
                // The picture sets are of the old sequence; the frame has the new ones too.
                if matches!((self.codec, kind), (Codec::H264, SPS) | (Codec::H265, HEVC_SPS)) {
                    self.sets.retain(|((k, _), _)| *k <= kind);
                }
                params_changed = true;
            }
        }
        if params_changed {
            self.destroy_session();
        }
        if sample_data.is_empty() {
            return Ok(None);
        }
        if !self.ensure_session()? {
            return Ok(None);
        }

        let mut block: CmBlockBufferRef = ptr::null_mut();
        // SAFETY: `sample_data` outlives the block buffer and the synchronous decode call below.
        let b_status = unsafe {
            CMBlockBufferCreateWithMemoryBlock(
                kCFAllocatorDefault,
                sample_data.as_mut_ptr().cast(),
                sample_data.len(),
                kCFAllocatorNull,
                ptr::null(),
                0,
                sample_data.len(),
                0,
                &raw mut block,
            )
        };
        if b_status != 0 || block.is_null() {
            return Err(format!("CMBlockBufferCreateWithMemoryBlock failed ({b_status})"));
        }

        let timing = CmSampleTimingInfo {
            duration: K_CM_TIME_INVALID,
            presentation_time_stamp: CmTime {
                value: self.pts,
                timescale: 60,
                flags: K_CM_TIME_FLAGS_VALID,
                epoch: 0,
            },
            decode_time_stamp: K_CM_TIME_INVALID,
        };
        self.pts += 1;
        let sample_sizes = [sample_data.len()];
        let mut sample: CmSampleBufferRef = ptr::null_mut();
        // SAFETY: valid block buffer, format description, timing info, and sample size.
        let s_status = unsafe {
            CMSampleBufferCreateReady(
                kCFAllocatorDefault,
                block,
                self.format,
                1,
                1,
                &raw const timing,
                1,
                sample_sizes.as_ptr(),
                &raw mut sample,
            )
        };
        // SAFETY: CMSampleBuffer retains `block`; release our reference.
        unsafe { CFRelease(block) };
        if s_status != 0 || sample.is_null() {
            return Err(format!("CMSampleBufferCreateReady failed ({s_status})"));
        }

        let mut slot = OutputSlot { status: 0, picture: None, error: None };
        let mut info_flags: u32 = 0;
        // SAFETY: flags = 0 decodes synchronously before returning (and we also wait just in case).
        let d_status = unsafe {
            let st = VTDecompressionSessionDecodeFrame(
                self.session,
                sample,
                0,
                (&raw mut slot).cast(),
                &raw mut info_flags,
            );
            let _ = VTDecompressionSessionWaitForAsynchronousFrames(self.session);
            CFRelease(sample);
            st
        };
        if SESSION_GONE.contains(&d_status) || SESSION_GONE.contains(&slot.status) {
            self.destroy_session();
            self.started_over = true;
        }
        if d_status != 0 {
            return Err(format!("VTDecompressionSessionDecodeFrame failed ({d_status})"));
        }
        if let Some(err) = slot.error {
            return Err(err);
        }
        Ok(slot.picture)
    }

    fn reset(&mut self) {
        self.destroy_session();
        self.sets.clear();
        self.shape = None;
        self.pts = 0;
    }

    fn started_over(&mut self) -> bool {
        std::mem::take(&mut self.started_over)
    }

    fn name(&self) -> &'static str {
        "VideoToolbox"
    }
}

impl Drop for VideoToolbox {
    fn drop(&mut self) {
        self.destroy_session();
    }
}
