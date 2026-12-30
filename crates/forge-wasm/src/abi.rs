//! Flat WebAssembly ABI functions backed by [`forge_app::library::Library`].

use std::alloc::{Layout, alloc as rust_alloc, dealloc as rust_dealloc};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use forge_app::control::{Code, Error};
use forge_app::library::Library;
use forge_app::standalone::{CompanionFiles, Core, Input, PLAYERS, Pointer};
use forge_disc::opened::{self, ReadAt, SourceOpener};
use serde_json::{Map, Value, json};

/// The version of the emuforge interface: major version in the upper 16 bits (`0.1`).
pub const INTERFACE: u32 = 1;

/// One running game exposed to a WebAssembly host.
pub struct Session {
    library: Library,
    inputs: [Input; PLAYERS],
    sound: Vec<i16>,
    save_buf: Vec<u8>,
    call_buf: Vec<u8>,
    event_buf: Vec<u8>,
    /// Dropped after the library, which reads through them.
    files: Vec<Files>,
}

static HELLO: Mutex<Vec<(&'static str, &'static [u8])>> = Mutex::new(Vec::new());
static LAST_ERROR: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static MOUNTS: Mutex<Vec<(String, Arc<[u8]>)>> = Mutex::new(Vec::new());

fn set_error(error: &Error) {
    let text = json!({ "code": error.code.name(), "text": error.text }).to_string();
    *LAST_ERROR.lock().unwrap_or_else(PoisonError::into_inner) = text.into_bytes();
}

fn hello_bytes(core: fn() -> Core) -> &'static [u8] {
    let core = core();
    let mut all = HELLO.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, bytes)) = all.iter().find(|(name, _)| *name == core.emulator.name) {
        return bytes;
    }
    let text = forge_app::control::hello_core(core).to_string();
    let leaked: &'static [u8] = Box::leak(text.into_bytes().into_boxed_slice());
    all.push((core.emulator.name, leaked));
    leaked
}

/// Allocates `len` bytes aligned to 16 bytes in linear memory.
pub fn alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::null_mut();
    }
    let Ok(layout) = Layout::from_size_align(len, 16) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `len > 0` and alignment 16 is a valid power of two.
    unsafe { rust_alloc(layout) }
}

/// Frees memory previously returned by [`alloc`].
///
/// # Safety
/// `ptr` must have been returned by [`alloc`] with the exact same `len`.
pub unsafe fn dealloc(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    if let Ok(layout) = Layout::from_size_align(len, 16) {
        // SAFETY: caller guarantees `ptr` came from `alloc(len)`.
        unsafe { rust_dealloc(ptr, layout) };
    }
}

/// Sets the host's local wall-clock time on WebAssembly.
pub fn set_time(seconds: u64) {
    #[cfg(target_family = "wasm")]
    forge_app::clock::set_local_time(seconds);
    #[cfg(not(target_family = "wasm"))]
    let _ = seconds;
}

/// Mounts a named companion file in memory for subsequent [`open`] calls.
///
/// # Safety
/// Every `(ptr, len)` pair with `len > 0` must point to valid readable bytes.
pub unsafe fn mount_file(
    name_ptr: *const u8,
    name_len: usize,
    data_ptr: *const u8,
    data_len: usize,
) {
    // SAFETY: caller guarantees valid readable slices for all non-empty buffers.
    let name_raw = unsafe { bytes(name_ptr, name_len) };
    // SAFETY: caller guarantees valid readable slices for all non-empty buffers.
    let data = unsafe { bytes(data_ptr, data_len) };
    let Ok(name) = std::str::from_utf8(name_raw) else { return };
    if name.is_empty() {
        return;
    }
    let mut mounts = MOUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, existing)) = mounts.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
        *existing = Arc::from(data);
    } else {
        mounts.push((name.to_owned(), Arc::from(data)));
    }
}

/// Clears all previously mounted companion files.
pub fn clear_mounts() {
    MOUNTS.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// Pointer to the core's UTF-8 `hello` JSON.
pub fn hello_ptr(core: fn() -> Core) -> *const u8 {
    hello_bytes(core).as_ptr()
}

/// Byte length of the core's UTF-8 `hello` JSON.
pub fn hello_len(core: fn() -> Core) -> usize {
    hello_bytes(core).len()
}

/// Pointer to the last error's UTF-8 JSON.
pub fn last_error_ptr() -> *const u8 {
    LAST_ERROR.lock().unwrap_or_else(PoisonError::into_inner).as_ptr()
}

/// Byte length of the last error's UTF-8 JSON.
pub fn last_error_len() -> usize {
    LAST_ERROR.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// Reads a byte slice from raw host pointers (empty when `len == 0` or `ptr` is null).
///
/// # Safety
/// If `len > 0`, `ptr` must point to `len` valid readable bytes.
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        return &[];
    }
    // SAFETY: caller guarantees `ptr..ptr+len` is valid for reads.
    unsafe { slice::from_raw_parts(ptr, len) }
}

/// Dereferences a mutable session pointer if non-null.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
unsafe fn session_mut<'a>(session: *mut Session) -> Option<&'a mut Session> {
    // SAFETY: caller guarantees `session` is live and exclusively accessed.
    unsafe { session.as_mut() }
}

/// Opens a game from bytes in memory.
///
/// # Safety
/// Every `(ptr, len)` pair with `len > 0` must point to valid readable bytes.
pub unsafe fn open(
    core: fn() -> Core,
    rom_ptr: *const u8,
    rom_len: usize,
    name_ptr: *const u8,
    name_len: usize,
    settings_ptr: *const u8,
    settings_len: usize,
) -> *mut Session {
    // SAFETY: caller guarantees valid readable slices for all non-empty buffers.
    let rom = unsafe { bytes(rom_ptr, rom_len) };
    // SAFETY: caller guarantees valid readable slices for all non-empty buffers.
    let name_raw = unsafe { bytes(name_ptr, name_len) };
    // SAFETY: caller guarantees valid readable slices for all non-empty buffers.
    let settings_raw = unsafe { bytes(settings_ptr, settings_len) };

    let name = std::str::from_utf8(name_raw).unwrap_or("game");
    let Some(settings) = settings_of(settings_raw) else { return std::ptr::null_mut() };
    given(Library::open_bytes_with_companions(core(), rom, name, &settings, mounted()), Vec::new())
}

fn settings_of(raw: &[u8]) -> Option<Map<String, Value>> {
    if raw.is_empty() {
        return Some(Map::new());
    }
    let settings = serde_json::from_slice(raw).ok();
    if settings.is_none() {
        set_error(&Error::new(Code::BadRequest, "settings must be a UTF-8 JSON object"));
    }
    settings
}

fn mounted() -> CompanionFiles {
    let mounts = MOUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    CompanionFiles::from_memory(mounts.clone())
}

/// The session that is given to the host, or null, with why not.
fn given(library: Result<Library, Error>, files: Vec<Files>) -> *mut Session {
    match library {
        Ok(library) => {
            LAST_ERROR.lock().unwrap_or_else(PoisonError::into_inner).clear();
            Box::into_raw(Box::new(Session {
                library,
                inputs: [Input::default(); PLAYERS],
                sound: Vec::new(),
                save_buf: Vec::new(),
                call_buf: Vec::new(),
                event_buf: Vec::new(),
                files,
            }))
        }
        Err(err) => {
            set_error(&err);
            std::ptr::null_mut()
        }
    }
}

/// **The host's function that reads a file**, by its number in what it gave: from an offset, this
/// many bytes to this place. It returns when they are there, with 0, or with -1 when they cannot be
/// read. The host puts it in the module's function table and gives its place there, so that the
/// module needs no import.
pub type Reader = extern "C" fn(file: u32, offset: f64, to: *mut u8, count: usize) -> i32;

/// One of the host's files.
struct HostFile {
    number: u32,
    size: u64,
    read: Reader,
}

impl ReadAt for HostFile {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        let inside = offset.checked_add(bytes.len() as u64).is_some_and(|end| end <= self.size);
        if !inside {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        match (self.read)(self.number, offset as f64, bytes.as_mut_ptr(), bytes.len()) {
            0 => Ok(()),
            _ => Err(io::Error::other("the host could not read it")),
        }
    }
}

/// The files that a host gave, in a folder of their own, for as long as this is.
struct Files {
    root: PathBuf,
    opener: SourceOpener,
}

impl Files {
    /// `about` is a list of `{"name", "size", "file"}`: a path in the game's folder, its size in
    /// bytes, and its number for `read`.
    fn new(about: &[u8], read: Reader) -> Result<Self, Error> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let all: Vec<Value> = serde_json::from_slice(about)
            .map_err(|_| Error::new(Code::BadRequest, "the files are not a JSON list"))?;
        let mut files: HashMap<String, Arc<dyn ReadAt>> = HashMap::new();
        for file in &all {
            let (Some(name), Some(size), Some(number)) =
                (file["name"].as_str(), file["size"].as_u64(), file["file"].as_u64())
            else {
                return Err(Error::new(Code::BadRequest, "a file needs a name, size and file"));
            };
            // Sheets made on Windows can have other capitals than their files.
            let file = HostFile { number: number as u32, size, read };
            files.insert(name.to_lowercase(), Arc::new(file));
        }
        let root = PathBuf::from(format!("/host/{}", COUNT.fetch_add(1, Ordering::Relaxed)));
        let under = root.clone();
        let opener: SourceOpener = Arc::new(move |path: &Path| {
            let name = path.strip_prefix(&under).map_err(io::Error::other)?;
            let name = name.to_string_lossy().to_lowercase();
            files.get(&name).cloned().ok_or_else(|| io::ErrorKind::NotFound.into())
        });
        opened::provide_sources(&root, opener.clone());
        Ok(Self { root, opener })
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        opened::withdraw_sources(&self.root, &self.opener);
    }
}

/// Opens a game from files that the host reads, such as a disc with its tracks.
///
/// # Safety
/// Caller must ensure all `(ptr, len)` pairs are readable or null when `len == 0`, and that `read`
/// is a [`Reader`].
pub unsafe fn open_files(
    core: fn() -> Core,
    (files_ptr, files_len): (*const u8, usize),
    read: Reader,
    (name_ptr, name_len): (*const u8, usize),
    (settings_ptr, settings_len): (*const u8, usize),
) -> *mut Session {
    // SAFETY: caller guarantees valid readable slices for all non-empty buffers.
    let (about, name, settings) = unsafe {
        (bytes(files_ptr, files_len), bytes(name_ptr, name_len), bytes(settings_ptr, settings_len))
    };
    let Some(settings) = settings_of(settings) else { return std::ptr::null_mut() };
    let files = match Files::new(about, read) {
        Ok(files) => files,
        Err(why) => {
            set_error(&why);
            return std::ptr::null_mut();
        }
    };
    let path = files.root.join(String::from_utf8_lossy(name).as_ref());
    given(Library::open_files(core(), &path, &settings, mounted()), vec![files])
}

/// Puts another disc in, from files that the host reads. Returns `0` on success, `-1` on failure.
///
/// # Safety
/// `session` must be live, and the rest as for [`open_files`].
pub unsafe fn insert_disc_files(
    session: *mut Session,
    (files_ptr, files_len): (*const u8, usize),
    read: Reader,
    (name_ptr, name_len): (*const u8, usize),
) -> i32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else { return -1 };
    // SAFETY: caller guarantees valid readable slices for all non-empty buffers.
    let (about, name) = unsafe { (bytes(files_ptr, files_len), bytes(name_ptr, name_len)) };
    let done = Files::new(about, read).and_then(|files| {
        let path = files.root.join(String::from_utf8_lossy(name).as_ref());
        s.library.insert_disc(&path).map_err(|why| Error::new(Code::Failed, why))?;
        s.files.push(files);
        Ok(())
    });
    match done {
        Ok(()) => 0,
        Err(why) => {
            set_error(&why);
            -1
        }
    }
}

/// Closes a session and frees its memory.
///
/// # Safety
/// `session` must be null or a pointer returned by [`open`] and not previously closed.
pub unsafe fn close(session: *mut Session) {
    if !session.is_null() {
        // SAFETY: caller transfers ownership of the boxed session back to Rust.
        drop(unsafe { Box::from_raw(session) });
    }
}

/// Sets one player's buttons and axes.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn set_input(
    session: *mut Session,
    player: u32,
    buttons: u32,
    ax0: i32,
    ax1: i32,
    ax2: i32,
    ax3: i32,
) {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return;
    };
    let Ok(slot) = usize::try_from(player) else {
        return;
    };
    let Some(input) = s.inputs.get_mut(slot) else {
        return;
    };
    let clamp = |v: i32| v.clamp(-i32::from(i16::MAX), i32::from(i16::MAX)) as i16;
    input.buttons = buttons;
    input.axes = [clamp(ax0), clamp(ax1), clamp(ax2), clamp(ax3)];
}

/// Sets how far one player's triggers are pressed, where the game reads that.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn set_triggers(session: *mut Session, player: u32, left: u32, right: u32) {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return;
    };
    let (analog, buttons) = (s.library.session().analog(), s.library.session().emulator().buttons);
    let Some(input) = usize::try_from(player).ok().and_then(|slot| s.inputs.get_mut(slot)) else {
        return;
    };
    for (pressure, &button) in input.pressure.iter_mut().zip(analog) {
        match buttons.get(button).map(|button| button.pad) {
            Some("l2") => *pressure = left.min(255) as u8,
            Some("r2") => *pressure = right.min(255) as u8,
            _ => {}
        }
    }
}

/// Sets pointer coordinates (light gun / mouse / paddle) for subsequent frames.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn set_pointer(
    session: *mut Session,
    valid: u32,
    x: i32,
    y: i32,
    left: u32,
    right: u32,
) {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return;
    };
    let pointer = Pointer { dot: (valid != 0).then_some((x, y)), buttons: [left != 0, right != 0] };
    s.library.set_pointer(pointer);
}

/// Sets which players are plugged in.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn plug(session: *mut Session, players: u32) {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return;
    };
    let plugged = std::array::from_fn(|n| players & (1u32 << n) != 0);
    s.library.plug(plugged);
}

/// Runs one frame and caches the frame's audio buffer.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn step(session: *mut Session) -> i32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return -1;
    };
    let inputs = s.inputs;
    match s.library.step(&inputs) {
        Ok(()) => {
            s.sound.clear();
            s.sound.extend_from_slice(s.library.sound());
            0
        }
        Err(why) => {
            set_error(&Error::new(Code::Stopped, why));
            -1
        }
    }
}

/// Pointer to the latest RGBA8888 picture bytes.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn picture_ptr(session: *mut Session) -> *const u8 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(std::ptr::null(), |s| s.library.picture().1.as_ptr())
}

/// Latest picture width in pixels.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn picture_width(session: *mut Session) -> u32 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(0, |s| s.library.picture().0.0)
}

/// Latest picture height in pixels.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn picture_height(session: *mut Session) -> u32 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(0, |s| s.library.picture().0.1)
}

/// Sets the list of 4-byte GPU command-packet formats accepted by the host (`count * 4` bytes at
/// `ptr`). Passing `count == 0` disables GPU packets and reverts to CPU RGBA8888 pictures.
/// Returns `0` on success, `-1` on error.
///
/// # Safety
/// `session` must be live and `(ptr, count * 4)` must point to valid readable bytes when
/// `count > 0`.
pub unsafe fn set_gpu_formats(session: *mut Session, ptr: *const u8, count: usize) -> i32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return -1;
    };
    let Some(byte_len) = count.checked_mul(4) else {
        set_error(&Error::new(Code::BadRequest, "too many GPU formats"));
        return -1;
    };
    // SAFETY: caller guarantees `(ptr, byte_len)` is readable when `count > 0`.
    let raw = unsafe { bytes(ptr, byte_len) };
    let formats = raw.as_chunks::<4>().0;
    match s.library.set_gpu_formats(formats) {
        Ok(()) => 0,
        Err(why) => {
            set_error(&Error::new(Code::Failed, why));
            -1
        }
    }
}

/// Sets the host's physical viewport dimensions `(width, height)` for resolution-independent
/// renderers (`0` clears the viewport).
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn set_viewport(session: *mut Session, width: u32, height: u32) {
    // SAFETY: caller guarantees `session` is live.
    if let Some(s) = unsafe { session_mut(session) } {
        s.library.set_viewport(width, height);
    }
}

/// Little-endian FourCC format tag of the latest GPU command packet, or `0` when the latest frame
/// produced CPU RGBA8888 pixels.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn gpu_packet_format(session: *mut Session) -> u32 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }
        .and_then(|s| s.library.gpu_packet())
        .map_or(0, |(format, _)| u32::from_le_bytes(format))
}

/// Pointer to the latest binary GPU command packet in Wasm linear memory, or null when none.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn gpu_packet_ptr(session: *mut Session) -> *const u8 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }
        .and_then(|s| s.library.gpu_packet())
        .map_or(std::ptr::null(), |(_, bytes)| bytes.as_ptr())
}

/// Delivers an asynchronous binary feedback payload from a host GPU packet renderer to the core
/// (such as a 1x framebuffer readback for CPU-readback effects).
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`], and `(ptr, len)` must point to
/// valid readable bytes when `len > 0`.
pub unsafe fn gpu_feedback(session: *mut Session, format: u32, ptr: *const u8, len: usize) {
    // SAFETY: caller guarantees `session` is live and `(ptr, len)` is readable.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return;
    };
    // SAFETY: caller guarantees `(ptr, len)` is readable when `len > 0`.
    let data = unsafe { bytes(ptr, len) };
    s.library.gpu_feedback(format.to_le_bytes(), data);
}

/// Byte length of the latest binary GPU command packet (`0` when none).
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn gpu_packet_len(session: *mut Session) -> usize {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }
        .and_then(|s| s.library.gpu_packet())
        .map_or(0, |(_, bytes)| bytes.len())
}

/// Display aspect ratio (`width / height`).
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn aspect(session: *mut Session) -> f64 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(4.0 / 3.0, |s| s.library.aspect())
}

/// Exact console frame rate.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn frame_rate(session: *mut Session) -> f64 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(0.0, |s| s.library.frame_rate())
}

/// Pointer to the latest interleaved stereo `i16` samples.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn sound_ptr(session: *mut Session) -> *const i16 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(std::ptr::null(), |s| s.sound.as_ptr())
}

/// Number of stereo sample pairs from the latest frame.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn sound_frames(session: *mut Session) -> usize {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(0, |s| s.sound.len() / 2)
}

/// Sound sample rate in stereo frames per second.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn sound_rate(session: *mut Session) -> f64 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(0.0, |s| s.library.sound_rate())
}

/// Captures a savestate and returns its byte length (`0` on error).
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn save(session: *mut Session) -> usize {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return 0;
    };
    match s.library.save() {
        Ok(bytes) => {
            s.save_buf = bytes;
            s.save_buf.len()
        }
        Err(why) => {
            set_error(&Error::new(Code::Failed, why));
            0
        }
    }
}

/// Pointer to the bytes captured by [`save`].
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn save_ptr(session: *mut Session) -> *const u8 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(std::ptr::null(), |s| s.save_buf.as_ptr())
}

/// Loads a savestate. Returns `0` on success, `-1` on error.
///
/// # Safety
/// `session` must be live and `(ptr, len)` must point to valid readable bytes.
pub unsafe fn load(session: *mut Session, ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return -1;
    };
    // SAFETY: caller guarantees `(ptr, len)` is readable.
    let state = unsafe { bytes(ptr, len) };
    match s.library.load(state) {
        Ok(()) => 0,
        Err(why) => {
            set_error(&Error::new(Code::Failed, why));
            -1
        }
    }
}

/// Pointer to battery-backed save RAM, or null when none.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn save_data_ptr(session: *mut Session) -> *const u8 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }
        .and_then(|s| s.library.save_data())
        .map_or(std::ptr::null(), <[u8]>::as_ptr)
}

/// Byte length of battery-backed save RAM (`0` when none).
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn save_data_len(session: *mut Session) -> usize {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.and_then(|s| s.library.save_data()).map_or(0, <[u8]>::len)
}

/// Loads battery-backed save RAM. Returns `0` on success, `-1` on failure.
///
/// # Safety
/// `session` must be live and `(ptr, len)` must point to valid readable bytes.
pub unsafe fn load_save_data(session: *mut Session, ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return -1;
    };
    // SAFETY: caller guarantees `(ptr, len)` is readable.
    let data = unsafe { bytes(ptr, len) };
    if s.library.load_save_data(data) { 0 } else { -1 }
}

/// Puts another disc in: the bytes of a `.chd`. Returns `0` on success, `-1` on failure.
///
/// # Safety
/// `session` must be live and `(ptr, len)` must point to valid readable bytes.
pub unsafe fn insert_disc(session: *mut Session, ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return -1;
    };
    // SAFETY: caller guarantees `(ptr, len)` is readable.
    let disc = unsafe { bytes(ptr, len) };
    match s.library.insert_disc_bytes(disc.to_vec()) {
        Ok(()) => 0,
        Err(why) => {
            set_error(&Error::new(Code::Failed, why));
            -1
        }
    }
}

/// Returns `1` if battery-backed save RAM changed since the last check or load, else `0`.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn save_data_dirty(session: *mut Session) -> u32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return 0;
    };
    u32::from(s.library.save_data_dirty())
}

/// Pointer to per-port memory card / Controller Pak save data (`port` in `0..4`), or null.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn card_ptr(session: *mut Session, port: u32) -> *const u8 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }
        .and_then(|s| s.library.card(port as usize))
        .map_or(std::ptr::null(), <[u8]>::as_ptr)
}

/// Byte length of per-port memory card / Controller Pak save data (`0` when none).
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn card_len(session: *mut Session, port: u32) -> usize {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }
        .and_then(|s| s.library.card(port as usize))
        .map_or(0, <[u8]>::len)
}

/// Loads per-port memory card / Controller Pak save data. Returns `0` on success, `-1` on failure.
///
/// # Safety
/// `session` must be live and `(ptr, len)` must point to valid readable bytes.
pub unsafe fn load_card(session: *mut Session, port: u32, ptr: *const u8, len: usize) -> i32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return -1;
    };
    // SAFETY: caller guarantees `(ptr, len)` is readable.
    let data = unsafe { bytes(ptr, len) };
    if s.library.load_card(port as usize, data) { 0 } else { -1 }
}

/// Returns `1` if `port`'s memory card / Controller Pak changed since the last check or load.
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn card_dirty(session: *mut Session, port: u32) -> u32 {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return 0;
    };
    u32::from(s.library.card_dirty(port as usize))
}

/// Executes a JSON control call and returns the byte length of the JSON response.
///
/// # Safety
/// `session` must be live and `(ptr, len)` must point to valid readable bytes.
pub unsafe fn call(session: *mut Session, ptr: *const u8, len: usize) -> usize {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return 0;
    };
    // SAFETY: caller guarantees `(ptr, len)` is readable.
    let raw = unsafe { bytes(ptr, len) };
    let answer = match std::str::from_utf8(raw) {
        Ok(text) => s.library.call(text),
        Err(_) => json!({ "error": { "code": "bad_request", "text": "not UTF-8" } }).to_string(),
    };
    s.call_buf = answer.into_bytes();
    s.call_buf.len()
}

/// Pointer to the most recent JSON response from [`call`].
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn call_ptr(session: *mut Session) -> *const u8 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(std::ptr::null(), |s| s.call_buf.as_ptr())
}

/// Pops the next queued JSON event and returns its byte length (`0` when empty).
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn next_event(session: *mut Session) -> usize {
    // SAFETY: caller guarantees `session` is live.
    let Some(s) = (unsafe { session_mut(session) }) else {
        return 0;
    };
    match s.library.next_event() {
        Some(event) => {
            s.event_buf = event.into_bytes();
            s.event_buf.len()
        }
        None => {
            s.event_buf.clear();
            0
        }
    }
}

/// Pointer to the most recent JSON event from [`next_event`].
///
/// # Safety
/// `session` must be null or a live pointer returned by [`open`].
pub unsafe fn event_ptr(session: *mut Session) -> *const u8 {
    // SAFETY: caller guarantees `session` is live.
    unsafe { session_mut(session) }.map_or(std::ptr::null(), |s| s.event_buf.as_ptr())
}
