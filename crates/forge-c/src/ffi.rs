//! The C functions, for a core that [`crate::export!`] names. Each catches a panic, and answers
//! with an error.

use std::ffi::{CStr, CString, c_char, c_int};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use forge_app::control::{Code, Error};
use forge_app::library::Library;
use forge_app::standalone::{ANALOG, AXES, Core, Input as CoreInput, PLAYERS};
use serde_json::{Map, Value, json};

/// The version of the interface: the major version in the upper 16 bits (`EMUFORGE_INTERFACE`).
pub const INTERFACE: u32 = 1;

/// `emuforge_options`.
#[repr(C)]
pub struct Options {
    /// Its size, as the caller has it.
    pub size: u32,
    /// The game's file.
    pub game: *const c_char,
    /// Where its saves and states are kept.
    pub data_dir: *const c_char,
    /// Settings as a JSON object, or null.
    pub settings: *const c_char,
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

/// `emuforge_session`: a game, which the caller has as a pointer.
pub struct Session {
    library: Library,
    /// The last picture and sound that were lent, so that they live until the next call.
    sound: Vec<i16>,
}

/// What `emuforge_hello` lends: each core's, made once.
static HELLO: Mutex<Vec<(&'static str, &'static CString)>> = Mutex::new(Vec::new());

/// Runs `work`, and gives `failed` if it panics.
fn guarded<T>(failed: T, work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
        log::error!(target: "core", "a call of the C API panicked");
        failed
    })
}

/// Text that the caller frees with `emuforge_free`.
fn give(text: String) -> *mut c_char {
    CString::new(text.replace('\0', " ")).map_or(std::ptr::null_mut(), CString::into_raw)
}

/// Text from the caller, if it is there and UTF-8.
///
/// # Safety
/// `text` is null or points to a C string.
unsafe fn text<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: the caller says it is a C string.
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

/// The session behind a pointer.
///
/// # Safety
/// `session` is null or one that `open` gave and `close` did not end.
unsafe fn session<'a>(session: *mut Session) -> Option<&'a mut Session> {
    // SAFETY: the caller says so.
    unsafe { session.as_mut() }
}

/// `emuforge_hello`.
pub fn hello(core: fn() -> Core) -> *const c_char {
    guarded(std::ptr::null(), || {
        let core = core();
        let mut all = HELLO.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, text)) = all.iter().find(|(name, _)| *name == core.emulator.name) {
            return text.as_ptr();
        }
        let hello = forge_app::control::hello(core.emulator).to_string();
        let text: &'static CString = Box::leak(Box::new(CString::new(hello).unwrap_or_default()));
        all.push((core.emulator.name, text));
        text.as_ptr()
    })
}

fn error_json(error: &Error) -> String {
    json!({"code": error.code.name(), "text": error.text}).to_string()
}

/// `emuforge_open`.
///
/// # Safety
/// As `emuforge.h` says: `options` points to an `emuforge_options` of its own size, and
/// `error` is null or can be written.
pub unsafe fn open(
    core: fn() -> Core,
    options: *const Options,
    error: *mut *mut c_char,
) -> *mut Session {
    let opened = guarded(Err(Error::new(Code::Failed, "the core panicked")), || {
        // SAFETY: the caller keeps to emuforge.h.
        let options =
            unsafe { options.as_ref() }.ok_or(Error::new(Code::BadRequest, "no options"))?;
        let has = |end: usize| options.size as usize >= end;
        let bad = |what: &str| Error::new(Code::BadRequest, what.to_owned());
        let field = |end: usize, at: *const c_char| -> Option<&str> {
            // SAFETY: a field within the caller's size is its, and a C string or null.
            if has(end) { unsafe { text(at) } } else { None }
        };
        let game = field(16, options.game).ok_or_else(|| bad("no game"))?;
        let data = field(24, options.data_dir).ok_or_else(|| bad("no data_dir"))?;
        let settings = match field(32, options.settings) {
            None => Map::new(),
            Some(json) => match serde_json::from_str(json) {
                Ok(Value::Object(map)) => map,
                _ => return Err(bad("settings are a JSON object")),
            },
        };
        Library::open(core(), Path::new(game), Path::new(data), &settings)
    });
    match opened {
        Ok(library) => Box::into_raw(Box::new(Session { library, sound: Vec::new() })),
        Err(e) => {
            if !error.is_null() {
                // SAFETY: the caller says that it can be written.
                unsafe { *error = give(error_json(&e)) };
            }
            std::ptr::null_mut()
        }
    }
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

/// `emuforge_step`.
///
/// # Safety
/// As `emuforge.h` says: `input` points to `players` inputs, each of its own size.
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
        let known = size.min(std::mem::size_of::<Input>());
        // SAFETY: as much of it as both sides know is read, and it is plain data.
        unsafe {
            std::ptr::copy_nonoverlapping(at, (&raw mut given).cast::<u8>(), known);
        }
        *player = CoreInput { buttons: given.buttons, axes: given.axes, pressure: given.pressure };
        // SAFETY: the next one is right after it.
        at = unsafe { at.add(size.max(4)) };
    }
    guarded(-1, || match session.library.step(&all) {
        Ok(()) => 0,
        Err(_) => -1,
    })
}

/// `emuforge_picture`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn picture(session: *mut Session, width: *mut u32, height: *mut u32) -> *const u8 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null() };
    let ((w, h), rgba) = session.library.picture();
    // SAFETY: the caller gives somewhere to write each, or null.
    unsafe {
        if let Some(width) = width.as_mut() {
            *width = w;
        }
        if let Some(height) = height.as_mut() {
            *height = h;
        }
    }
    rgba.as_ptr()
}

/// `emuforge_sound`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn sound(session: *mut Session, frames: *mut usize, rate: *mut f64) -> *const i16 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null() };
    let (samples, per_second) = guarded((Vec::new(), 0.0), || {
        let samples = session.library.sound().to_vec();
        (samples, session.library.sound_rate())
    });
    session.sound = samples;
    // SAFETY: the caller gives somewhere to write each, or null.
    unsafe {
        if let Some(frames) = frames.as_mut() {
            *frames = session.sound.len() / 2;
        }
        if let Some(rate) = rate.as_mut() {
            *rate = per_second;
        }
    }
    session.sound.as_ptr()
}

/// `emuforge_frame_rate`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn frame_rate(session: *mut Session) -> f64 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return 0.0 };
    guarded(0.0, || session.library.frame_rate())
}

/// `emuforge_save`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn save(session: *mut Session, size: *mut usize) -> *mut u8 {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null_mut() };
    let Some(state) = guarded(None, || session.library.save().ok()) else {
        return std::ptr::null_mut();
    };
    let state = state.into_boxed_slice();
    // SAFETY: the caller gives somewhere to write it, or null.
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
    // SAFETY: the caller says that it has so many bytes.
    let state = unsafe { std::slice::from_raw_parts(state, size) };
    guarded(-1, || if session.library.load(state).is_ok() { 0 } else { -1 })
}

/// `emuforge_plug`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn plug(session: *mut Session, players: u32) {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return };
    let plugged = std::array::from_fn(|player| players >> player & 1 != 0);
    guarded((), || session.library.plug(plugged));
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
    give(guarded(failed, || session.library.call(call)))
}

/// `emuforge_next_event`.
///
/// # Safety
/// As `emuforge.h` says.
pub unsafe fn next_event(session: *mut Session) -> *mut c_char {
    // SAFETY: the caller keeps to emuforge.h.
    let Some(session) = (unsafe { self::session(session) }) else { return std::ptr::null_mut() };
    session.library.next_event().map_or(std::ptr::null_mut(), give)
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
/// As `emuforge.h` says: bytes that `emuforge_save` gave, with their size, once.
pub unsafe fn free_bytes(bytes: *mut u8, size: usize) {
    if !bytes.is_null() {
        // SAFETY: it was a boxed slice of this size.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(bytes, size)) });
    }
}
