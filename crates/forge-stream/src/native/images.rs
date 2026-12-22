//! **Pictures that stay on the GPU**, on Android: `MediaCodec` draws into the window of an
//! `AImageReader`, and each picture comes out as an `AHardwareBuffer`, which OpenGL and Vulkan
//! sample where it is. The processor never sees it.
//!
//! The calls are from Android 8 on (`libmediandk.so`, opened at run time).

#![cfg(target_os = "android")]

use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use ndk::hardware_buffer::{HardwareBuffer, HardwareBufferRef};

type ReaderPtr = *mut c_void;
type ImagePtr = *mut c_void;

/// `AIMAGE_FORMAT_PRIVATE`: the codec's own layout.
const FORMAT_PRIVATE: i32 = 0x22;
/// `AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE`.
const USAGE_SAMPLED: u64 = 1 << 8;
/// The pictures out at once: the one that is drawn, the one that waits to be, the one that is
/// taken now, and one that the GPU is not done with.
const MOST: i32 = 4;

#[repr(C)]
struct Listener {
    context: *mut c_void,
    came: unsafe extern "C" fn(*mut c_void, ReaderPtr),
}

struct ImageNdk {
    new_with_usage: unsafe extern "C" fn(i32, i32, i32, u64, i32, *mut ReaderPtr) -> i32,
    delete_reader: unsafe extern "C" fn(ReaderPtr),
    window: unsafe extern "C" fn(ReaderPtr, *mut *mut c_void) -> i32,
    next: unsafe extern "C" fn(ReaderPtr, *mut ImagePtr, *mut i32) -> i32,
    listen: unsafe extern "C" fn(ReaderPtr, *mut Listener) -> i32,
    delete: unsafe extern "C" fn(ImagePtr, i32),
    buffer: unsafe extern "C" fn(ImagePtr, *mut *mut c_void) -> i32,
    timestamp: unsafe extern "C" fn(ImagePtr, *mut i64) -> i32,
    crop: unsafe extern "C" fn(ImagePtr, *mut [i32; 4]) -> i32,
    _lib: libloading::Library,
}

impl ImageNdk {
    fn load() -> Result<Self, String> {
        // SAFETY: libmediandk.so is an Android system library.
        let lib = unsafe { libloading::Library::new("libmediandk.so") }
            .map_err(|e| format!("no libmediandk.so: {e}"))?;
        macro_rules! get {
            ($name:literal) => {
                // SAFETY: the type is that of the NDK's declaration; `_lib` stays open.
                *unsafe { lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("libmediandk.so has no {}: {e}", $name))?
            };
        }
        Ok(Self {
            new_with_usage: get!("AImageReader_newWithUsage"),
            delete_reader: get!("AImageReader_delete"),
            window: get!("AImageReader_getWindow"),
            next: get!("AImageReader_acquireNextImageAsync"),
            listen: get!("AImageReader_setImageListener"),
            delete: get!("AImage_deleteAsync"),
            buffer: get!("AImage_getHardwareBuffer"),
            timestamp: get!("AImage_getTimestamp"),
            crop: get!("AImage_getCropRect"),
            _lib: lib,
        })
    }
}

fn ndk() -> Result<&'static ImageNdk, String> {
    static NDK: OnceLock<Result<ImageNdk, String>> = OnceLock::new();
    NDK.get_or_init(ImageNdk::load).as_ref().map_err(Clone::clone)
}

/// What a reader's pictures go to, on a thread of the system's.
type Takes = Box<dyn Fn(Result<Image, String>) + Send + Sync>;

/// Where the codec's pictures arrive.
pub(super) struct Reader {
    ndk: &'static ImageNdk,
    reader: ReaderPtr,
    window: *mut c_void,
    this: Weak<Self>,
    takes: Takes,
}

// SAFETY: the NDK's reader and its images may be used from any thread, and the window is only
// handed to the codec.
unsafe impl Send for Reader {}
// SAFETY: as above.
unsafe impl Sync for Reader {}

unsafe extern "C" fn came(context: *mut c_void, _: ReaderPtr) {
    // SAFETY: the context is the `Reader`, whose `drop` ends the calls before it is gone.
    let reader = unsafe { &*context.cast::<Reader>() };
    // The last one is gone where nobody takes pictures any more.
    let Some(reader) = reader.this.upgrade() else { return };
    while let Some(image) = reader.next().transpose() {
        let failed = image.is_err();
        (reader.takes)(image);
        if failed {
            return;
        }
    }
}

impl Reader {
    /// A reader for pictures of this size, which `takes` is given as they come.
    pub fn new(width: u32, height: u32, takes: Takes) -> Result<Arc<Self>, String> {
        let ndk = ndk()?;
        let (mut reader, mut window) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: the calls are the NDK's, with the arguments they document.
        let made = unsafe {
            (ndk.new_with_usage)(
                width as i32,
                height as i32,
                FORMAT_PRIVATE,
                USAGE_SAMPLED,
                MOST,
                &raw mut reader,
            )
        };
        if made != 0 || reader.is_null() {
            return Err(format!("AImageReader_newWithUsage failed ({made})"));
        }
        // SAFETY: as above.
        let given = unsafe { (ndk.window)(reader, &raw mut window) };
        let this =
            Arc::new_cyclic(|this| Self { ndk, reader, window, this: Weak::clone(this), takes });
        let context: *const Self = Arc::as_ptr(&this);
        let mut listener = Listener { context: context.cast_mut().cast(), came };
        // SAFETY: as above; the reader copies the listener.
        let listens = unsafe { (ndk.listen)(reader, &raw mut listener) };
        if given != 0 || listens != 0 || window.is_null() {
            return Err(format!("the image reader has no window ({given}, {listens})"));
        }
        Ok(this)
    }

    /// The `ANativeWindow` that the codec draws into, for as long as the reader lives.
    pub const fn window(&self) -> *mut c_void {
        self.window
    }

    /// The next picture, if there is one.
    fn next(self: &Arc<Self>) -> Result<Option<Image>, String> {
        /// `AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE`.
        const NONE_YET: i32 = -30001;
        let (mut image, mut fence) = (ptr::null_mut(), -1);
        // SAFETY: the reader is this one's own, and the image and fence are given to be owned.
        let got = unsafe { (self.ndk.next)(self.reader, &raw mut image, &raw mut fence) };
        if got == NONE_YET {
            return Ok(None);
        }
        if got != 0 || image.is_null() {
            return Err(format!("the image reader gave no picture ({got})"));
        }
        let mut image = Image {
            reader: Arc::clone(self),
            image,
            buffer: NonNull::dangling(),
            time_ns: 0,
            crop: [0; 4],
            // SAFETY: a fence that is not -1 is an fd, which is the caller's.
            ready: Mutex::new((fence >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fence) })),
            drawn: Mutex::new(None),
        };
        let mut buffer = ptr::null_mut();
        let mut crop = [0; 4];
        // SAFETY: the image is alive, and each has its room.
        let read = unsafe {
            [
                (self.ndk.buffer)(image.image, &raw mut buffer),
                (self.ndk.timestamp)(image.image, &raw mut image.time_ns),
                (self.ndk.crop)(image.image, &raw mut crop),
            ]
        };
        let (Some(buffer), [0, 0, 0], true) =
            (NonNull::new(buffer), read, crop.iter().all(|&v| v >= 0))
        else {
            return Err(format!("the image reader's picture cannot be read ({read:?})"));
        };
        image.buffer = buffer;
        image.crop = crop.map(|v| v as u32);
        Ok(Some(image))
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: each image holds the reader, so none is left, and the codec that drew into its
        // window is closed before (`MediaCodec`).
        unsafe {
            let _ = (self.ndk.listen)(self.reader, ptr::null_mut());
            (self.ndk.delete_reader)(self.reader);
        }
    }
}

/// **A picture in the GPU's memory**, an `AHardwareBuffer` in the codec's own YUV layout. The codec
/// has it back when this is dropped.
pub struct Image {
    reader: Arc<Reader>,
    image: ImagePtr,
    buffer: NonNull<c_void>,
    time_ns: i64,
    /// Left, top, and the first column and row past it.
    crop: [u32; 4],
    ready: Mutex<Option<OwnedFd>>,
    drawn: Mutex<Option<OwnedFd>>,
}

// SAFETY: an `AImage` may be used from any thread, and what changes is behind a lock.
unsafe impl Send for Image {}
// SAFETY: as above.
unsafe impl Sync for Image {}

impl Image {
    /// The buffer that it is in, whose memory the GPU may sample.
    #[must_use]
    pub fn buffer(&self) -> HardwareBufferRef {
        // SAFETY: the `AHardwareBuffer` is there for as long as the image, and the reference
        // that is given has its own hold on it.
        unsafe { HardwareBuffer::from_ptr(self.buffer.cast()) }.acquire()
    }

    /// Its time in the stream, in microseconds.
    pub(super) const fn time_us(&self) -> i64 {
        self.time_ns / 1000
    }

    /// Where the shown part starts in the buffer: its column and its row.
    #[must_use]
    pub const fn corner(&self) -> (u32, u32) {
        (self.crop[0], self.crop[1])
    }

    /// The size of the shown part; nothing in both where the codec did not say.
    pub(super) const fn size(&self) -> (u32, u32) {
        let [left, top, right, bottom] = self.crop;
        (right.saturating_sub(left), bottom.saturating_sub(top))
    }

    /// The fence (a sync file) that whatever reads the buffer waits for first, once; `None` where
    /// the picture is done.
    #[must_use]
    pub fn ready(&self) -> Option<OwnedFd> {
        self.ready.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// The fence after which nothing reads the buffer any more: the codec waits for it before it
    /// draws there again.
    pub fn drawn(&self, fence: Option<OwnedFd>) {
        *self.drawn.lock().unwrap_or_else(PoisonError::into_inner) = fence;
    }
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ready = self.ready.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Image")
            .field("crop", &self.crop)
            .field("time_ns", &self.time_ns)
            .field("ready", &ready.as_ref().map(AsRawFd::as_raw_fd))
            .finish_non_exhaustive()
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let fence = self.drawn.lock().unwrap_or_else(PoisonError::into_inner).take();
        // SAFETY: the image is this one's own, and is given back once; the fence is the reader's
        // from here on.
        unsafe {
            (self.reader.ndk.delete)(self.image, fence.map_or(-1, IntoRawFd::into_raw_fd));
        }
    }
}
