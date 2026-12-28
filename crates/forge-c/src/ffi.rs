//! The C functions, for a core that [`crate::export!`] names. Each catches panics and answers
//! with an error.
//!
//! Frame-loop calls (`step`, `present`, `sound`, `motors`, `set_pointer`, `set_keys`,
//! `set_setting`) perform zero heap allocations and zero JSON serialization.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::mem::{offset_of, size_of};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use forge_app::control::{self, Code, Control, Error, Event, Target};
use forge_app::library::settings_by_name;
use forge_app::screen::{Screen, ScreenHost, SharedPicture, Sharing};
use forge_app::session::{ResetHow, Session as AppSession};
use forge_app::standalone::{
    ANALOG, AXES, Core, Input as CoreInput, Opens, PLAYERS, Pace, Pointer, SoundFeed, SoundSink,
    Waker,
};
use forge_disc::opened::{self, ReadAt, SourceOpener};
use serde_json::{Map, Value, json};

use crate::{Assets, Identity};

/// The version of the interface: major version in the upper 16 bits, minor in the lower 16
/// (`EMUFORGE_INTERFACE`).
pub const INTERFACE: u32 = 7;

/// The first minor version whose cores read their game through [`FilesC`].
pub const READS_FILES: u32 = 3;

/// Option flag (`emuforge_options.flags`): core reads/writes `settings.txt` and `controls.txt`.
pub const OPEN_FILES: u32 = 1;

/// Maximum events kept when a caller does not drain `emuforge_next_event`.
const MOST_EVENTS: usize = 256;

/// `emuforge_waker_fn`.
pub type WakerFn = unsafe extern "C" fn(*mut c_void);

/// `emuforge_options`.
#[repr(C)]
pub struct Options {
    /// Its size, as the caller has it (`sizeof(emuforge_options)`).
    pub size: u32,
    /// The game's file, UTF-8.
    pub game: *const c_char,
    /// Where its saves and states are kept, UTF-8.
    pub data_dir: *const c_char,
    /// Settings as a JSON object, or null.
    pub settings: *const c_char,
    /// Optional thread-safe waker callback for `Pace::Own` live cores.
    pub waker: Option<WakerFn>,
    /// Context pointer passed to `waker`.
    pub waker_ctx: *mut c_void,
    /// Bitmask of `OPEN_*` flags.
    pub flags: u32,
    /// What reads the game and the files beside it, or null.
    pub files: *const FilesC,
}

/// `emuforge_files`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FilesC {
    /// `sizeof(emuforge_files)`.
    pub size: u32,
    /// Host context pointer, which is thread-safe until the session closes.
    pub ctx: *mut c_void,
    /// Opens a file by its path and writes its length. It gives its number, or -1.
    pub open: Option<unsafe extern "C" fn(*mut c_void, *const c_char, *mut u64) -> i64>,
    /// Reads exactly this many bytes from an offset on. It gives 0, or -1.
    pub read: Option<unsafe extern "C" fn(*mut c_void, i64, u64, *mut u8, usize) -> c_int>,
    /// Closes a file.
    pub close: Option<unsafe extern "C" fn(*mut c_void, i64)>,
}

/// The host's files, in the core.
#[derive(Clone, Copy)]
pub(crate) struct HostFiles(FilesC);

// SAFETY: `emuforge.h` requires the functions and `ctx` to be thread-safe until `emuforge_close`.
unsafe impl Send for HostFiles {}
// SAFETY: as above.
unsafe impl Sync for HostFiles {}

/// A file of the host's.
struct HostFile {
    of: HostFiles,
    number: i64,
    size: u64,
}

impl HostFiles {
    #[cfg(test)]
    pub(crate) fn new(files: FilesC) -> Self {
        Self(files)
    }

    pub(crate) fn open(self, path: &Path) -> io::Result<Arc<dyn ReadAt>> {
        let path = CString::new(path.to_string_lossy().as_bytes()).map_err(io::Error::other)?;
        let open = self.0.open.ok_or(io::ErrorKind::Unsupported)?;
        let mut size = 0;
        // SAFETY: the host keeps to emuforge.h, and both pointers are ours.
        let number = unsafe { open(self.0.ctx, path.as_ptr(), &raw mut size) };
        if number < 0 {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(Arc::new(HostFile { of: self, number, size }))
    }
}

impl ReadAt for HostFile {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        if offset.checked_add(bytes.len() as u64).is_none_or(|end| end > self.size) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let read = self.of.0.read.ok_or(io::ErrorKind::Unsupported)?;
        // SAFETY: the host keeps to emuforge.h, and writes no more than `bytes` has.
        match unsafe { read(self.of.0.ctx, self.number, offset, bytes.as_mut_ptr(), bytes.len()) } {
            0 => Ok(()),
            _ => Err(io::Error::other("the host cannot read the game")),
        }
    }
}

impl Drop for HostFile {
    fn drop(&mut self) {
        if let Some(close) = self.of.0.close {
            // SAFETY: the number is one that the host gave, and is not used again.
            unsafe { close(self.of.0.ctx, self.number) };
        }
    }
}

/// The folder whose files the host reads, until this is dropped.
struct Provided(PathBuf, SourceOpener);

impl Provided {
    fn new(game: &Path, files: HostFiles) -> Self {
        let root = game.parent().unwrap_or(game).to_owned();
        let opener: SourceOpener = Arc::new(move |path| files.open(path));
        opened::provide_sources(&root, opener.clone());
        Self(root, opener)
    }
}

impl Drop for Provided {
    fn drop(&mut self) {
        opened::withdraw_sources(&self.0, &self.1);
    }
}

impl Options {
    /// Constructs an [`Options`] with only the core fields populated.
    #[must_use]
    pub fn new(game: *const c_char, data_dir: *const c_char, settings: *const c_char) -> Self {
        Self {
            size: size_of::<Self>() as u32,
            game,
            data_dir,
            settings,
            waker: None,
            waker_ctx: std::ptr::null_mut(),
            flags: 0,
            files: std::ptr::null(),
        }
    }
}

/// `emuforge_input`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Input {
    /// Its size, as the caller has it.
    pub size: u32,
    /// A bit for each button.
    pub buttons: u32,
    /// The sticks.
    pub axes: [i16; AXES],
    /// How far buttons are pressed.
    pub pressure: [u8; ANALOG],
}

/// `emuforge_shared_buffer` (Unix FD-based GPU sharing).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SharedBufferC {
    /// Buffer id used in [`SharedPictureC::id`].
    pub id: u32,
    /// Opaque memory file descriptor.
    pub memory_fd: i32,
    /// Allocation size in bytes.
    pub allocation: u64,
    /// Usable buffer size in bytes.
    pub size: u64,
    /// Non-zero if this is a dedicated Vulkan allocation.
    pub dedicated: u8,
    /// Binary semaphore FD signaled when a frame is ready.
    pub ready_fd: i32,
    /// Binary semaphore FD signaled when the host releases the buffer.
    pub released_fd: i32,
}

/// `emuforge_shared_picture`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SharedPictureC {
    /// Buffer id.
    pub id: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Byte offset inside the buffer.
    pub offset: u64,
    /// Row stride in bytes.
    pub stride: u32,
}

/// `emuforge_dmabuf_picture` (Unix zero-copy DMA-BUF presentation, since 0.4).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DmabufPictureC {
    /// `sizeof(emuforge_dmabuf_picture)`.
    pub size: u32,
    /// Borrowed Linux DMA-BUF file descriptor.
    pub fd: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Byte offset of the first row inside the DMA-BUF.
    pub offset: u64,
    /// Row stride in bytes.
    pub stride: u32,
    /// DRM FourCC code.
    pub drm_format: u32,
    /// DRM format modifier.
    pub modifier: u64,
}

/// `emuforge_iosurface_picture` (macOS zero-copy IOSurface presentation, since 0.6).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct IosurfacePictureC {
    /// `sizeof(emuforge_iosurface_picture)`.
    pub size: u32,
    /// Borrowed `IOSurfaceRef` pointer (`*mut c_void`).
    pub iosurface: *mut c_void,
    /// Optional global `IOSurfaceID` (`IOSurfaceGetID`), or `0`.
    pub iosurface_id: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Row stride in bytes.
    pub bytes_per_row: u32,
    /// FourCC pixel format (`0x52474241` = `'RGBA'` / `kCVPixelFormatType_32RGBA`).
    pub pixel_format: u32,
}

/// `emuforge_hardware_picture` (Android zero-copy presentation, since 0.7).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct HardwarePictureC {
    /// `sizeof(emuforge_hardware_picture)`.
    pub size: u32,
    /// Borrowed `AHardwareBuffer*`, of which the host acquires its own reference.
    pub buffer: *mut c_void,
    /// Width of the shown part in pixels.
    pub width: u32,
    /// Height of the shown part in pixels.
    pub height: u32,
    /// Column of the buffer where the shown part starts.
    pub left: u32,
    /// Row of the buffer where the shown part starts.
    pub top: u32,
    /// Non-zero for RGBA8, `0` for BT.709 YUV.
    pub rgba: c_int,
    /// Non-zero if YUV luma takes the whole byte.
    pub full_range: c_int,
    /// Sync file to wait for before reading, or `-1`. The host owns it.
    pub ready_fd: i32,
    /// Passed to `give_back`.
    pub give_back_ctx: *mut c_void,
    /// Called exactly once with the host's sync file (or `-1`), which the core owns.
    pub give_back: Option<GiveBackFn>,
}

/// `emuforge_hardware_picture.give_back`.
pub type GiveBackFn = unsafe extern "C" fn(*mut c_void, i32);

/// What a console does with a picture that the host does not show any more.
#[cfg(any(target_os = "android", all(test, unix)))]
pub(crate) type GiveBack = Box<dyn FnOnce(Option<std::os::fd::OwnedFd>) + Send>;

/// `give_back`, whose context is a boxed [`GiveBack`].
#[cfg(any(target_os = "android", all(test, unix)))]
pub(crate) unsafe extern "C" fn give_back(ctx: *mut c_void, released_fd: i32) {
    use std::os::fd::{FromRawFd, OwnedFd};
    // SAFETY: the host calls this once with the context of its picture.
    let give_back = unsafe { Box::from_raw(ctx.cast::<GiveBack>()) };
    // SAFETY: the host hands over a sync file of its own, or a negative number.
    let fd = (released_fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(released_fd) });
    guarded((), || give_back(fd));
}

/// `emuforge_screen_host`.
#[repr(C)]
pub struct ScreenHostC {
    /// `sizeof(emuforge_screen_host)`.
    pub size: u32,
    /// Host context pointer passed to every callback.
    pub ctx: *mut c_void,
    /// Maps a writable RGBA8 buffer of `width * height * 4` bytes (writes `*out_len`).
    pub map_pixels: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *mut usize) -> *mut u8>,
    /// Optional native viewport query for vector renderers. Returns 1 if available.
    pub viewport: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> c_int>,
    /// Optional GPU sharing capability query. Returns number of device UUIDs written.
    pub sharing: Option<unsafe extern "C" fn(*mut c_void, *mut [u8; 16], usize, *mut u8) -> usize>,
    /// Optional shared GPU buffer importer. Returns 0 on success (taking FD ownership).
    pub share_buffers:
        Option<unsafe extern "C" fn(*mut c_void, *const SharedBufferC, usize) -> c_int>,
    /// Optional shared GPU picture presenter. Returns 0 on success.
    pub show_shared: Option<unsafe extern "C" fn(*mut c_void, *const SharedPictureC) -> c_int>,
    /// Optional DMA-BUF capability query (since 0.4). Returns non-zero if `show_dmabuf` is active.
    pub accepts_dmabuf: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    /// Optional DMA-BUF picture consumer (since 0.4). Returns 0 on success.
    pub show_dmabuf: Option<unsafe extern "C" fn(*mut c_void, *const DmabufPictureC) -> c_int>,
    /// Optional async DMA-BUF ring capability query (since 0.5). Returns non-zero if
    /// `show_dmabuf_async` and `wait_dmabuf` are active.
    pub accepts_dmabuf_ring: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    /// Optional async DMA-BUF picture producer (since 0.5). Hands ring slot `id` (non-zero) to
    /// the host without waiting for encoding to finish. Returns 0 on success.
    pub show_dmabuf_async:
        Option<unsafe extern "C" fn(*mut c_void, u64, *const DmabufPictureC) -> c_int>,
    /// Optional async DMA-BUF slot barrier (since 0.5). Blocks until slot `id` (or all in-flight
    /// slots when `id == 0`) is no longer read by the host.
    pub wait_dmabuf: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    /// Optional macOS IOSurface capability query (since 0.6). Returns non-zero if
    /// `show_iosurface` is active.
    pub accepts_iosurface: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    /// Optional macOS IOSurface picture consumer (since 0.6). Returns 0 on success.
    pub show_iosurface:
        Option<unsafe extern "C" fn(*mut c_void, *const IosurfacePictureC) -> c_int>,
    /// Optional async macOS IOSurface ring capability query (since 0.6). Returns non-zero if
    /// `show_iosurface_async` and `wait_iosurface` are active.
    pub accepts_iosurface_ring: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    /// Optional async macOS IOSurface picture producer (since 0.6). Hands ring slot `id`
    /// (non-zero) to the host without waiting for presentation/encoding to finish. Returns 0 on
    /// success.
    pub show_iosurface_async:
        Option<unsafe extern "C" fn(*mut c_void, u64, *const IosurfacePictureC) -> c_int>,
    /// Optional async macOS IOSurface slot barrier (since 0.6). Blocks until slot `id` (or all
    /// in-flight slots when `id == 0`) is no longer read by the host.
    pub wait_iosurface: Option<unsafe extern "C" fn(*mut c_void, u64)>,
    /// Optional Android hardware picture query (since 0.7): `1` if `show_hardware` shows pictures
    /// now, `2` if it will once the app has its window, or `0`.
    pub accepts_hardware: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    /// Optional Android hardware picture consumer (since 0.7). Returns 0 on success, and gives the
    /// picture back whatever it returns.
    pub show_hardware: Option<unsafe extern "C" fn(*mut c_void, *const HardwarePictureC) -> c_int>,
}

/// `emuforge_sound_host` for zero-copy live (`Pace::Own`) core audio.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SoundHostC {
    /// `sizeof(emuforge_sound_host)`.
    pub size: u32,
    /// Host context pointer (must remain valid and thread-safe until session closes or is replaced).
    pub ctx: *mut c_void,
    /// Pushes interleaved stereo `i16` samples.
    pub push: Option<unsafe extern "C" fn(*mut c_void, *const i16, usize)>,
    /// Returns queued console frames.
    pub queued: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    /// Returns device period in console frames.
    pub period: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    /// Returns ring capacity in console frames.
    pub capacity: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
    /// Registers a drain callback invoked from the host audio thread.
    pub on_drained:
        Option<unsafe extern "C" fn(*mut c_void, unsafe extern "C" fn(*mut c_void), *mut c_void)>,
}

/// `emuforge_session`: a running game held by the caller as an opaque pointer.
pub struct Session {
    session: AppSession,
    memory: Vec<u8>,
    scratch: Vec<u8>,
    size: (u32, u32),
    /// Deferred CPU present for callers that use `emuforge_picture` instead of `emuforge_present`.
    needs_cpu_present: bool,
    events: VecDeque<Event>,
    paused: bool,
    frames: u64,
    ended: bool,
    files: Option<HostFiles>,
    /// Dropped after the session, which reads through them.
    provided: Vec<Provided>,
}

impl Session {
    /// The host reads the files beside this one too: each disc of a game can have its own folder.
    fn provide(&mut self, game: &Path) {
        if let Some(files) = self.files
            && !opened::has_source(game)
        {
            self.provided.push(Provided::new(game, files));
        }
    }

    fn event(&mut self, event: Event) {
        if self.events.len() == MOST_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn present_cpu(&mut self) -> Result<(), String> {
        let mut screen = Screen::in_memory(&mut self.memory, &mut self.scratch);
        let res = self.session.console().present(&mut screen);
        let put = screen.pixels_put();
        res?;
        if let Some(size) = put {
            self.size = size;
        }
        self.needs_cpu_present = false;
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.session.keep_saves();
    }
}

impl Control for Session {
    fn session(&self) -> &AppSession {
        &self.session
    }

    fn session_mut(&mut self) -> &mut AppSession {
        &mut self.session
    }

    fn has_app_settings(&self) -> bool {
        false
    }

    fn paused(&self) -> bool {
        self.paused || self.session.stopped().is_some()
    }

    fn frame(&self) -> u64 {
        self.frames
    }

    fn slot(&self) -> usize {
        0
    }

    fn pause(&mut self, paused: bool) {
        if self.paused != paused {
            self.paused = paused;
            self.session.console().run(!paused);
            self.event(if paused { Event::Paused } else { Event::Resumed });
        }
    }

    fn set(&mut self, setting: usize, value: i32) {
        for changed in self.session.set(setting, value) {
            let all = self.session.settings();
            if let Some(now) = all.into_iter().find(|s| s.index == changed.index) {
                self.event(Event::SettingChanged(now, changed.waits));
            }
        }
    }

    fn save_state(&mut self, to: &Target) -> Result<(), String> {
        if self.needs_cpu_present {
            let _ = self.present_cpu();
        }
        match to {
            Target::Slot(slot) => {
                let (size, rgba) = (self.size, self.memory.clone());
                self.session.save_slot(*slot, (size, &rgba))?;
            }
            Target::Path(path) => self.session.save_file(path)?,
        }
        self.event(Event::StateSaved(to.clone()));
        Ok(())
    }

    fn load_state(&mut self, from: &Target) -> Result<bool, String> {
        let differs = match from {
            Target::Slot(slot) => self.session.load_slot(*slot)?,
            Target::Path(path) => self.session.load_file(path)?,
        };
        self.session.clear_stopped();
        self.needs_cpu_present = true;
        self.event(Event::StateLoaded(from.clone()));
        Ok(differs)
    }

    fn reset(&mut self, hard: bool) -> Result<ResetHow, String> {
        let how = if !hard && self.session.reset_button() {
            ResetHow::Button
        } else {
            self.session.power_cycle()?;
            ResetHow::Power
        };
        self.needs_cpu_present = true;
        self.event(Event::Reset(how));
        Ok(how)
    }

    fn picture(&self) -> ((u32, u32), Vec<u8>) {
        (self.size, self.memory.clone())
    }

    fn screenshot_file(&self) -> PathBuf {
        let session = &self.session;
        let name =
            format!("{}-{}-{:06}.png", session.emulator().name, &session.id()[..8], self.frames);
        session.paths().screenshots.join(name)
    }

    fn quit(&mut self) {
        if !self.ended {
            self.ended = true;
            self.session.console().run(false);
            self.session.keep_saves();
            self.event(Event::GameEnded);
        }
    }
}

/// Cached static CStrings lent until library unload.
static HELLO: Mutex<Vec<(&'static str, &'static CString)>> = Mutex::new(Vec::new());
static CONTROLLER_SVG: Mutex<Vec<(&'static str, &'static CString)>> = Mutex::new(Vec::new());
static CONTROLLER_LAYOUT: Mutex<Vec<(&'static str, &'static CString)>> = Mutex::new(Vec::new());

/// Runs `work`, returning `failed` if it panics.
fn guarded<T>(failed: T, work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
        log::error!(target: "core", "a call of the C API panicked");
        failed
    })
}

/// Allocates a C string that the caller frees with `emuforge_free`.
fn give(text: String) -> *mut c_char {
    CString::new(text.replace('\0', " ")).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// Reads a UTF-8 C string from the caller, if non-null.
///
/// # Safety
/// `text` is null or points to a NUL-terminated C string.
unsafe fn text<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: the caller says it is a C string.
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

/// Borrows the mutable session behind a pointer.
///
/// # Safety
/// `session` is null or one returned by `open` and not yet closed.
unsafe fn session<'a>(session: *mut Session) -> Option<&'a mut Session> {
    // SAFETY: the caller says so.
    unsafe { session.as_mut() }
}

/// Borrows the immutable session behind a pointer.
///
/// # Safety
/// `session` is null or one returned by `open` and not yet closed.
unsafe fn session_ref<'a>(session: *mut Session) -> Option<&'a Session> {
    // SAFETY: the caller says so.
    unsafe { session.as_ref() }
}

fn cache_cstr(
    cache: &Mutex<Vec<(&'static str, &'static CString)>>,
    key: &'static str,
    make: impl FnOnce() -> Option<String>,
) -> *const c_char {
    let mut all = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, text)) = all.iter().find(|(name, _)| *name == key) {
        return text.as_ptr();
    }
    let Some(content) = make() else {
        return std::ptr::null();
    };
    let text: &'static CString =
        Box::leak(Box::new(CString::new(content.replace('\0', "")).unwrap_or_default()));
    all.push((key, text));
    text.as_ptr()
}

/// `emuforge_hello`.
pub fn hello(core: fn() -> Core, assets: fn() -> Assets) -> *const c_char {
    guarded(std::ptr::null(), || {
        let core = core();
        let assets = assets();
        cache_cstr(&HELLO, core.emulator.name, || {
            let mut val = control::hello_core(core);
            if let Some(obj) = val.as_object_mut() {
                obj.insert("abi".into(), json!(INTERFACE));
                if let Some(emu) = obj.get_mut("emulator").and_then(Value::as_object_mut) {
                    emu.insert("own_screen".into(), json!(core.emulator.own_screen));
                    let opens = match core.opens {
                        Opens::Files => "files",
                        Opens::Discs(_) => "discs",
                        Opens::Paths(_) | Opens::Loaded(_) => "paths",
                    };
                    emu.insert("opens".into(), json!(opens));
                    if !assets.system_id.is_empty() {
                        emu.insert("system_id".into(), json!(assets.system_id));
                    }
                    if !assets.system_name.is_empty() {
                        emu.insert("system_name".into(), json!(assets.system_name));
                    }
                    if !assets.license.is_empty() {
                        emu.insert("license".into(), json!(assets.license));
                    }
                    if !assets.repository.is_empty() {
                        emu.insert("repository".into(), json!(assets.repository));
                    }
                }
                // Include full per-setting metadata (on_controls, excludes, per_game) so hosts
                // can construct an exact `forge_app::standalone::Emulator` dynamically.
                let settings_meta: Vec<Value> = core
                    .emulator
                    .settings
                    .iter()
                    .map(|s| {
                        let mut m = Map::new();
                        m.insert("id".into(), json!(s.name));
                        m.insert("name".into(), json!(s.label));
                        m.insert("default".into(), json!(s.default));
                        m.insert("at_reset".into(), json!(s.at_reset));
                        m.insert("on_controls".into(), json!(s.on_controls));
                        m.insert("excludes".into(), json!(s.excludes));
                        m.insert("per_game".into(), json!(s.per_game));
                        match s.values {
                            forge_menu::Values::Toggle => {
                                m.insert("kind".into(), json!("toggle"));
                            }
                            forge_menu::Values::Choice(names) => {
                                m.insert("kind".into(), json!("choice"));
                                m.insert("choices".into(), json!(names));
                            }
                            forge_menu::Values::Range(min, max, step, unit) => {
                                m.insert("kind".into(), json!("range"));
                                m.insert("min".into(), json!(min));
                                m.insert("max".into(), json!(max));
                                m.insert("step".into(), json!(step));
                                m.insert("unit".into(), json!(unit));
                            }
                            forge_menu::Values::Files(files) => {
                                m.insert("kind".into(), json!("files"));
                                m.insert("choices".into(), json!(files.choices));
                                m.insert("folder".into(), json!(files.folder));
                            }
                        }
                        Value::Object(m)
                    })
                    .collect();
                obj.insert("settings_schema".into(), Value::Array(settings_meta));
                let buttons: Vec<Value> = core
                    .emulator
                    .buttons
                    .iter()
                    .map(|b| json!({"name": b.name, "pad": b.pad}))
                    .collect();
                obj.insert("buttons_schema".into(), Value::Array(buttons));
                obj.insert(
                    "assets".into(),
                    json!({
                        "controller_svg": assets.controller_svg.is_some(),
                        "controller_layout": assets.controller_layout.is_some(),
                        "icon_png": assets.icon_png.is_some(),
                        "identify": true,
                    }),
                );
            }
            Some(val.to_string())
        })
    })
}

/// `emuforge_controller_svg`.
pub fn controller_svg(core: fn() -> Core, assets: fn() -> Assets) -> *const c_char {
    guarded(std::ptr::null(), || {
        let name = core().emulator.name;
        cache_cstr(&CONTROLLER_SVG, name, || assets().controller_svg.map(str::to_owned))
    })
}

/// `emuforge_controller_layout`.
pub fn controller_layout(core: fn() -> Core, assets: fn() -> Assets) -> *const c_char {
    guarded(std::ptr::null(), || {
        let name = core().emulator.name;
        cache_cstr(&CONTROLLER_LAYOUT, name, || assets().controller_layout.map(str::to_owned))
    })
}

/// `emuforge_icon_png`.
///
/// # Safety
/// `size` is null or writable.
pub unsafe fn icon_png(assets: fn() -> Assets, size: *mut usize) -> *const u8 {
    guarded(std::ptr::null(), || {
        let Some(bytes) = assets().icon_png else {
            // SAFETY: caller says `size` is null or writable.
            if let Some(size) = unsafe { size.as_mut() } {
                *size = 0;
            }
            return std::ptr::null();
        };
        // SAFETY: caller says `size` is null or writable.
        if let Some(size) = unsafe { size.as_mut() } {
            *size = bytes.len();
        }
        bytes.as_ptr()
    })
}

/// `emuforge_identify`.
///
/// # Safety
/// `path` is null or a valid UTF-8 C string.
pub unsafe fn identify(
    core: fn() -> Core,
    assets: fn() -> Assets,
    path: *const c_char,
) -> *mut c_char {
    guarded(give(r#"{"error":{"code":"failed","text":"the core panicked"}}"#.into()), || {
        // SAFETY: caller says `path` is a C string or null.
        let Some(path_str) = (unsafe { text(path) }) else {
            return give(
                r#"{"error":{"code":"bad_request","text":"path is null or not UTF-8"}}"#.into(),
            );
        };
        let path = Path::new(path_str);
        let result = if let Some(func) = assets().identify {
            func(path)
        } else {
            let core = core();
            forge_app::files::read_game(path, core.emulator.files).map(|bytes| Identity {
                id: forge_app::files::game_id(&bytes),
                ..Identity::default()
            })
        };
        match result {
            Ok(identity) => give(json!({ "ok": identity }).to_string()),
            Err(why) => give(json!({ "error": { "code": "failed", "text": why } }).to_string()),
        }
    })
}

/// `emuforge_identify_through`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn identify_through(
    core: fn() -> Core,
    assets: fn() -> Assets,
    path: *const c_char,
    files: *const FilesC,
) -> *mut c_char {
    // SAFETY: the caller gives null or an `emuforge_files`, which starts with its size.
    let files = unsafe { files.as_ref() }
        .filter(|files| files.size as usize >= size_of::<FilesC>())
        .map(|files| HostFiles(*files));
    // SAFETY: the caller says `path` is a C string or null.
    let game = unsafe { text(path) }.map(Path::new);
    let _provided = files
        .zip(game)
        .filter(|(_, game)| !opened::has_source(game))
        .map(|(files, game)| Provided::new(game, files));
    // SAFETY: as above.
    unsafe { identify(core, assets, path) }
}

fn error_json(error: &Error) -> String {
    json!({"code": error.code.name(), "text": error.text}).to_string()
}

/// Send+Sync wrapper for a C waker callback + context pointer.
struct SendWaker {
    func: WakerFn,
    ctx: usize,
}

// SAFETY: `emuforge.h` requires `waker` and `waker_ctx` to be thread-safe until `emuforge_close`.
unsafe impl Send for SendWaker {}
// SAFETY: `emuforge.h` requires `waker` and `waker_ctx` to be thread-safe until `emuforge_close`.
unsafe impl Sync for SendWaker {}

/// `emuforge_open`.
///
/// # Safety
/// As `emuforge.h` says: `options` points to an `emuforge_options` of its own size, and
/// `error` is null or writable.
pub unsafe fn open(
    core: fn() -> Core,
    options: *const Options,
    error: *mut *mut c_char,
) -> *mut Session {
    let opened = guarded(Err(Error::new(Code::Failed, "the core panicked")), || {
        // SAFETY: the caller keeps to emuforge.h.
        let options =
            unsafe { options.as_ref() }.ok_or(Error::new(Code::BadRequest, "no options"))?;
        let opt_size = options.size as usize;
        let has = |end: usize| opt_size >= end;
        let bad = |what: &str| Error::new(Code::BadRequest, what.to_owned());
        let field = |end: usize, at: *const c_char| -> Option<&str> {
            // SAFETY: a field within the caller's size is its, and a C string or null.
            if has(end) { unsafe { text(at) } } else { None }
        };
        let game = field(offset_of!(Options, game) + size_of::<*const c_char>(), options.game)
            .ok_or_else(|| bad("no game"))?;
        let data =
            field(offset_of!(Options, data_dir) + size_of::<*const c_char>(), options.data_dir)
                .ok_or_else(|| bad("no data_dir"))?;
        let settings = match field(
            offset_of!(Options, settings) + size_of::<*const c_char>(),
            options.settings,
        ) {
            None => Map::new(),
            Some(json) => match serde_json::from_str(json) {
                Ok(Value::Object(map)) => map,
                _ => return Err(bad("settings are a JSON object")),
            },
        };
        let waker = if has(offset_of!(Options, waker_ctx) + size_of::<*mut c_void>()) {
            match options.waker {
                Some(func) => {
                    let sw = Arc::new(SendWaker { func, ctx: options.waker_ctx as usize });
                    make_direct_waker(sw)
                }
                None => Waker::none(),
            }
        } else {
            Waker::none()
        };
        let flags =
            if has(offset_of!(Options, flags) + size_of::<u32>()) { options.flags } else { 0 };
        let files = if has(offset_of!(Options, files) + size_of::<*const FilesC>()) {
            // SAFETY: the caller gives null or an `emuforge_files`, which starts with its size.
            unsafe { options.files.as_ref() }
                .filter(|files| files.size as usize >= size_of::<FilesC>())
                // A core that is part of the host's program finds them as the host does.
                .filter(|_| !opened::has_source(Path::new(game)))
                .map(|files| HostFiles(*files))
        } else {
            None
        };
        let provided = files.map(|files| Provided::new(Path::new(game), files));
        let core = core();
        let given = settings_by_name(core, &settings)?;
        let failed = |why: String| Error::new(Code::Failed, why);
        let session = AppSession::open(
            core,
            Path::new(game),
            Path::new(data),
            (flags & OPEN_FILES) != 0,
            &given,
            waker,
        )
        .map_err(failed)?;
        let mut s = Session {
            session,
            memory: Vec::new(),
            scratch: Vec::new(),
            size: (0, 0),
            needs_cpu_present: true,
            events: VecDeque::new(),
            paused: false,
            frames: 0,
            ended: false,
            files,
            provided: provided.into_iter().collect(),
        };
        if s.session.pace() == Pace::Steps {
            s.present_cpu().map_err(failed)?;
        }
        let (title, id) = (s.session.title().to_owned(), s.session.id().to_owned());
        s.event(Event::GameStarted { title, id });
        Ok(s)
    });
    match opened {
        Ok(session) => Box::into_raw(Box::new(session)),
        Err(e) => {
            if !error.is_null() {
                // SAFETY: the caller says that it can be written.
                unsafe { *error = give(error_json(&e)) };
            }
            std::ptr::null_mut()
        }
    }
}

fn make_direct_waker(sw: Arc<SendWaker>) -> Waker {
    // `Waker::once` is pub(crate); let's check what public constructors Waker has.
    // Using a dedicated thread-safe wake via Waker::from_fn if present, otherwise see below.
    Waker::from_fn(move || {
        // SAFETY: caller guarantees waker is thread-safe for the session lifetime.
        unsafe { (sw.func)(sw.ctx as *mut c_void) };
    })
}

/// `emuforge_close`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn close(session: *mut Session) {
    if session.is_null() {
        return;
    }
    // SAFETY: it is one that `open` gave, and it is not used again.
    let session = unsafe { Box::from_raw(session) };
    guarded((), move || drop(session));
}

/// `emuforge_pace`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn pace(session: *mut Session) -> u32 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return 0 };
    match session.session.pace() {
        Pace::Steps => 0,
        Pace::Own => 1,
    }
}

/// `emuforge_set_running`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn set_running(session: *mut Session, running: c_int) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return };
    guarded((), || session.session.console().run(running != 0));
}

/// `emuforge_session_info`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn session_info(session: *mut Session) -> *mut c_char {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null_mut() };
    guarded(std::ptr::null_mut(), || {
        let c = session.session.console_ref();
        let (about_label, about_text) = c.about();
        let axes: Vec<Value> = c
            .axes()
            .iter()
            .map(|a| json!({"names": a.names, "pad": a.pad, "keys": a.keys}))
            .collect();
        let memory: Vec<Value> = c
            .memory()
            .iter()
            .map(|m| json!({"name": m.name, "size": m.size, "about": m.about}))
            .collect();
        let info = json!({
            "title": session.session.title(),
            "id": session.session.id(),
            "about_label": about_label,
            "about_text": about_text,
            "pace": match session.session.pace() { Pace::Steps => "steps", Pace::Own => "own" },
            "rumbles": session.session.rumbles(),
            "uses_mouse": c.uses_mouse(),
            "changes_discs": c.changes_discs(),
            "axes": axes,
            "analog": session.session.analog(),
            "keys": c.keys(),
            "memory": memory,
            "sound_rate": c.sound_rate(),
            "frame_rate": c.frame_rate(),
            "square": c.square(),
            "preferred_shape": c.preferred_shape(),
        });
        give(info.to_string())
    })
}

/// `emuforge_step`.
///
/// # Safety
/// As `emuforge.h` says: `input` points to `players` inputs, each starting with its size.
pub unsafe fn step(session: *mut Session, input: *const Input, players: usize) -> c_int {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return -1 };
    let mut all = [CoreInput::default(); PLAYERS];
    let mut at = input.cast::<u8>();
    for player in all.iter_mut().take(players.min(PLAYERS)) {
        if at.is_null() {
            break;
        }
        // SAFETY: the caller gives `players` structures, each starting with its size.
        let size = unsafe { at.cast::<u32>().read_unaligned() } as usize;
        let mut given = Input { size: 0, buttons: 0, axes: [0; AXES], pressure: [0; ANALOG] };
        let known = size.min(size_of::<Input>());
        // SAFETY: as much of it as both sides know is read, and it is plain data.
        unsafe {
            std::ptr::copy_nonoverlapping(at, (&raw mut given).cast::<u8>(), known);
        }
        *player = CoreInput { buttons: given.buttons, axes: given.axes, pressure: given.pressure };
        // SAFETY: the next one is right after it.
        at = unsafe { at.add(size.max(4)) };
    }
    guarded(-1, || {
        if session.ended {
            return -1;
        }
        let was_stopped = session.session.stopped().is_some();
        match session.session.step(&all) {
            Ok(()) => {
                session.frames += 1;
                session.needs_cpu_present = true;
                0
            }
            Err(why) => {
                if !was_stopped {
                    session.event(Event::Stopped(why));
                }
                -1
            }
        }
    })
}

/// `emuforge_set_pointer`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn set_pointer(
    session: *mut Session,
    x: i32,
    y: i32,
    left: c_int,
    right: c_int,
    on_screen: c_int,
) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return };
    let dot = (on_screen != 0).then_some((x, y));
    let ptr = Pointer { dot, buttons: [left != 0, right != 0] };
    guarded((), || session.session.console().set_pointer(ptr));
}

/// `emuforge_set_keys`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn set_keys(session: *mut Session, lo: u64, hi: u64) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return };
    let held = u128::from(lo) | (u128::from(hi) << 64);
    guarded((), || session.session.console().set_keys(held));
}

/// Zero-copy [`ScreenHost`] bridge wrapping a caller-provided [`ScreenHostC`].
struct CScreenHost<'a> {
    host: &'a ScreenHostC,
    fallback: Vec<u8>,
}

impl CScreenHost<'_> {
    fn has(&self, end: usize) -> bool {
        self.host.size as usize >= end
    }

    #[cfg(target_os = "android")]
    fn hardware_answer(&self) -> c_int {
        if self.has(offset_of!(ScreenHostC, accepts_hardware) + size_of::<usize>())
            && let Some(func) = self.host.accepts_hardware
        {
            // SAFETY: caller keeps to emuforge.h.
            return unsafe { func(self.host.ctx) };
        }
        0
    }
}

impl ScreenHost for CScreenHost<'_> {
    fn map_pixels(&mut self, width: u32, height: u32) -> &mut [u8] {
        let wanted = width as usize * height as usize * 4;
        if self.has(offset_of!(ScreenHostC, map_pixels) + size_of::<usize>())
            && let Some(func) = self.host.map_pixels
        {
            let mut out_len = 0usize;
            // SAFETY: caller keeps to emuforge.h: returned pointer is valid for `out_len` bytes
            // until the end of `emuforge_present`.
            let ptr = unsafe { func(self.host.ctx, width, height, &raw mut out_len) };
            if !ptr.is_null() && out_len >= wanted {
                // SAFETY: host guaranteed `wanted` writable bytes.
                return unsafe { std::slice::from_raw_parts_mut(ptr, wanted) };
            }
        }
        self.fallback.resize(wanted, 0);
        &mut self.fallback[..]
    }

    fn viewport(&self) -> Option<(u32, u32)> {
        if self.has(offset_of!(ScreenHostC, viewport) + size_of::<usize>())
            && let Some(func) = self.host.viewport
        {
            let (mut w, mut h) = (0u32, 0u32);
            // SAFETY: caller keeps to emuforge.h.
            if unsafe { func(self.host.ctx, &raw mut w, &raw mut h) } != 0 && w > 0 && h > 0 {
                return Some((w, h));
            }
        }
        None
    }

    fn sharing(&self) -> Option<Sharing> {
        if self.has(offset_of!(ScreenHostC, sharing) + size_of::<usize>())
            && let Some(func) = self.host.sharing
        {
            let mut devices = [[0u8; 16]; 8];
            let mut driver = [0u8; 16];
            // SAFETY: caller keeps to emuforge.h.
            let count = unsafe {
                func(self.host.ctx, devices.as_mut_ptr(), devices.len(), driver.as_mut_ptr())
            };
            if count > 0 {
                let count = count.min(devices.len());
                return Some(Sharing { devices: devices[..count].to_vec(), driver });
            }
        }
        None
    }

    #[cfg(unix)]
    fn share(&mut self, buffers: Vec<forge_app::screen::SharedBuffer>) -> Result<(), String> {
        use std::os::fd::AsRawFd;
        if !self.has(offset_of!(ScreenHostC, share_buffers) + size_of::<usize>()) {
            return Err("host does not support GPU buffer sharing".into());
        }
        let Some(func) = self.host.share_buffers else {
            return Err("host does not support GPU buffer sharing".into());
        };
        let raw: Vec<SharedBufferC> = buffers
            .iter()
            .map(|b| SharedBufferC {
                id: b.id,
                memory_fd: b.memory.as_raw_fd(),
                allocation: b.allocation,
                size: b.size,
                dedicated: u8::from(b.dedicated),
                ready_fd: b.ready.as_raw_fd(),
                released_fd: b.released.as_raw_fd(),
            })
            .collect();
        // SAFETY: caller borrows the FDs during the call and duplicates any it retains.
        let rc = unsafe { func(self.host.ctx, raw.as_ptr(), raw.len()) };
        if rc == 0 { Ok(()) } else { Err("host rejected shared GPU buffers".into()) }
    }

    fn shared(&mut self, picture: SharedPicture) -> Result<(), String> {
        if !self.has(offset_of!(ScreenHostC, show_shared) + size_of::<usize>()) {
            return Err("host does not support GPU buffer sharing".into());
        }
        let Some(func) = self.host.show_shared else {
            return Err("host does not support GPU buffer sharing".into());
        };
        let c_pic = SharedPictureC {
            id: picture.id,
            width: picture.size.0,
            height: picture.size.1,
            offset: picture.offset,
            stride: picture.stride,
        };
        // SAFETY: caller keeps to emuforge.h.
        if unsafe { func(self.host.ctx, &raw const c_pic) } == 0 {
            Ok(())
        } else {
            Err("host rejected shared picture".into())
        }
    }

    #[cfg(unix)]
    fn accepts_dmabuf(&self) -> bool {
        if self.has(offset_of!(ScreenHostC, accepts_dmabuf) + size_of::<usize>())
            && let Some(func) = self.host.accepts_dmabuf
        {
            // SAFETY: caller keeps to emuforge.h.
            return unsafe { func(self.host.ctx) } != 0;
        }
        false
    }

    #[cfg(unix)]
    fn dmabuf(&mut self, picture: forge_app::screen::DmabufPicture) -> Result<(), String> {
        if !self.has(offset_of!(ScreenHostC, show_dmabuf) + size_of::<usize>()) {
            return Err("host does not support DMA-BUF pictures".into());
        }
        let Some(func) = self.host.show_dmabuf else {
            return Err("host does not support DMA-BUF pictures".into());
        };
        let c_pic = DmabufPictureC {
            size: size_of::<DmabufPictureC>() as u32,
            fd: picture.fd,
            width: picture.size.0,
            height: picture.size.1,
            offset: picture.offset,
            stride: picture.stride,
            drm_format: picture.drm_format,
            modifier: picture.modifier,
        };
        // SAFETY: caller keeps to emuforge.h.
        if unsafe { func(self.host.ctx, &raw const c_pic) } == 0 {
            Ok(())
        } else {
            Err("host rejected DMA-BUF picture".into())
        }
    }

    #[cfg(unix)]
    fn accepts_dmabuf_ring(&self) -> bool {
        if self.has(offset_of!(ScreenHostC, accepts_dmabuf_ring) + size_of::<usize>())
            && let Some(func) = self.host.accepts_dmabuf_ring
        {
            // SAFETY: caller keeps to emuforge.h.
            return unsafe { func(self.host.ctx) } != 0;
        }
        false
    }

    #[cfg(unix)]
    fn dmabuf_push(
        &mut self,
        id: u64,
        picture: forge_app::screen::DmabufPicture,
    ) -> Result<(), String> {
        if self.has(offset_of!(ScreenHostC, show_dmabuf_async) + size_of::<usize>())
            && let Some(func) = self.host.show_dmabuf_async
        {
            let c_pic = DmabufPictureC {
                size: size_of::<DmabufPictureC>() as u32,
                fd: picture.fd,
                width: picture.size.0,
                height: picture.size.1,
                offset: picture.offset,
                stride: picture.stride,
                drm_format: picture.drm_format,
                modifier: picture.modifier,
            };
            // SAFETY: caller keeps to emuforge.h.
            return if unsafe { func(self.host.ctx, id, &raw const c_pic) } == 0 {
                Ok(())
            } else {
                Err("host rejected async DMA-BUF picture".into())
            };
        }
        self.dmabuf(picture)
    }

    #[cfg(unix)]
    fn dmabuf_wait(&mut self, id: u64) {
        if self.has(offset_of!(ScreenHostC, wait_dmabuf) + size_of::<usize>())
            && let Some(func) = self.host.wait_dmabuf
        {
            // SAFETY: caller keeps to emuforge.h.
            unsafe { func(self.host.ctx, id) };
        }
    }

    #[cfg(target_os = "macos")]
    fn accepts_iosurface(&self) -> bool {
        if self.has(offset_of!(ScreenHostC, accepts_iosurface) + size_of::<usize>())
            && let Some(func) = self.host.accepts_iosurface
        {
            // SAFETY: caller keeps to emuforge.h.
            return unsafe { func(self.host.ctx) } != 0;
        }
        false
    }

    #[cfg(target_os = "macos")]
    fn iosurface(&mut self, picture: forge_app::screen::IosurfacePicture) -> Result<(), String> {
        if !self.has(offset_of!(ScreenHostC, show_iosurface) + size_of::<usize>()) {
            return Err("host does not support IOSurface pictures".into());
        }
        let Some(func) = self.host.show_iosurface else {
            return Err("host does not support IOSurface pictures".into());
        };
        let c_pic = IosurfacePictureC {
            size: size_of::<IosurfacePictureC>() as u32,
            iosurface: picture.iosurface,
            iosurface_id: picture.iosurface_id,
            width: picture.size.0,
            height: picture.size.1,
            bytes_per_row: picture.bytes_per_row,
            pixel_format: picture.pixel_format,
        };
        // SAFETY: caller keeps to emuforge.h.
        if unsafe { func(self.host.ctx, &raw const c_pic) } == 0 {
            Ok(())
        } else {
            Err("host rejected IOSurface picture".into())
        }
    }

    #[cfg(target_os = "macos")]
    fn accepts_iosurface_ring(&self) -> bool {
        if self.has(offset_of!(ScreenHostC, accepts_iosurface_ring) + size_of::<usize>())
            && let Some(func) = self.host.accepts_iosurface_ring
        {
            // SAFETY: caller keeps to emuforge.h.
            return unsafe { func(self.host.ctx) } != 0;
        }
        false
    }

    #[cfg(target_os = "macos")]
    fn iosurface_push(
        &mut self,
        id: u64,
        picture: forge_app::screen::IosurfacePicture,
    ) -> Result<(), String> {
        if self.has(offset_of!(ScreenHostC, show_iosurface_async) + size_of::<usize>())
            && let Some(func) = self.host.show_iosurface_async
        {
            let c_pic = IosurfacePictureC {
                size: size_of::<IosurfacePictureC>() as u32,
                iosurface: picture.iosurface,
                iosurface_id: picture.iosurface_id,
                width: picture.size.0,
                height: picture.size.1,
                bytes_per_row: picture.bytes_per_row,
                pixel_format: picture.pixel_format,
            };
            // SAFETY: caller keeps to emuforge.h.
            return if unsafe { func(self.host.ctx, id, &raw const c_pic) } == 0 {
                Ok(())
            } else {
                Err("host rejected async IOSurface picture".into())
            };
        }
        self.iosurface(picture)
    }

    #[cfg(target_os = "macos")]
    fn iosurface_wait(&mut self, id: u64) {
        if self.has(offset_of!(ScreenHostC, wait_iosurface) + size_of::<usize>())
            && let Some(func) = self.host.wait_iosurface
        {
            // SAFETY: caller keeps to emuforge.h.
            unsafe { func(self.host.ctx, id) };
        }
    }

    #[cfg(target_os = "android")]
    fn accepts_hardware(&self) -> bool {
        self.hardware_answer() == 1
    }

    #[cfg(target_os = "android")]
    fn awaits_window(&self) -> bool {
        self.hardware_answer() == 2
    }

    #[cfg(target_os = "android")]
    fn hardware(&mut self, picture: forge_app::screen::HardwarePicture) -> Result<(), String> {
        use std::os::fd::IntoRawFd;
        if !self.has(offset_of!(ScreenHostC, show_hardware) + size_of::<usize>()) {
            return Err("host does not support hardware pictures".into());
        }
        let Some(func) = self.host.show_hardware else {
            return Err("host does not support hardware pictures".into());
        };
        let c_pic = HardwarePictureC {
            size: size_of::<HardwarePictureC>() as u32,
            buffer: picture.buffer.as_ptr().cast(),
            width: picture.size.0,
            height: picture.size.1,
            left: picture.corner.0,
            top: picture.corner.1,
            rgba: c_int::from(picture.rgba),
            full_range: c_int::from(picture.full_range),
            ready_fd: picture.ready.map_or(-1, IntoRawFd::into_raw_fd),
            give_back_ctx: Box::into_raw(Box::new(picture.give_back)).cast(),
            give_back: Some(give_back),
        };
        // SAFETY: caller keeps to emuforge.h, and `picture.buffer` is held until this returns.
        if unsafe { func(self.host.ctx, &raw const c_pic) } == 0 {
            Ok(())
        } else {
            Err("host rejected hardware picture".into())
        }
    }
}

/// `emuforge_present`: zero-copy presentation into a host screen callback table.
/// Returns `1` if a new picture was presented, `0` if unchanged, `-1` on error.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn present(session: *mut Session, host: *const ScreenHostC) -> c_int {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return -1 };
    // SAFETY: the caller keeps to emuforge.h.
    let Some(host) = (unsafe { host.as_ref() }) else { return -1 };
    guarded(-1, || {
        let mut bridge = CScreenHost { host, fallback: Vec::new() };
        let mut screen = Screen::with_host(&mut bridge, &mut session.memory, &mut session.scratch);
        let res = session.session.console().present(&mut screen);
        let had_picture = screen.has_picture();
        if let Some(size) = screen.pixels_put() {
            session.size = size;
        }
        session.needs_cpu_present = false;
        match res {
            Ok(()) => c_int::from(had_picture),
            Err(why) => {
                session.session.stop_with(why.clone());
                session.event(Event::Stopped(why));
                -1
            }
        }
    })
}

/// `emuforge_picture`: CPU fallback returning lent RGBA8 bytes.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn picture(session: *mut Session, width: *mut u32, height: *mut u32) -> *const u8 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null() };
    guarded(std::ptr::null(), || {
        if session.needs_cpu_present && session.present_cpu().is_err() {
            return std::ptr::null();
        }
        let (w, h) = session.size;
        // SAFETY: caller gives writable pointers or null.
        unsafe {
            if let Some(width) = width.as_mut() {
                *width = w;
            }
            if let Some(height) = height.as_mut() {
                *height = h;
            }
        }
        session.memory.as_ptr()
    })
}

/// `emuforge_sound`: ZERO-COPY lent stereo `i16` pointer for stepped cores.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn sound(session: *mut Session, frames: *mut usize, rate: *mut f64) -> *const i16 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return std::ptr::null() };
    guarded(std::ptr::null(), || {
        let c = session.session.console_ref();
        let samples = c.sound();
        let per_second = c.sound_rate();
        // SAFETY: caller gives writable pointers or null.
        unsafe {
            if let Some(frames) = frames.as_mut() {
                *frames = samples.len() / 2;
            }
            if let Some(rate) = rate.as_mut() {
                *rate = per_second;
            }
        }
        samples.as_ptr()
    })
}

type DrainCallback = Arc<dyn Fn() + Send + Sync>;

/// Zero-copy [`SoundSink`] forwarding a live core's audio thread straight to [`SoundHostC`].
struct CSoundSink {
    host: SoundHostC,
    drained: Mutex<Option<Box<DrainCallback>>>,
}

// SAFETY: `emuforge.h` guarantees `SoundHostC` callbacks and `ctx` are thread-safe.
unsafe impl Send for CSoundSink {}
// SAFETY: `emuforge.h` guarantees `SoundHostC` callbacks and `ctx` are thread-safe.
unsafe impl Sync for CSoundSink {}

unsafe extern "C" fn drain_trampoline(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` points to the `Arc<dyn Fn() + Send + Sync>` stored inside `CSoundSink::drained`.
    let cb = unsafe { &*(ctx.cast::<Arc<dyn Fn() + Send + Sync>>()) };
    cb();
}

impl SoundSink for CSoundSink {
    fn push(&self, samples: &[i16]) {
        if let Some(func) = self.host.push {
            // SAFETY: caller guarantees `push` is thread-safe for the session lifetime.
            unsafe { func(self.host.ctx, samples.as_ptr(), samples.len()) };
        }
    }

    fn queued(&self) -> usize {
        self.host.queued.map_or(0, |func| {
            // SAFETY: caller guarantees `queued` is thread-safe.
            unsafe { func(self.host.ctx) }
        })
    }

    fn period(&self) -> usize {
        self.host.period.map_or(512, |func| {
            // SAFETY: caller guarantees `period` is thread-safe.
            unsafe { func(self.host.ctx) }
        })
    }

    fn capacity(&self) -> usize {
        self.host.capacity.map_or(16384, |func| {
            // SAFETY: caller guarantees `capacity` is thread-safe.
            unsafe { func(self.host.ctx) }
        })
    }

    fn on_drained(&self, drained: Arc<dyn Fn() + Send + Sync>) {
        let Some(func) = self.host.on_drained else { return };
        let mut slot = self.drained.lock().unwrap_or_else(PoisonError::into_inner);
        let boxed = Box::new(drained);
        let ptr: *mut c_void = (&raw const *boxed).cast_mut().cast();
        // SAFETY: `boxed` stays pinned on the heap inside `slot` until replaced or dropped.
        unsafe { func(self.host.ctx, drain_trampoline, ptr) };
        *slot = Some(boxed);
    }
}

/// `emuforge_set_sound_host`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn set_sound_host(session: *mut Session, host: *const SoundHostC) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return };
    // SAFETY: the caller keeps to emuforge.h.
    let Some(host) = (unsafe { host.as_ref() }) else { return };
    let host_copy = *host;
    guarded((), || {
        let sink = Arc::new(CSoundSink { host: host_copy, drained: Mutex::new(None) });
        session.session.console().sound_feed(SoundFeed::from_sink(sink));
    });
}

/// `emuforge_frame_rate`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn frame_rate(session: *mut Session) -> f64 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return 0.0 };
    guarded(0.0, || session.session.console_ref().frame_rate())
}

/// `emuforge_square`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn square(session: *mut Session) -> f64 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return 4.0 / 3.0 };
    guarded(4.0 / 3.0, || session.session.console_ref().square())
}

/// `emuforge_preferred_shape`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn preferred_shape(session: *mut Session) -> f64 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return 0.0 };
    guarded(0.0, || session.session.console_ref().preferred_shape().unwrap_or(0.0))
}

/// `emuforge_controller`.
///
/// # Safety
/// As `emuforge.h` says: `name` has room for `size` bytes.
pub unsafe fn controller(session: *mut Session, name: *mut c_char, size: usize) -> usize {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return 0 };
    guarded(0, || {
        let is = session.session.console_ref().controller().unwrap_or_default();
        if !name.is_null() {
            // SAFETY: the caller gives room for `size` bytes, and no more are written.
            unsafe { name.cast::<u8>().copy_from_nonoverlapping(is.as_ptr(), is.len().min(size)) };
        }
        is.len()
    })
}

/// `emuforge_plug`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn plug(session: *mut Session, players: u32) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return };
    let plugged = std::array::from_fn(|player| players >> player & 1 != 0);
    guarded((), || session.session.plug(plugged, false));
}

/// `emuforge_set_rumble_enabled`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn set_rumble_enabled(session: *mut Session, on: c_int) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return };
    guarded((), || session.session.console().set_rumble(on != 0));
}

/// `emuforge_motors`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn motors(session: *mut Session, player: u32, low: *mut f32, high: *mut f32) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return };
    let [lo, hi] = guarded([0.0, 0.0], || session.session.console_ref().motors(player as usize));
    // SAFETY: caller gives writable pointers or null.
    unsafe {
        if let Some(low) = low.as_mut() {
            *low = lo;
        }
        if let Some(high) = high.as_mut() {
            *high = hi;
        }
    }
}

/// `emuforge_set_setting`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn set_setting(session: *mut Session, index: u32, value: i32) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return };
    guarded((), || session.session.console().set(index as usize, value));
}

/// `emuforge_shows_setting`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn shows_setting(session: *mut Session, index: u32) -> c_int {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return 0 };
    c_int::from(guarded(true, || session.session.console_ref().shows_setting(index as usize)))
}

/// `emuforge_reset_button`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn reset_button(session: *mut Session) -> c_int {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return 0 };
    c_int::from(guarded(false, || session.session.console().reset()))
}

/// `emuforge_save`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn save(session: *mut Session, size: *mut usize) -> *mut u8 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null_mut() };
    let Some(state) = guarded(None, || session.session.console().save().ok()) else {
        return std::ptr::null_mut();
    };
    let state = state.into_boxed_slice();
    // SAFETY: caller gives writable pointer or null.
    if let Some(size) = unsafe { size.as_mut() } {
        *size = state.len();
    }
    Box::into_raw(state).cast::<u8>()
}

/// `emuforge_load`.
///
/// # Safety
/// As `emuforge.h` says: `state` has `size` bytes.
pub unsafe fn load(session: *mut Session, state: *const u8, size: usize) -> c_int {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return -1 };
    if state.is_null() {
        return -1;
    }
    // SAFETY: caller says `state` has `size` bytes.
    let state = unsafe { std::slice::from_raw_parts(state, size) };
    guarded(-1, || match session.session.load_raw_state(state, None) {
        Ok(_) => {
            session.session.clear_stopped();
            session.needs_cpu_present = true;
            0
        }
        Err(_) => -1,
    })
}

/// `emuforge_save_into`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn save_into(
    session: *mut Session,
    files_dir: *const c_char,
    size: *mut usize,
    files_json: *mut *mut c_char,
) -> *mut u8 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null_mut() };
    // SAFETY: caller says `files_dir` is a C string or null.
    let dir = unsafe { text(files_dir) }.map(Path::new);
    let saved = guarded(None, || match dir {
        Some(dir) => session.session.console().save_into(dir).ok(),
        None => session.session.console().save().ok().map(|s| (s, Vec::new())),
    });
    let Some((state, needs)) = saved else {
        return std::ptr::null_mut();
    };
    let state = state.into_boxed_slice();
    // SAFETY: caller gives writable pointers or null.
    unsafe {
        if let Some(size) = size.as_mut() {
            *size = state.len();
        }
        if let Some(files_json) = files_json.as_mut() {
            *files_json = give(json!(needs).to_string());
        }
    }
    Box::into_raw(state).cast::<u8>()
}

/// `emuforge_load_from`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn load_from(
    session: *mut Session,
    state: *const u8,
    size: usize,
    files_dir: *const c_char,
) -> c_int {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return -1 };
    if state.is_null() {
        return -1;
    }
    // SAFETY: caller says `state` has `size` bytes.
    let state = unsafe { std::slice::from_raw_parts(state, size) };
    // SAFETY: caller says `files_dir` is a C string or null.
    let dir = unsafe { text(files_dir) }.map(Path::new);
    guarded(-1, || match session.session.console().load_from(state, dir) {
        Ok(()) => {
            session.session.clear_stopped();
            session.needs_cpu_present = true;
            0
        }
        Err(_) => -1,
    })
}

/// `emuforge_save_data`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn save_data(session: *mut Session, size: *mut usize) -> *const u8 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return std::ptr::null() };
    guarded(std::ptr::null(), || {
        let Some(data) = session.session.battery() else {
            // SAFETY: caller gives writable pointer or null.
            if let Some(size) = unsafe { size.as_mut() } {
                *size = 0;
            }
            return std::ptr::null();
        };
        // SAFETY: caller gives writable pointer or null.
        if let Some(size) = unsafe { size.as_mut() } {
            *size = data.len();
        }
        data.as_ptr()
    })
}

/// `emuforge_load_save_data`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn load_save_data(session: *mut Session, data: *const u8, size: usize) -> c_int {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return -1 };
    if data.is_null() && size > 0 {
        return -1;
    }
    // SAFETY: caller guarantees `data` has `size` bytes.
    let slice = if size == 0 { &[] } else { unsafe { std::slice::from_raw_parts(data, size) } };
    guarded(-1, || if session.session.load_battery(slice) { 0 } else { -1 })
}

/// `emuforge_card_data`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn card_data(session: *mut Session, port: u32, size: *mut usize) -> *const u8 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { session_ref(session) }) else { return std::ptr::null() };
    guarded(std::ptr::null(), || {
        let Some(data) = session.session.console_ref().card(port as usize) else {
            // SAFETY: caller gives writable pointer or null.
            if let Some(size) = unsafe { size.as_mut() } {
                *size = 0;
            }
            return std::ptr::null();
        };
        // SAFETY: caller gives writable pointer or null.
        if let Some(size) = unsafe { size.as_mut() } {
            *size = data.len();
        }
        data.as_ptr()
    })
}

/// `emuforge_call`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn call(session: *mut Session, call: *const c_char) -> *mut c_char {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null_mut() };
    // SAFETY: a C string, or null.
    let Some(call) = (unsafe { text(call) }) else {
        return give(r#"{"error":{"code":"bad_request","text":"the call is not UTF-8"}}"#.into());
    };
    let failed = r#"{"error":{"code":"failed","text":"the core panicked"}}"#.to_owned();
    give(guarded(failed, || {
        control::respond(call, |call| {
            if let (Some("insert_disc"), Some(path)) =
                (call.get("call").and_then(Value::as_str), call.get("path").and_then(Value::as_str))
            {
                session.provide(Path::new(path));
            }
            control::answer(session, call)
        })
    }))
}

/// `emuforge_next_event`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn next_event(session: *mut Session) -> *mut c_char {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null_mut() };
    session.events.pop_front().map_or(std::ptr::null_mut(), |e| give(e.json().to_string()))
}

/// `emuforge_free`.
///
/// # Safety
/// As `emuforge.h` says: text that a function here gave, once.
pub unsafe fn free(text: *mut c_char) {
    if !text.is_null() {
        // SAFETY: it was made by `CString::into_raw`.
        drop(unsafe { CString::from_raw(text) });
    }
}

/// `emuforge_free_bytes`.
///
/// # Safety
/// As `emuforge.h` says: bytes that `emuforge_save` or `emuforge_save_into` gave, with size, once.
pub unsafe fn free_bytes(bytes: *mut u8, size: usize) {
    if !bytes.is_null() {
        // SAFETY: it was a boxed slice of this size.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(bytes, size)) });
    }
}
