//! Where a console puts its picture: **nothing is copied that does not have to be.**
//!
//! A core that draws on the CPU writes its picture once, into memory that the app gives it
//! ([`Screen::pixels`]). In a window, that is memory of the GPU's driver, so the picture is not
//! copied again on its way to the screen. A core that draws on the GPU with Vulkan shares buffers
//! with the app's OpenGL ([`Screen::share`]): the picture never leaves the GPU. A core that puts
//! nothing there says "the same as before", and the app shows its last picture again without
//! uploading anything.
//!
//! The menu does not take part: it is drawn on the CPU only when it changes, and blended over
//! the picture.

#[cfg(unix)]
use std::os::fd::{OwnedFd, RawFd};

#[cfg(not(target_family = "wasm"))]
use crate::video::Video;

/// One buffer of a GPU's memory that a core shares with the app, which imports it once. Its
/// [`SharedPicture`]s are rows of RGBA, eight bits each, with the top row first.
///
/// **How the two take turns.** After the core has written a picture into the buffer, it
/// releases the buffer to `VK_QUEUE_FAMILY_EXTERNAL` and signals `ready` in the same
/// submission. The app waits on `ready` once, before it first draws that picture. When the app
/// shows anything else after it (another shared picture, pixels, or the core's next set of
/// buffers), it signals `released` once and flushes. So a buffer that the core handed out in one
/// call is released before the second call after it begins. Before the core writes the buffer
/// again, it waits on `released` and takes the buffer back from `VK_QUEUE_FAMILY_EXTERNAL`.
#[cfg(unix)]
#[derive(Debug)]
pub struct SharedBuffer {
    /// The core's name for it, in [`SharedPicture::id`].
    pub id: u32,
    /// The memory, exported as an opaque file descriptor (`VK_KHR_external_memory_fd`).
    pub memory: OwnedFd,
    /// The size of the allocation, in bytes.
    pub allocation: u64,
    /// The size of the buffer, in bytes, from the start of the memory.
    pub size: u64,
    /// Whether the memory is a dedicated allocation of this buffer.
    pub dedicated: bool,
    /// A binary semaphore, exported as an opaque file descriptor: the core signals it when a
    /// picture in the buffer is done.
    pub ready: OwnedFd,
    /// A binary semaphore, exported likewise: the app signals it when it no longer reads the
    /// buffer.
    pub released: OwnedFd,
}

/// DRM FourCC `AB24`: R,G,B,A bytes in little-endian memory (matching `Screen::pixels`).
#[cfg(unix)]
pub const DRM_FORMAT_ABGR8888: u32 = 0x3432_4241;

/// Pitch-linear DRM format modifier (`DRM_FORMAT_MOD_LINEAR`).
#[cfg(unix)]
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// One frame in GPU memory exported as a Linux DRM PRIME DMA-BUF, for a zero-copy consumer such as
/// a hardware video encoder (VA-API or NVENC).
///
/// The host consumes (or encodes) the picture before [`ScreenHost::dmabuf`] returns, so the core
/// keeps ownership of `fd` across frames and may reuse the backing buffer once the call returns.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufPicture {
    /// Borrowed Linux DMA-BUF file descriptor valid for the duration of [`ScreenHost::dmabuf`].
    pub fd: RawFd,
    /// Picture dimensions `(width, height)` in pixels.
    pub size: (u32, u32),
    /// Byte offset of the first row inside the DMA-BUF.
    pub offset: u64,
    /// Row stride in bytes (4 bytes per pixel, aligned for GPU encoders).
    pub stride: u32,
    /// DRM FourCC code (for example [`DRM_FORMAT_ABGR8888`]).
    pub drm_format: u32,
    /// DRM format modifier (for example [`DRM_FORMAT_MOD_LINEAR`]).
    pub modifier: u64,
}

/// FourCC `RGBA` (`kCVPixelFormatType_32RGBA`): R,G,B,A bytes in memory, matching
/// `MTLPixelFormatRGBA8Unorm` and `Screen::pixels`.
#[cfg(target_os = "macos")]
pub const IOSURFACE_FORMAT_RGBA8: u32 = 0x5247_4241;

/// One frame in macOS GPU memory backed by a shared `IOSurfaceRef` (for example exported from
/// MoltenVK via `VK_EXT_metal_objects`), for zero-copy Metal presentation or hardware encoding.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IosurfacePicture {
    /// Borrowed `IOSurfaceRef` pointer (`*mut c_void`) valid for the duration of
    /// [`ScreenHost::iosurface`] or until [`ScreenHost::iosurface_wait`] returns for its ring slot.
    pub iosurface: *mut std::ffi::c_void,
    /// Optional global `IOSurfaceID` (`IOSurfaceGetID`), or `0` if local-only.
    pub iosurface_id: u32,
    /// Picture dimensions `(width, height)` in pixels.
    pub size: (u32, u32),
    /// Row stride in bytes (`IOSurfaceGetBytesPerRow`).
    pub bytes_per_row: u32,
    /// FourCC pixel format (for example [`IOSURFACE_FORMAT_RGBA8`]).
    pub pixel_format: u32,
}

/// **One picture in Android's shared graphics memory** (an `AHardwareBuffer`), such as a hardware
/// video decoder or Vulkan renderer makes: the GPU draws it from where it is. By default it is
/// BT.709 YUV in the layout of whoever made it; set `rgba: true` for an RGBA8 buffer.
#[cfg(target_os = "android")]
pub struct HardwarePicture {
    /// The buffer, whose memory the GPU may sample. It is not written until the picture is given
    /// back.
    pub buffer: ndk::hardware_buffer::HardwareBufferRef,
    /// The shown part's dots in a row, and its rows.
    pub size: (u32, u32),
    /// The column and the row of the buffer where the shown part starts.
    pub corner: (u32, u32),
    /// Whether luma takes the whole byte, and not 16 to 235 (ignored when `rgba` is true).
    pub full_range: bool,
    /// Whether the buffer already holds RGBA8 pixels (drawn directly via `samplerExternalOES`
    /// without YUV-to-RGB conversion).
    pub rgba: bool,
    /// The fence (a sync file) that the GPU waits for before it reads the buffer.
    pub ready: Option<OwnedFd>,
    /// Gives the picture back when another is shown, with the fence after which the app does not
    /// read it any more. A picture that is not shown is dropped with this.
    pub give_back: Box<dyn FnOnce(Option<OwnedFd>) + Send>,
}

#[cfg(target_os = "android")]
impl HardwarePicture {
    /// Wraps a raw Android `AHardwareBuffer*` holding RGBA8 pixels, acquiring an additional
    /// reference that lives until the picture is dropped.
    ///
    /// # Safety
    /// `raw` must be a valid, live `AHardwareBuffer*` whose memory may be sampled by OpenGL ES
    /// once `ready` (if any) has signaled, and stays valid until `give_back` is called.
    #[expect(unsafe_code, reason = "acquires an NDK HardwareBufferRef from a raw AHardwareBuffer*")]
    pub unsafe fn rgba_from_raw(
        raw: std::ptr::NonNull<std::ffi::c_void>,
        size: (u32, u32),
        ready: Option<OwnedFd>,
        give_back: Box<dyn FnOnce(Option<OwnedFd>) + Send>,
    ) -> Self {
        // SAFETY: the caller guarantees `raw` is a live `AHardwareBuffer*`.
        let buffer =
            unsafe { ndk::hardware_buffer::HardwareBuffer::from_ptr(raw.cast()) }.acquire();
        Self { buffer, size, corner: (0, 0), full_range: true, rgba: true, ready, give_back }
    }
}

/// **One picture in dma-bufs**, such as a hardware video decoder makes: the GPU draws it from where it
/// is. It is NV12 and BT.709, in the layout of whoever made it, who is done with it.
#[cfg(target_os = "linux")]
pub struct HardwarePicture {
    /// Its luma (`R8`) and its chroma (`GR88`).
    pub planes: [HardwarePlane; 2],
    /// Its dots in a row, and its rows.
    pub size: (u32, u32),
    /// Whether luma takes the whole byte, and not 16 to 235.
    pub full_range: bool,
    /// Keeps the memory as it is, and the fds open. It is dropped once the app does not read the
    /// picture any more.
    pub holds: Box<dyn std::any::Any + Send>,
}

/// One plane of a [`HardwarePicture`], as `EGL_EXT_image_dma_buf_import` takes it.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug)]
pub struct HardwarePlane {
    /// The dma-buf, open for as long as the picture is held.
    pub fd: std::os::fd::RawFd,
    /// Its pixel format and the layout of its memory, as DRM names them.
    pub format: u32,
    /// See `format`.
    pub modifier: u64,
    /// Where it starts, in bytes.
    pub offset: u32,
    /// From one row to the next, in bytes.
    pub pitch: u32,
}

/// A picture in a [`SharedBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedPicture {
    /// Which buffer it is in.
    pub id: u32,
    /// Its dots in a row, and its rows.
    pub size: (u32, u32),
    /// Where its first row starts in the buffer, in bytes: a multiple of 4.
    pub offset: u64,
    /// From the start of one row to the next, in bytes: a multiple of 4.
    pub stride: u32,
}

/// One Metal buffer (`MTLBuffer`) and pair of `MTLSharedEvent`s exported by a
/// MoltenVK core (`VK_EXT_metal_objects`) for zero-copy Metal presentation on macOS.
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub struct MetalSharedBuffer {
    /// The core's identifier for this buffer, referenced by [`MetalSharedPicture::id`].
    pub id: u32,
    /// Non-null borrowed `MTLBuffer` pointer retained by [`Video::import_metal`].
    pub(crate) mtl_buffer: std::ptr::NonNull<std::ffi::c_void>,
    /// Buffer capacity in bytes.
    pub size: u64,
    /// Non-null borrowed `MTLSharedEvent` signaled by the core when a frame is ready.
    pub(crate) ready: std::ptr::NonNull<std::ffi::c_void>,
    /// Non-null borrowed `MTLSharedEvent` signaled by Metal once it finishes reading this buffer.
    pub(crate) released: std::ptr::NonNull<std::ffi::c_void>,
}

#[cfg(target_os = "macos")]
// SAFETY: Objective-C Metal handles (`MTLBuffer`, `MTLSharedEvent`) are
// thread-safe reference-counted Cocoa objects kept alive by the exporting ring
// until retained by `Video::import_metal`.
#[expect(unsafe_code, reason = "thread-safe Metal handles passed to Video::import_metal")]
unsafe impl Send for MetalSharedBuffer {}

#[cfg(target_os = "macos")]
impl MetalSharedBuffer {
    /// Wraps raw borrowed `MTLBuffer` and `MTLSharedEvent` pointers exported
    /// via `VK_EXT_metal_objects`. Returns `None` if any pointer is null.
    ///
    /// # Safety
    /// `mtl_buffer` must be a live `id<MTLBuffer>` of at least `size` bytes,
    /// and `ready` / `released` must be live `id<MTLSharedEvent>` instances
    /// valid through [`Screen::share_metal`] (where Metal retains them).
    #[expect(
        unsafe_code,
        reason = "validates and wraps raw Metal pointers from VK_EXT_metal_objects"
    )]
    pub unsafe fn from_raw(
        id: u32,
        mtl_buffer: *mut std::ffi::c_void,
        size: u64,
        ready: *mut std::ffi::c_void,
        released: *mut std::ffi::c_void,
    ) -> Option<Self> {
        Some(Self {
            id,
            mtl_buffer: std::ptr::NonNull::new(mtl_buffer)?,
            size,
            ready: std::ptr::NonNull::new(ready)?,
            released: std::ptr::NonNull::new(released)?,
        })
    }
}

/// Picture coordinates and timeline event values inside a [`MetalSharedBuffer`].
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetalSharedPicture {
    /// Buffer id matching [`MetalSharedBuffer::id`].
    pub id: u32,
    /// Picture dimensions `(width, height)` in pixels.
    pub size: (u32, u32),
    /// Byte offset of the first row inside the buffer (multiple of 4).
    pub offset: u32,
    /// Row stride in bytes (multiple of 4).
    pub stride: u32,
    /// `MTLSharedEvent` value signaled on `ready` when the core finished writing.
    pub ready_value: u64,
    /// `MTLSharedEvent` value Metal must signal on `released` when done reading.
    pub released_value: u64,
}

/// The GPU that the app draws with, as Vulkan names it (`VkPhysicalDeviceIDProperties`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sharing {
    /// The UUIDs of its devices.
    pub devices: Vec<[u8; 16]>,
    /// The UUID of its driver.
    pub driver: [u8; 16],
}

impl Sharing {
    /// Whether a Vulkan device with these UUIDs can share buffers with the app: only one of the
    /// same driver can, as both have to see the memory in the same way.
    pub fn accepts(&self, device: [u8; 16], driver: [u8; 16]) -> bool {
        driver == self.driver && self.devices.contains(&device)
    }
}

/// What the console put on the screen in one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// Pixels of this size.
    Pixels((u32, u32)),
    /// A host-rendered binary GPU command packet with its 4-byte format tag and logical size.
    GpuPacket {
        /// FourCC format tag identifying the packet layout (for example `*b"VEC1"`).
        format: [u8; 4],
        /// Logical frame dimensions `(width, height)` for aspect ratio and pointer mapping.
        size: (u32, u32),
    },
    /// A shared picture.
    #[cfg(not(target_family = "wasm"))]
    Shared(SharedPicture),
    /// A zero-copy Metal shared buffer picture on macOS.
    #[cfg(target_os = "macos")]
    MetalShared(MetalSharedPicture),
    /// A zero-copy Linux DMA-BUF picture.
    #[cfg(all(unix, not(target_family = "wasm")))]
    Dmabuf(DmabufPicture),
    /// A zero-copy macOS IOSurface picture.
    #[cfg(target_os = "macos")]
    Iosurface((u32, u32)),
    /// A picture of this size in Android's shared graphics memory.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    Hardware((u32, u32)),
}

impl Shown {
    pub(crate) fn size(self) -> (u32, u32) {
        match self {
            Shown::Pixels(size) | Shown::GpuPacket { size, .. } => size,
            #[cfg(not(target_family = "wasm"))]
            Shown::Shared(picture) => picture.size,
            #[cfg(target_os = "macos")]
            Shown::MetalShared(picture) => picture.size,
            #[cfg(all(unix, not(target_family = "wasm")))]
            Shown::Dmabuf(picture) => picture.size,
            #[cfg(target_os = "macos")]
            Shown::Iosurface(size) => size,
            #[cfg(any(target_os = "android", target_os = "linux"))]
            Shown::Hardware(size) => size,
        }
    }
}

/// **Where a host outside `forge-app` receives pictures directly** (for example, `forge-c`
/// forwarding `Console::present` straight into a dynamic host's mapped GPU buffer or Vulkan
/// shared memory with zero extra copies).
pub trait ScreenHost {
    /// Returns writable RGBA8 pixel storage of `width * height * 4` bytes.
    fn map_pixels(&mut self, width: u32, height: u32) -> &mut [u8];

    /// Optional native picture viewport `(width, height)` for resolution-independent renderers.
    fn viewport(&self) -> Option<(u32, u32)> {
        None
    }

    /// Whether this host accepts binary GPU command packets identified by the 4-byte `format`
    /// tag (for example `*b"VEC1"`).
    fn accepts_gpu_packet(&self, _format: [u8; 4]) -> bool {
        false
    }

    /// Returns a reusable byte buffer into which the core writes one GPU command packet in
    /// `format` with logical dimensions `size`, or `None` if unsupported.
    fn gpu_packet_buf(&mut self, _format: [u8; 4], _size: (u32, u32)) -> Option<&mut Vec<u8>> {
        None
    }

    /// Which GPU the host draws with, if it can import Vulkan external memory buffers.
    fn sharing(&self) -> Option<Sharing> {
        None
    }

    /// Imports a new set of shared GPU buffers.
    ///
    /// # Errors
    /// The host cannot import the buffers.
    #[cfg(unix)]
    fn share(&mut self, _buffers: Vec<SharedBuffer>) -> Result<(), String> {
        Err("this host does not support shared GPU buffers".into())
    }

    /// Shows a picture in a previously shared GPU buffer.
    ///
    /// # Errors
    /// The buffer id is unknown or too small.
    fn shared(&mut self, _picture: SharedPicture) -> Result<(), String> {
        Err("this host does not support shared GPU buffers".into())
    }

    /// Whether this host accepts zero-copy Linux DMA-BUF pictures via [`Self::dmabuf`].
    #[cfg(unix)]
    fn accepts_dmabuf(&self) -> bool {
        false
    }

    /// Consumes one zero-copy Linux DMA-BUF picture before returning.
    ///
    /// # Errors
    /// The host cannot import or encode the DMA-BUF.
    #[cfg(unix)]
    fn dmabuf(&mut self, _picture: DmabufPicture) -> Result<(), String> {
        Err("this host does not support DMA-BUF pictures".into())
    }

    /// Whether this host accepts asynchronous DMA-BUF ring submissions via [`Self::dmabuf_push`]
    /// and [`Self::dmabuf_wait`].
    #[cfg(unix)]
    fn accepts_dmabuf_ring(&self) -> bool {
        false
    }

    /// Submits one DMA-BUF picture from ring slot `id` (non-zero) for asynchronous consumption.
    ///
    /// The core keeps the backing fd open and unwritten until [`Self::dmabuf_wait`] returns for
    /// `id` (or `0` for all in-flight slots). Defaults to synchronous [`Self::dmabuf`].
    ///
    /// # Errors
    /// The host cannot accept or encode the DMA-BUF.
    #[cfg(unix)]
    fn dmabuf_push(&mut self, _id: u64, picture: DmabufPicture) -> Result<(), String> {
        self.dmabuf(picture)
    }

    /// Blocks until the host has finished reading DMA-BUF slot `id` (or all in-flight slots when
    /// `id == 0`). No-op for synchronous hosts.
    #[cfg(unix)]
    fn dmabuf_wait(&mut self, _id: u64) {}

    /// Whether this host shows Android hardware pictures via [`Self::hardware`] now.
    #[cfg(target_os = "android")]
    fn accepts_hardware(&self) -> bool {
        false
    }

    /// Whether this host shows Android hardware pictures, and its window is still to come or is
    /// away while the app is behind another.
    #[cfg(target_os = "android")]
    fn awaits_window(&self) -> bool {
        false
    }

    /// Shows one Android hardware picture until another is shown.
    ///
    /// # Errors
    /// The host has no window, or cannot draw such pictures.
    #[cfg(target_os = "android")]
    fn hardware(&mut self, _picture: HardwarePicture) -> Result<(), String> {
        Err("this host does not support hardware pictures".into())
    }

    /// Whether this host accepts zero-copy macOS `IOSurface` pictures via [`Self::iosurface`].
    #[cfg(target_os = "macos")]
    fn accepts_iosurface(&self) -> bool {
        false
    }

    /// Consumes one zero-copy macOS `IOSurface` picture before returning.
    ///
    /// # Errors
    /// The host cannot import or encode the `IOSurface`.
    #[cfg(target_os = "macos")]
    fn iosurface(&mut self, _picture: IosurfacePicture) -> Result<(), String> {
        Err("this host does not support IOSurface pictures".into())
    }

    /// Whether this host accepts asynchronous macOS `IOSurface` ring submissions via
    /// [`Self::iosurface_push`] and [`Self::iosurface_wait`].
    #[cfg(target_os = "macos")]
    fn accepts_iosurface_ring(&self) -> bool {
        false
    }

    /// Submits one macOS `IOSurface` picture from ring slot `id` (non-zero) for asynchronous
    /// presentation or encoding. Defaults to synchronous [`Self::iosurface`].
    ///
    /// # Errors
    /// The host cannot accept the `IOSurface`.
    #[cfg(target_os = "macos")]
    fn iosurface_push(&mut self, _id: u64, picture: IosurfacePicture) -> Result<(), String> {
        self.iosurface(picture)
    }

    /// Blocks until the host has finished reading macOS `IOSurface` slot `id` (or all in-flight
    /// slots when `id == 0`). No-op for synchronous hosts.
    #[cfg(target_os = "macos")]
    fn iosurface_wait(&mut self, _id: u64) {}
}

/// Where a console puts the picture of the frame that it ran, in [`Console::present`]
/// (crate::standalone::Console::present). It puts one there, or none for "the same as before".
pub struct Screen<'a> {
    #[cfg(not(target_family = "wasm"))]
    video: Option<&'a mut Video>,
    /// Optional external host (such as `forge-c`) receiving pictures directly without extra copies.
    host: Option<&'a mut dyn ScreenHost>,
    /// The pixels when there is no window.
    memory: &'a mut Vec<u8>,
    /// What the older [`Console::draw`](crate::standalone::Console::draw) writes into.
    pub(crate) scratch: &'a mut Vec<u8>,
    shown: Option<Shown>,
}

impl<'a> Screen<'a> {
    /// A screen in a window, or without one, for whatever runs a console by itself.
    /// [`Screen::done`] ends it, and [`Video::show`] draws what was put there.
    #[cfg(not(target_family = "wasm"))]
    pub fn new(
        video: Option<&'a mut Video>,
        memory: &'a mut Vec<u8>,
        scratch: &'a mut Vec<u8>,
    ) -> Self {
        Self { video, host: None, memory, scratch, shown: None }
    }

    /// A screen backed by an external [`ScreenHost`] (zero-copy bridge for `forge-c`).
    pub fn with_host(
        host: &'a mut dyn ScreenHost,
        memory: &'a mut Vec<u8>,
        scratch: &'a mut Vec<u8>,
    ) -> Self {
        #[cfg(not(target_family = "wasm"))]
        {
            Self { video: None, host: Some(host), memory, scratch, shown: None }
        }
        #[cfg(target_family = "wasm")]
        {
            Self { host: Some(host), memory, scratch, shown: None }
        }
    }

    /// A screen without a window, which keeps the pixels in `memory`: for tests, and for whatever runs a console without one.
    /// [`Console::present`](crate::standalone::Console::present)'s default uses `scratch`.
    pub fn in_memory(memory: &'a mut Vec<u8>, scratch: &'a mut Vec<u8>) -> Self {
        #[cfg(not(target_family = "wasm"))]
        {
            Self::new(None, memory, scratch)
        }
        #[cfg(target_family = "wasm")]
        {
            Self { host: None, memory, scratch, shown: None }
        }
    }

    /// Memory for a picture of this size, with four bytes for each dot (red, green, blue and
    /// 255), the top row first and no gaps. **Write it from start to end, once, and do not read
    /// it:** in a window it is the driver's memory, which can be slow to read, and what is in it
    /// before is not the last picture.
    pub fn pixels(&mut self, width: u32, height: u32) -> &mut [u8] {
        self.shown = Some(Shown::Pixels((width, height)));
        let bytes = width as usize * height as usize * 4;
        if let Some(host) = &mut self.host {
            return host.map_pixels(width, height);
        }
        #[cfg(not(target_family = "wasm"))]
        if let Some(video) = &mut self.video {
            return video.map_pixels((width, height));
        }
        self.memory.resize(bytes, 0);
        &mut self.memory[..]
    }

    /// The pixel size `(width, height)` of the picture area in the current window (after applying
    /// the active aspect ratio), or `None` when there is no window or it is minimized.
    ///
    /// Resolution-independent renderers (such as vector displays) can use this to render directly
    /// at native 1:1 display pixels for any arbitrary or fractional window size.
    pub fn viewport(&self) -> Option<(u32, u32)> {
        if let Some(host) = &self.host {
            return host.viewport().filter(|&(w, h)| w > 0 && h > 0);
        }
        #[cfg(not(target_family = "wasm"))]
        {
            self.video
                .as_ref()
                .map(|video| video.picture_viewport())
                .filter(|&(w, h)| w > 0 && h > 0)
        }
        #[cfg(target_family = "wasm")]
        {
            None
        }
    }

    /// Whether the active host accepts binary GPU command packets in this 4-byte format tag
    /// (for example `*b"VEC1"` for resolution-independent vector frames).
    #[must_use]
    pub fn accepts_gpu_packet(&self, format: [u8; 4]) -> bool {
        self.host.as_ref().is_some_and(|host| host.accepts_gpu_packet(format))
    }

    /// Requests the host's reusable buffer for one binary GPU command packet in `format` with
    /// logical frame dimensions `size` (used for aspect ratio and pointer mapping).
    ///
    /// Returns `None` when the host does not accept `format`, allowing the core to fall back to
    /// [`Self::pixels`]. When `Some`, the buffer is cleared while preserving capacity, and the
    /// frame is marked as presented.
    pub fn gpu_packet(&mut self, format: [u8; 4], size: (u32, u32)) -> Option<&mut Vec<u8>> {
        let host = self.host.as_deref_mut()?;
        let buf = host.gpu_packet_buf(format, size)?;
        buf.clear();
        self.shown = Some(Shown::GpuPacket { format, size });
        Some(buf)
    }

    /// Which GPU the app draws with, if it can share buffers with a core on it: only in a
    /// window, and only where its OpenGL has `GL_EXT_memory_object_fd`, `GL_EXT_semaphore_fd`
    /// and texture buffers.
    pub fn sharing(&self) -> Option<Sharing> {
        if let Some(host) = &self.host {
            return host.sharing();
        }
        #[cfg(not(target_family = "wasm"))]
        {
            self.video.as_ref().and_then(|video| video.sharing())
        }
        #[cfg(target_family = "wasm")]
        {
            None
        }
    }

    /// Imports a new set of buffers, after the app has dropped all that it had (without
    /// signaling them). It is done before a picture in them is shown.
    ///
    /// # Errors
    /// There is no window, or OpenGL cannot import them. Then the app has no buffers, and the
    /// core gives pixels instead.
    #[cfg(unix)]
    pub fn share(&mut self, buffers: Vec<SharedBuffer>) -> Result<(), String> {
        if let Some(host) = &mut self.host {
            return host.share(buffers);
        }
        match &mut self.video {
            Some(video) => video.import(buffers),
            None => Err("there is no window to share buffers with".into()),
        }
    }

    /// Shows a picture in a buffer that was shared.
    ///
    /// OpenGL waits on the buffer's `ready` semaphore when this succeeds, and only signals its
    /// `released` semaphore once a later [`Self::shared`] or [`Self::pixels`] call replaces it.
    /// Cores that queue shared frames before presenting them must never treat a discarded,
    /// unpresented buffer as released by OpenGL (consume its signaled `ready` semaphore on the
    /// producer queue or recreate the ring instead).
    ///
    /// # Errors
    /// No buffer has its id, or it is too small for the picture.
    pub fn shared(&mut self, picture: SharedPicture) -> Result<(), String> {
        if let Some(host) = &mut self.host {
            host.shared(picture)?;
            #[cfg(not(target_family = "wasm"))]
            {
                self.shown = Some(Shown::Shared(picture));
            }
            return Ok(());
        }
        #[cfg(not(target_family = "wasm"))]
        if let Some(video) = &mut self.video {
            video.show_shared(picture)?;
            self.shown = Some(Shown::Shared(picture));
            return Ok(());
        }
        #[cfg(target_family = "wasm")]
        let _ = picture;
        Err("there is no window to share buffers with".into())
    }

    /// Returns `true` when a Metal window is active and can present zero-copy
    /// [`MetalSharedBuffer`] frames without CPU RGBA readback.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn supports_metal_sharing(&self) -> bool {
        self.video.is_some()
    }

    /// Returns the Metal `MTLDevice.registryID` of the active macOS window so
    /// a Vulkan/MoltenVK core can confirm both sides share the same GPU.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn metal_device_registry_id(&self) -> Option<u64> {
        self.video.as_ref().map(|video| video.metal_device_registry_id())
    }

    /// Imports a ring of zero-copy [`MetalSharedBuffer`]s (`MTLBuffer` +
    /// `MTLSharedEvent`s) into the macOS Metal renderer.
    ///
    /// # Errors
    /// Returns an error when no Metal window is active or a buffer does not
    /// belong to the active Metal device.
    #[cfg(target_os = "macos")]
    pub fn share_metal(&mut self, buffers: Vec<MetalSharedBuffer>) -> Result<(), String> {
        match &mut self.video {
            Some(video) => video.import_metal(buffers),
            None => Err("there is no Metal window to share buffers with".into()),
        }
    }

    /// Presents one zero-copy frame from a previously imported [`MetalSharedBuffer`].
    ///
    /// # Errors
    /// Returns an error when no Metal window is active or `picture` references
    /// an unknown or undersized buffer.
    #[cfg(target_os = "macos")]
    pub fn show_metal(&mut self, picture: MetalSharedPicture) -> Result<(), String> {
        let Some(video) = &mut self.video else {
            return Err("there is no Metal window to share buffers with".into());
        };
        video.show_metal(picture)?;
        self.shown = Some(Shown::MetalShared(picture));
        Ok(())
    }

    /// Whether there is a window for [`Self::hardware`] now. The system gives it some time after the
    /// start, and takes it while the app is behind another: a picture in the GPU's memory waits.
    #[cfg(target_os = "android")]
    #[must_use]
    pub fn has_window(&self) -> bool {
        self.host.as_ref().map_or(self.video.is_some(), |host| host.accepts_hardware())
    }

    /// Whether the window is still to come, or is away while the app is behind another: a console
    /// drops its picture for [`Self::hardware`] then, and gives the next one. It is `false` for a
    /// [`ScreenHost`] that takes no such pictures at all.
    #[cfg(target_os = "android")]
    #[must_use]
    pub fn awaits_window(&self) -> bool {
        self.host.as_ref().map_or(self.video.is_none(), |host| host.awaits_window())
    }

    /// Shows a picture that a decoder left in the GPU's memory, which is drawn from where it is until
    /// another is shown.
    ///
    /// # Errors
    /// There is no window, or its OpenGL cannot draw such pictures: they have to be pixels.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    pub fn hardware(&mut self, picture: HardwarePicture) -> Result<(), String> {
        #[cfg(target_os = "android")]
        if let Some(host) = &mut self.host {
            let size = picture.size;
            host.hardware(picture)?;
            self.shown = Some(Shown::Hardware(size));
            return Ok(());
        }
        let Some(video) = &mut self.video else {
            return Err("there is no window to draw the picture in".into());
        };
        let size = picture.size;
        video.show_hardware(picture)?;
        self.shown = Some(Shown::Hardware(size));
        Ok(())
    }

    /// Whether the active host accepts zero-copy Linux DMA-BUF pictures via [`Self::dmabuf`].
    #[cfg(unix)]
    #[must_use]
    pub fn accepts_dmabuf(&self) -> bool {
        self.host.as_ref().is_some_and(|host| host.accepts_dmabuf())
    }

    /// Hands a zero-copy Linux DMA-BUF picture to the host, which finishes reading it before this
    /// call returns.
    ///
    /// # Errors
    /// The host does not accept DMA-BUF pictures, or importing/encoding failed.
    #[cfg(unix)]
    pub fn dmabuf(&mut self, picture: DmabufPicture) -> Result<(), String> {
        if let Some(host) = &mut self.host {
            host.dmabuf(picture)?;
            #[cfg(not(target_family = "wasm"))]
            {
                self.shown = Some(Shown::Dmabuf(picture));
            }
            return Ok(());
        }
        Err("this host does not support DMA-BUF pictures".into())
    }

    /// Whether the active host supports asynchronous DMA-BUF ring submissions via
    /// [`Self::dmabuf_push`] and [`Self::dmabuf_wait`].
    #[cfg(unix)]
    #[must_use]
    pub fn accepts_dmabuf_ring(&self) -> bool {
        self.host.as_ref().is_some_and(|host| host.accepts_dmabuf_ring())
    }

    /// Hands a DMA-BUF picture from ring slot `id` (non-zero) to the host for asynchronous
    /// encoding (falling back to synchronous [`Self::dmabuf`] when the host has no async ring).
    ///
    /// The core must call [`Self::dmabuf_wait`] for `id` before overwriting the buffer, and
    /// `dmabuf_wait(0)` before destroying or reallocating its backing buffers.
    ///
    /// # Errors
    /// The host does not accept DMA-BUF pictures, or importing/encoding failed.
    #[cfg(unix)]
    pub fn dmabuf_push(&mut self, id: u64, picture: DmabufPicture) -> Result<(), String> {
        if let Some(host) = &mut self.host {
            host.dmabuf_push(id, picture)?;
            #[cfg(not(target_family = "wasm"))]
            {
                self.shown = Some(Shown::Dmabuf(picture));
            }
            return Ok(());
        }
        Err("this host does not support DMA-BUF pictures".into())
    }

    /// Blocks until the host's async consumer has finished reading DMA-BUF slot `id` (or all
    /// in-flight DMA-BUF slots when `id == 0`).
    #[cfg(unix)]
    pub fn dmabuf_wait(&mut self, id: u64) {
        if let Some(host) = &mut self.host {
            host.dmabuf_wait(id);
        }
    }

    /// Whether the active window or host accepts zero-copy macOS `IOSurface` pictures.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn accepts_iosurface(&self) -> bool {
        if let Some(host) = &self.host {
            return host.accepts_iosurface();
        }
        self.video.is_some()
    }

    /// Hands a zero-copy macOS `IOSurface` picture to the active host or Metal window.
    ///
    /// # Errors
    /// Neither a Metal window nor an IOSurface-capable host is active, or import failed.
    #[cfg(target_os = "macos")]
    pub fn iosurface(&mut self, picture: IosurfacePicture) -> Result<(), String> {
        if let Some(host) = &mut self.host {
            host.iosurface(picture)?;
            self.shown = Some(Shown::Iosurface(picture.size));
            return Ok(());
        }
        if let Some(video) = &mut self.video {
            video.show_iosurface(0, picture)?;
            self.shown = Some(Shown::Iosurface(picture.size));
            return Ok(());
        }
        Err("this host does not support IOSurface pictures".into())
    }

    /// Whether the active window or host supports asynchronous macOS `IOSurface` ring
    /// submissions via [`Self::iosurface_push`] and [`Self::iosurface_wait`].
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn accepts_iosurface_ring(&self) -> bool {
        if let Some(host) = &self.host {
            return host.accepts_iosurface_ring();
        }
        self.video.is_some()
    }

    /// Submits one macOS `IOSurface` picture from ring slot `id` (non-zero) for asynchronous
    /// zero-copy presentation or encoding.
    ///
    /// # Errors
    /// Neither a Metal window nor an IOSurface-capable host is active, or import failed.
    #[cfg(target_os = "macos")]
    pub fn iosurface_push(&mut self, id: u64, picture: IosurfacePicture) -> Result<(), String> {
        if let Some(host) = &mut self.host {
            host.iosurface_push(id, picture)?;
            self.shown = Some(Shown::Iosurface(picture.size));
            return Ok(());
        }
        if let Some(video) = &mut self.video {
            video.show_iosurface(id, picture)?;
            self.shown = Some(Shown::Iosurface(picture.size));
            return Ok(());
        }
        Err("this host does not support IOSurface pictures".into())
    }

    /// Blocks until the active Metal window or async host has finished reading macOS `IOSurface`
    /// slot `id` (or all in-flight slots when `id == 0`).
    #[cfg(target_os = "macos")]
    pub fn iosurface_wait(&mut self, id: u64) {
        if let Some(host) = &mut self.host {
            host.iosurface_wait(id);
            return;
        }
        if let Some(video) = &mut self.video {
            video.wait_iosurface(id);
        }
    }

    /// Whether the console presented a new picture (either pixels or a shared GPU buffer).
    #[must_use]
    pub fn has_picture(&self) -> bool {
        self.shown.is_some()
    }

    /// **The size of the pixels that the console put here,** if it put pixels: none is "the same
    /// as before", or a picture that is shared. For whatever runs a console without a window.
    pub fn pixels_put(&self) -> Option<(u32, u32)> {
        match self.shown {
            Some(Shown::Pixels(size)) => Some(size),
            _ => None,
        }
    }

    /// Ends the picture, and gives the size of a new one.
    pub fn done(self) -> Option<(u32, u32)> {
        self.finish().map(Shown::size)
    }

    /// What was put there, after the console is done.
    pub(crate) fn finish(self) -> Option<Shown> {
        #[cfg(not(target_family = "wasm"))]
        if let (Some(video), Some(Shown::Pixels(_))) = (self.video, self.shown) {
            video.upload_pixels();
        }
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_device_of_the_same_driver_shares() {
        let sharing = Sharing { devices: vec![[1; 16], [2; 16]], driver: [9; 16] };
        assert!(sharing.accepts([2; 16], [9; 16]));
        assert!(!sharing.accepts([3; 16], [9; 16]));
        assert!(!sharing.accepts([1; 16], [8; 16]));
    }

    #[test]
    fn without_a_window_pixels_are_kept_in_memory() {
        let (mut memory, mut scratch) = (Vec::new(), Vec::new());
        let mut screen = Screen::new(None, &mut memory, &mut scratch);
        assert!(screen.viewport().is_none());
        assert!(screen.sharing().is_none());
        screen.pixels(2, 1).copy_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        let picture = SharedPicture { id: 0, size: (1, 1), offset: 0, stride: 4 };
        assert!(screen.shared(picture).is_err());
        assert_eq!(screen.finish(), Some(Shown::Pixels((2, 1))));
        assert_eq!(memory, [1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn a_console_that_puts_nothing_there_says_the_same_as_before() {
        let (mut memory, mut scratch) = (vec![7; 4], Vec::new());
        let screen = Screen::new(None, &mut memory, &mut scratch);
        assert_eq!(screen.finish(), None);
        assert_eq!(memory, [7; 4]);
    }

    #[test]
    fn host_accepting_gpu_packets_receives_reused_packet_buffer() {
        struct PacketHost {
            pixels: Vec<u8>,
            packet: Vec<u8>,
        }
        impl ScreenHost for PacketHost {
            fn map_pixels(&mut self, width: u32, height: u32) -> &mut [u8] {
                self.pixels.resize(width as usize * height as usize * 4, 0);
                &mut self.pixels
            }
            fn viewport(&self) -> Option<(u32, u32)> {
                Some((1920, 2560))
            }
            fn accepts_gpu_packet(&self, format: [u8; 4]) -> bool {
                format == *b"VEC1"
            }
            fn gpu_packet_buf(
                &mut self,
                format: [u8; 4],
                _size: (u32, u32),
            ) -> Option<&mut Vec<u8>> {
                (format == *b"VEC1").then_some(&mut self.packet)
            }
        }

        let mut host = PacketHost { pixels: Vec::new(), packet: vec![9, 9, 9] };
        let (mut unused, mut scratch) = (Vec::new(), Vec::new());
        let mut screen = Screen::with_host(&mut host, &mut unused, &mut scratch);
        assert_eq!(screen.viewport(), Some((1920, 2560)));
        assert!(screen.accepts_gpu_packet(*b"VEC1"));
        assert!(!screen.accepts_gpu_packet(*b"PS1G"));
        assert!(screen.gpu_packet(*b"PS1G", (320, 240)).is_none());

        let buf = screen.gpu_packet(*b"VEC1", (480, 640)).expect("VEC1 accepted");
        assert!(buf.is_empty(), "previous frame bytes are cleared before writing");
        buf.extend_from_slice(b"VEC1test");
        assert_eq!(screen.finish(), Some(Shown::GpuPacket { format: *b"VEC1", size: (480, 640) }));
        assert_eq!(host.packet, b"VEC1test");
    }
}
