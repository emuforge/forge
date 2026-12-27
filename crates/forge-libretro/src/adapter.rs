//! **A core of ours as a libretro core.** libretro's functions, over forge-app's
//! [`Console`]: [`export!`](crate::export) defines them in an emulator's library, and they call
//! these. Nothing here knows a console.
//!
//! - **What it is:** its name, version and files are the [`Emulator`]'s. A game is read as its own
//!   app reads it ([`Opens`]): a cartridge comes from the front end's memory, and a disc or a
//!   large image by its path.
//! - **The picture** is the console's, put into memory of the adapter's once
//!   ([`Console::present`]), turned into libretro's `XRGB8888` where it is, and lent to the front
//!   end. "The same as before" is sent as a duplicate. The shape is 4:3, as the app's is at first.
//! - **Sound** is the console's frame of sound, in batches, at its own rate.
//! - **Input** is libretro's RetroPad, by position, onto the standard pad, and the core's default
//!   mapping from there ([`Controls`]): the same as a gamepad in the app. libretro's own
//!   remapping comes before it. A console that uses the mouse gets libretro's light gun.
//! - **Settings** are the console's own list, as core options (`<emulator>_<name>`). One that
//!   waits for a reset is used at the next reset, which turns the console off and on.
//! - **Saves** are kept as the app keeps them, in the front end's save folder, in a folder named
//!   as the emulator is (`saves/<id>.sav`, `cards/port<n>.sav`). So they are libretro's
//!   `SAVE_RAM` for nobody, and a state that is loaded never loses one: each is copied first.
//! - **Savestates** are the console's own, with eight bytes before them (`FGLR` and its length),
//!   as libretro's buffer can be longer than a state. A state of the app without them is read too.
//!
//! A console that runs by itself ([`Pace::Own`]) is supported too: the adapter gives it a
//! [`SoundFeed`] backed by a bounded stereo ring buffer, starts its threads on load, drains its
//! pushed sound and newest picture on each `retro_run`, and stops it on unload or reset. libretro
//! calls a core from one thread at a time, and so does every function here.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_uint, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::time::Duration;

use forge_app::audio::SoundSink;
use forge_app::basics::PadRead;
use forge_app::files::{self, Battery};
use forge_app::screen::Screen;
use forge_app::standalone::{
    CompanionFiles, Console, Controls, Core, Emulator, Input, LoadDisc, LoadPath, LoadPaths, Opens,
    PLAYERS, Pace, Pointer, Setting, SoundFeed, Start, Values, Waker,
};
use forge_disc::Disc;
use gilrs::{Axis as PadAxis, Button as PadButton};

use crate::RETROPAD;
use crate::sys::{
    self, AudioSample, AudioSampleBatch, ControllerDescription, ControllerInfo,
    CoreOptionDefinition, CoreOptionDisplay, CoreOptionV2Category, CoreOptionV2Definition,
    CoreOptionValue, CoreOptionsV2, Environment, GameGeometry, GameInfo, InputDescriptor,
    InputPoll, InputState, LogCallback, LogPrintf, Message, NetpacketCallback,
    NetpacketPollReceive, NetpacketSend, RumbleInterface, SetRumbleState, SystemAvInfo, SystemInfo,
    SystemTiming, Variable, VideoRefresh,
};

/// How often a save that changed is written, in frames, as the app does.
const KEEP_EVERY: u64 = 120;
/// What a savestate of the adapter starts with, before its length.
const MAGIC: &[u8; 4] = b"FGLR";
/// How long a message is shown, in frames.
const MESSAGE_FRAMES: c_uint = 180;
/// The shape of the picture before a game: the app's at first for a console on a television.
/// A game's is the emulator's ([`Emulator::first_shape`]).
const ASPECT: f32 = 4.0 / 3.0;

/// The front end's functions.
#[derive(Clone, Copy)]
struct Front {
    environment: Option<Environment>,
    video: Option<VideoRefresh>,
    audio_sample: Option<AudioSample>,
    audio: Option<AudioSampleBatch>,
    poll: Option<InputPoll>,
    input: Option<InputState>,
}

static FRONT: Mutex<Front> = Mutex::new(Front {
    environment: None,
    video: None,
    audio_sample: None,
    audio: None,
    poll: None,
    input: None,
});

/// The core, once the front end has asked for anything.
static CORE: OnceLock<Core> = OnceLock::new();

/// The picture's size and the rates, which the front end can ask for at any time.
static AV: Mutex<SystemAvInfo> = Mutex::new(SystemAvInfo {
    geometry: GameGeometry {
        base_width: 0,
        base_height: 0,
        max_width: 0,
        max_height: 0,
        aspect_ratio: ASPECT,
    },
    timing: SystemTiming { fps: 60.0, sample_rate: 44_100.0 },
});

/// The game that is played.
static PLAYING: Mutex<Option<Only>> = Mutex::new(None);

/// Active libretro netpacket transport callbacks while a link-capable session is in netplay.
#[derive(Clone, Copy, Default)]
struct NetpacketHost {
    send: Option<NetpacketSend>,
    poll_receive: Option<NetpacketPollReceive>,
}

static NETPACKET: Mutex<NetpacketHost> =
    Mutex::new(NetpacketHost { send: None, poll_receive: None });

unsafe extern "C" fn netpacket_start(
    _client_id: u16,
    send: Option<NetpacketSend>,
    poll_receive: Option<NetpacketPollReceive>,
) {
    let mut host = lock(&NETPACKET);
    host.send = send;
    host.poll_receive = poll_receive;
}

unsafe extern "C" fn netpacket_receive(buf: *const c_void, len: usize, client_id: u16) {
    if buf.is_null() || len == 0 {
        return;
    }
    // SAFETY: front end guarantees `buf` holds `len` readable bytes for this callback.
    let data = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) };
    with_playing("netpacket_receive", |playing| {
        playing.console.netpacket_receive(client_id, data);
    });
}

unsafe extern "C" fn netpacket_stop() {
    let mut host = lock(&NETPACKET);
    host.send = None;
    host.poll_receive = None;
}

unsafe extern "C" fn netpacket_poll() {
    let host = *lock(&NETPACKET);
    if let Some(poll_rx) = host.poll_receive {
        // SAFETY: front end provided `poll_receive` in `netpacket_start`.
        unsafe { poll_rx() };
    }
    let Some(send) = host.send else { return };
    let mut out = Vec::new();
    with_playing("netpacket_poll", |playing| {
        playing.console.netpacket_poll(&mut out);
    });
    for (dest, payload) in out {
        if !payload.is_empty() {
            // SAFETY: `payload` is valid for the duration of the synchronous `send` call.
            unsafe { send(sys::NETPACKET_RELIABLE, payload.as_ptr().cast(), payload.len(), dest) };
        }
    }
}

unsafe extern "C" fn netpacket_connected(_client_id: u16) -> bool {
    true
}

unsafe extern "C" fn netpacket_disconnected(_client_id: u16) {}

/// The front end's log.
static LOG: Mutex<Option<LogPrintf>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn front() -> Front {
    *lock(&FRONT)
}

fn core(made: fn() -> Core) -> Core {
    *CORE.get_or_init(made)
}

/// The emulator with the player's files in the folders of its settings of files, found once, in
/// the folder that [`data_dir`] says when the options are first offered, and kept: a front end's
/// options are made once.
fn found(emulator: &'static Emulator) -> &'static Emulator {
    static FOUND: OnceLock<&'static Emulator> = OnceLock::new();
    FOUND.get_or_init(|| forge_app::standalone::find_files(emulator, &data_dir(emulator)))
}

/// Asks the front end for something, or tells it something.
fn environment<T>(command: c_uint, data: &mut T) -> bool {
    let Some(environment) = front().environment else { return false };
    // SAFETY: `data` is what libretro.h says that this command takes, and it lasts for the call.
    unsafe { environment(command, std::ptr::from_mut(data).cast()) }
}

/// Says something to the player, on the front end's screen.
fn say(text: &str) {
    log::warn!(target: "libretro", "{text}");
    let Ok(text) = CString::new(text) else { return };
    let mut message = Message { msg: text.as_ptr(), frames: MESSAGE_FRAMES };
    environment(sys::ENVIRONMENT_SET_MESSAGE, &mut message);
}

/// The front end's log, for the `log` crate's messages.
struct Forward;

static FORWARD: Forward = Forward;

impl log::Log for Forward {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        thread_local! {
            /// Whether this thread is in the front end's log: what it logs then is not sent back.
            static INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        let level = match record.level() {
            log::Level::Error => sys::LOG_ERROR,
            log::Level::Warn => sys::LOG_WARN,
            log::Level::Info => sys::LOG_INFO,
            _ => sys::LOG_DEBUG,
        };
        let text = format!("{}: {}\n", record.target(), record.args());
        let front = *lock(&LOG);
        match (front, CString::new(text.replace('\0', " "))) {
            (Some(log), Ok(text)) if !INSIDE.replace(true) => {
                // SAFETY: the front end's printf, with one string for its one `%s`.
                unsafe { log(level, c"%s".as_ptr(), text.as_ptr()) };
                INSIDE.set(false);
            }
            _ => eprint!("{text}"),
        }
    }

    fn flush(&self) {}
}

/// Runs something with the game that is played, if there is one. A panic stops the game, and
/// is never let through to the front end.
fn with_playing<R>(what: &str, f: impl FnOnce(&mut Playing) -> R) -> Option<R> {
    let mut guard = match PLAYING.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => {
            log::error!(target: "libretro", "{what} was called while the core was busy");
            return None;
        }
    };
    let playing = &mut guard.as_mut()?.0;
    match catch_unwind(AssertUnwindSafe(|| f(playing))) {
        Ok(result) => Some(result),
        Err(panic) => {
            let why = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap_or("it panicked");
            playing.stop(format!("{what}: {why}"));
            None
        }
    }
}

/// Runs something that must not let a panic through to the front end.
fn guarded<R>(what: &str, otherwise: R, f: impl FnOnce() -> R) -> R {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        log::error!(target: "libretro", "{what} panicked");
        otherwise
    })
}

/// `retro_set_environment`.
pub fn set_environment(made: fn() -> Core, callback: Option<Environment>) {
    lock(&FRONT).environment = callback;
    guarded("retro_set_environment", (), || {
        let mut log = LogCallback { log: None };
        if environment(sys::ENVIRONMENT_GET_LOG_INTERFACE, &mut log) {
            *lock(&LOG) = log.log;
        }
        if log::set_logger(&FORWARD).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
        let mut no_game = false;
        environment(sys::ENVIRONMENT_SET_SUPPORT_NO_GAME, &mut no_game);
        options(found(core(made).emulator)).offer();
        let mut ports = controller_info();
        environment(sys::ENVIRONMENT_SET_CONTROLLER_INFO, &mut ports[0]);
    });
}

/// `retro_set_video_refresh`.
pub fn set_video(callback: Option<VideoRefresh>) {
    lock(&FRONT).video = callback;
}

/// `retro_set_audio_sample`.
pub fn set_audio_sample(callback: Option<AudioSample>) {
    lock(&FRONT).audio_sample = callback;
}

/// `retro_set_audio_sample_batch`.
pub fn set_audio(callback: Option<AudioSampleBatch>) {
    lock(&FRONT).audio = callback;
}

/// `retro_set_input_poll`.
pub fn set_poll(callback: Option<InputPoll>) {
    lock(&FRONT).poll = callback;
}

/// `retro_set_input_state`.
pub fn set_input(callback: Option<InputState>) {
    lock(&FRONT).input = callback;
}

/// `retro_init`: nothing starts until a game is loaded.
pub fn init(made: fn() -> Core) {
    guarded("retro_init", (), || {
        core(made);
    });
}

/// `retro_deinit`.
pub fn deinit() {
    unload_game();
}

/// The names that `retro_get_system_info` lends, for as long as the library is loaded.
struct Names {
    name: CString,
    version: CString,
    extensions: CString,
    need_path: bool,
}

static NAMES: OnceLock<Names> = OnceLock::new();

pub use forge_app::libretro::{kinds, version};

/// `retro_get_system_info`.
///
/// # Safety
/// `info` is null, or the front end's to write.
pub unsafe fn system_info(made: fn() -> Core, info: *mut SystemInfo) {
    let names = guarded("retro_get_system_info", None, || {
        Some(NAMES.get_or_init(|| {
            let core = core(made);
            let (kinds, need_path) = kinds(core);
            let text = |text: String| CString::new(text).unwrap_or_default();
            Names {
                name: text(core.emulator.name.to_owned()),
                version: text(version(core.emulator)),
                extensions: text(kinds.join("|")),
                need_path,
            }
        }))
    });
    // SAFETY: the caller gives a system info to write, or null.
    let (Some(names), Some(info)) = (names, unsafe { info.as_mut() }) else { return };
    *info = SystemInfo {
        library_name: names.name.as_ptr(),
        library_version: names.version.as_ptr(),
        valid_extensions: names.extensions.as_ptr(),
        need_fullpath: names.need_path,
        // Discs in a ZIP are read where they are.
        block_extract: names.need_path,
    };
}

/// `retro_get_system_av_info`.
///
/// # Safety
/// `info` is null, or the front end's to write.
pub unsafe fn av_info(info: *mut SystemAvInfo) {
    // SAFETY: the caller gives an AV info to write, or null.
    if let Some(info) = unsafe { info.as_mut() } {
        *info = *lock(&AV);
    }
}

/// `retro_set_controller_port_device`: a port has a RetroPad, or nothing.
pub fn port_device(port: c_uint, device: c_uint) {
    let port = port as usize;
    if port >= PLAYERS {
        return;
    }
    with_playing("retro_set_controller_port_device", |playing| {
        let plugged = device & sys::DEVICE_MASK != sys::DEVICE_NONE;
        playing.plugged[port] = plugged;
        playing.console.plug(port, plugged);
    });
}

/// `retro_reset`: the console's reset button, or off and on where it has none, after an
/// error, or when a setting waits for a reset.
pub fn reset() {
    with_playing("retro_reset", |playing| {
        let waits = playing.values != playing.turned_on_with;
        if playing.stopped.is_some() || waits || !playing.console.reset() {
            playing.turn_on_again();
        }
    });
}

/// `retro_run`: one frame.
pub fn run() {
    let front = front();
    if let Some(poll) = front.poll {
        // SAFETY: the front end's function, which takes nothing.
        unsafe { poll() };
    }
    let ran = with_playing("retro_run", |playing| playing.run(front));
    if ran.is_none()
        && let Some(video) = front.video
    {
        // A frame that is not there is the one before it.
        // SAFETY: a null picture is libretro's duplicate.
        unsafe { video(std::ptr::null(), 0, 0, 0) };
    }
}

/// `retro_serialize_size`. The state is made here, and given by the `retro_serialize` that
/// follows before the next frame.
pub fn serialize_size() -> usize {
    with_playing("retro_serialize_size", |playing| playing.state_quiet().map_or(0, <[u8]>::len))
        .unwrap_or(0)
}

/// `retro_serialize`.
///
/// # Safety
/// `data` has `size` bytes to write.
pub unsafe fn serialize(data: *mut c_void, size: usize) -> bool {
    if data.is_null() {
        return false;
    }
    // SAFETY: the caller gives this many bytes.
    let into = unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), size) };
    with_playing("retro_serialize", |playing| {
        let Some(state) = playing.state() else { return false };
        let Some((start, rest)) = into.split_at_mut_checked(state.len()) else {
            log::error!(target: "libretro", "a state of {} bytes is given {size}", state.len());
            return false;
        };
        start.copy_from_slice(state);
        rest.fill(0);
        playing.state = None;
        true
    })
    .unwrap_or(false)
}

/// `retro_unserialize`.
///
/// # Safety
/// `data` has `size` bytes to read.
pub unsafe fn unserialize(data: *const c_void, size: usize) -> bool {
    if data.is_null() {
        return false;
    }
    // SAFETY: the caller gives this many bytes.
    let from = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) };
    with_playing("retro_unserialize", |playing| playing.load_state(unwrapped(from)))
        .unwrap_or(false)
}

/// A state without the adapter's eight bytes, or the whole of one without them.
#[must_use]
pub fn unwrapped(state: &[u8]) -> &[u8] {
    let Some((head, rest)) = state.split_first_chunk::<8>() else { return state };
    let length = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    match rest.get(..length) {
        Some(state) if head.starts_with(MAGIC) => state,
        _ => state,
    }
}

/// A state with the adapter's eight bytes before it.
#[must_use]
pub fn wrapped(state: &[u8]) -> Vec<u8> {
    let mut all = Vec::with_capacity(state.len() + 8);
    all.extend_from_slice(MAGIC);
    all.extend_from_slice(&(state.len() as u32).to_le_bytes());
    all.extend_from_slice(state);
    all
}

/// `retro_load_game`.
///
/// # Safety
/// `game` is null, or libretro's game, whose path and data last for the call.
pub unsafe fn load_game(made: fn() -> Core, game: *const GameInfo) -> bool {
    // SAFETY: the caller gives a game, or null.
    let Some(game) = (unsafe { game.as_ref() }) else { return false };
    let path = (!game.path.is_null())
        // SAFETY: a string that lasts for the call.
        .then(|| PathBuf::from(unsafe { CStr::from_ptr(game.path) }.to_string_lossy().as_ref()));
    let data = (!game.data.is_null()).then(|| {
        // SAFETY: the front end gives this many bytes, for the call.
        unsafe { std::slice::from_raw_parts(game.data.cast::<u8>(), game.size) }.to_vec()
    });
    unload_game();
    let loaded = guarded("retro_load_game", Err("it panicked".into()), || {
        Playing::load(core(made), path, data)
    });
    match loaded {
        Ok(playing) => {
            *lock(&PLAYING) = Some(Only(playing));
            true
        }
        Err(why) => {
            say(&why);
            false
        }
    }
}

/// `retro_unload_game`: the saves are kept, and the console is off.
pub fn unload_game() {
    let playing = lock(&PLAYING).take();
    if let Some(Only(mut playing)) = playing {
        guarded("retro_unload_game", (), || {
            playing.keep_saves();
            if playing.console.pace() == Pace::Own {
                playing.console.run(false);
            }
            playing.console.turn_off();
            drop(playing);
        });
    }
}

/// `retro_get_region`: by the frame rate.
pub fn region() -> c_uint {
    if lock(&AV).timing.fps < 55.0 { 1 } else { 0 }
}

/// `retro_get_memory_data`: exposes primary system RAM (`MEMORY_SYSTEM_RAM`) when the core
/// implements [`Console::system_ram`], enabling RetroArch cheats and RetroAchievements.
pub fn memory_data(id: c_uint) -> *mut c_void {
    if id != sys::MEMORY_SYSTEM_RAM {
        return std::ptr::null_mut();
    }
    with_playing("retro_get_memory_data", |playing| {
        playing.console.system_ram().map_or(std::ptr::null_mut(), |ram| ram.as_mut_ptr().cast())
    })
    .unwrap_or(std::ptr::null_mut())
}

/// `retro_get_memory_size`: byte length of `MEMORY_SYSTEM_RAM` when exposed by the core.
pub fn memory_size(id: c_uint) -> usize {
    if id != sys::MEMORY_SYSTEM_RAM {
        return 0;
    }
    with_playing("retro_get_memory_size", |playing| {
        playing.console.system_ram().map_or(0, |ram| ram.len())
    })
    .unwrap_or(0)
}

/// The game that is played. libretro calls a core from one thread at a time, and this is only
/// used from libretro's functions, behind [`PLAYING`]'s lock.
struct Only(Playing);

// SAFETY: the console is used by one thread at a time: libretro's calls do not overlap, and
// each takes the lock.
unsafe impl Send for Only {}

/// What a console is turned on from.
enum Source {
    Bytes(Vec<u8>),
    Disc(PathBuf, LoadDisc),
    Path(PathBuf, LoadPath),
    Loaded(PathBuf, &'static dyn LoadPaths),
}

impl Source {
    fn new(
        opens: Opens,
        kinds: &[&str],
        path: Option<PathBuf>,
        data: Option<Vec<u8>>,
    ) -> Result<Self, String> {
        let read = |path: Option<PathBuf>| {
            let path = path.ok_or("the front end gave neither the game nor its path")?;
            files::read_game(&path, kinds)
        };
        let path_of =
            |path: Option<PathBuf>| path.ok_or("the front end did not give the game's path");
        Ok(match opens {
            Opens::Files => Self::Bytes(match data {
                Some(data) => data,
                None => read(path)?,
            }),
            Opens::Discs(load) => match path {
                Some(path) if is_disc(&path) => Self::Disc(path, load),
                path => Self::Bytes(match data {
                    Some(data) => data,
                    None => read(path)?,
                }),
            },
            Opens::Paths(load) => Self::Path(path_of(path)?, load),
            Opens::Loaded(loaded) => Self::Loaded(path_of(path)?, loaded),
        })
    }

    fn turn_on(&self, emulator: &Emulator, start: &Start) -> Result<Box<dyn Console>, String> {
        match self {
            Self::Bytes(game) => (emulator.load)(game, start),
            Self::Disc(path, load) => {
                let disc =
                    Disc::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                load(disc, start)
            }
            Self::Path(path, load) => load(path, start),
            Self::Loaded(path, loaded) => loaded.load(path, start),
        }
    }
}

fn is_disc(path: &Path) -> bool {
    let end = path.extension().unwrap_or_default();
    ["cue", "chd"].iter().any(|disc| end.eq_ignore_ascii_case(disc)) || Disc::is_in_zip(path)
}

/// Which of the saves that are kept as files it is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Battery,
    Card(usize),
}

struct Kept {
    which: Which,
    file: Battery,
}

fn kept_now(console: &dyn Console, which: Which) -> Option<&[u8]> {
    match which {
        Which::Battery => console.battery(),
        Which::Card(port) => console.card(port),
    }
}

/// The saves of a console that was just turned on, as the app keeps them: the game's in
/// `saves/<id>.sav`, and the player's own for each port that it asked for in `cards/`.
fn keep_saves(
    console: &mut dyn Console,
    start: &Start,
    data_dir: &Path,
) -> Result<Vec<Kept>, String> {
    let (battery, cards) = start.asked_for();
    let before = |path: &Path, now: &[u8]| std::fs::read(path).unwrap_or_else(|_| now.to_vec());
    let mut kept = Vec::new();
    if let Some(now) = console.battery().map(<[u8]>::to_vec) {
        let id = files::game_id(&console.data());
        let path = data_dir.join("saves").join(format!("{id}.sav"));
        let file = if battery {
            Battery::read_before(path.clone(), before(&path, &now))
        } else {
            Battery::open(path, &now, |kept| console.load_battery(kept))?
        };
        kept.push(Kept { which: Which::Battery, file });
    }
    for (port, asked) in cards.into_iter().enumerate() {
        if let (true, Some(now)) = (asked, console.card(port)) {
            let path = data_dir.join("cards").join(format!("port{}.sav", port + 1));
            let file = Battery::read_before(path.clone(), before(&path, now));
            kept.push(Kept { which: Which::Card(port), file });
        }
    }
    Ok(kept)
}

/// A setting as a core option: its key, its values as libretro names them with their labels,
/// and its default.
type OptionTexts = (CString, Vec<(CString, Option<CString>)>, CString);

/// The console's settings as core options, which live as long as the library.
struct Options {
    /// For each setting: its key, its values as libretro names them, and their labels.
    settings: Vec<OptionTexts>,
    /// The values of each, by their place: what each text is.
    values: Vec<Vec<i32>>,
    defaults: Vec<i32>,
    labels: Vec<CString>,
}

static OPTIONS: OnceLock<Options> = OnceLock::new();

/// The most values that libretro shows for an option: the last of its places ends the list.
const MOST_VALUES: usize = sys::NUM_CORE_OPTION_VALUES_MAX - 1;

/// A setting's values, as libretro names them, with their labels, and what each is.
#[must_use]
pub fn values(setting: &Setting) -> Vec<(String, Option<String>, i32)> {
    match setting.values {
        Values::Toggle => vec![("disabled".into(), None, 0), ("enabled".into(), None, 1)],
        Values::Choice(_) | Values::Files(_) => {
            let names = setting.values.names().unwrap_or_default().into_iter().take(MOST_VALUES);
            names.zip(0..).map(|(name, at)| (name.to_owned(), None, at)).collect()
        }
        Values::Range(first, last, step, unit) => {
            let step = step.max(1);
            let count = ((last - first) / step + 1).max(1) as usize;
            // libretro shows at most so many: the steps are made longer.
            let step = step * count.div_ceil(MOST_VALUES) as i32;
            (first..=last)
                .step_by(step as usize)
                .map(|n| (n.to_string(), Some(format!("{n}{unit}")), n))
                .collect()
        }
    }
}

/// The key of a setting's core option.
#[must_use]
pub fn key(emulator: &Emulator, setting: &Setting) -> String {
    format!("{}_{}", emulator.name, setting.name)
}

fn options(emulator: &'static Emulator) -> &'static Options {
    OPTIONS.get_or_init(|| {
        let text = |text: String| CString::new(text).unwrap_or_default();
        let mut options = Options {
            settings: Vec::new(),
            values: Vec::new(),
            defaults: Vec::new(),
            labels: Vec::new(),
        };
        for setting in emulator.settings {
            let all = values(setting);
            let default = all
                .iter()
                .find(|(_, _, value)| *value == setting.default)
                .or(all.first())
                .map_or(String::new(), |(name, _, _)| name.clone());
            let label = if setting.at_reset {
                format!("{} (after a reset)", setting.label)
            } else {
                setting.label.to_owned()
            };
            options.labels.push(text(label));
            options.values.push(all.iter().map(|(_, _, value)| *value).collect());
            options.defaults.push(setting.default);
            let names = all.into_iter().map(|(name, label, _)| (text(name), label.map(text)));
            options.settings.push((text(key(emulator, setting)), names.collect(), text(default)));
        }
        options
    })
}

impl Options {
    /// Tells the front end, as core options v2 (or v1) where it has them, and as variables otherwise.
    fn offer(&self) {
        if self.settings.is_empty() {
            return;
        }
        let mut version: c_uint = 0;
        let has_version = environment(sys::ENVIRONMENT_GET_CORE_OPTIONS_VERSION, &mut version);
        let none = CoreOptionValue { value: std::ptr::null(), label: std::ptr::null() };
        if has_version && version >= 2 {
            let categories = [CoreOptionV2Category {
                key: std::ptr::null(),
                desc: std::ptr::null(),
                info: std::ptr::null(),
            }];
            let mut definitions: Vec<CoreOptionV2Definition> = self
                .settings
                .iter()
                .zip(&self.labels)
                .map(|((key, names, default), label)| {
                    let mut values = [none; sys::NUM_CORE_OPTION_VALUES_MAX];
                    for (into, (name, label)) in values.iter_mut().zip(names) {
                        let label = label.as_ref().map_or(std::ptr::null(), |l| l.as_ptr());
                        *into = CoreOptionValue { value: name.as_ptr(), label };
                    }
                    CoreOptionV2Definition {
                        key: key.as_ptr(),
                        desc: label.as_ptr(),
                        desc_categorized: std::ptr::null(),
                        info: std::ptr::null(),
                        info_categorized: std::ptr::null(),
                        category_key: std::ptr::null(),
                        values,
                        default_value: default.as_ptr(),
                    }
                })
                .collect();
            definitions.push(CoreOptionV2Definition {
                key: std::ptr::null(),
                desc: std::ptr::null(),
                desc_categorized: std::ptr::null(),
                info: std::ptr::null(),
                info_categorized: std::ptr::null(),
                category_key: std::ptr::null(),
                values: [none; sys::NUM_CORE_OPTION_VALUES_MAX],
                default_value: std::ptr::null(),
            });
            let mut v2 = CoreOptionsV2 {
                categories: categories.as_ptr(),
                definitions: definitions.as_ptr(),
            };
            if environment(sys::ENVIRONMENT_SET_CORE_OPTIONS_V2, &mut v2) {
                return;
            }
        }
        if has_version && version >= 1 {
            let mut definitions: Vec<CoreOptionDefinition> = self
                .settings
                .iter()
                .zip(&self.labels)
                .map(|((key, names, default), label)| {
                    let mut values = [none; sys::NUM_CORE_OPTION_VALUES_MAX];
                    for (into, (name, label)) in values.iter_mut().zip(names) {
                        let label = label.as_ref().map_or(std::ptr::null(), |l| l.as_ptr());
                        *into = CoreOptionValue { value: name.as_ptr(), label };
                    }
                    CoreOptionDefinition {
                        key: key.as_ptr(),
                        desc: label.as_ptr(),
                        info: std::ptr::null(),
                        values,
                        default_value: default.as_ptr(),
                    }
                })
                .collect();
            definitions.push(CoreOptionDefinition {
                key: std::ptr::null(),
                desc: std::ptr::null(),
                info: std::ptr::null(),
                values: [none; sys::NUM_CORE_OPTION_VALUES_MAX],
                default_value: std::ptr::null(),
            });
            // The front end copies them during the call.
            if environment(sys::ENVIRONMENT_SET_CORE_OPTIONS, &mut definitions[0]) {
                return;
            }
        }
        // Variables: "Label; first|second", and the first is the default.
        let texts: Vec<CString> = self
            .settings
            .iter()
            .zip(&self.labels)
            .map(|((_, names, default), label)| {
                let names = names.iter().map(|(name, _)| name.to_string_lossy());
                let (first, rest): (Vec<_>, Vec<_>) =
                    names.partition(|name| name.as_bytes() == default.as_bytes());
                let all: Vec<_> = first.into_iter().chain(rest).collect();
                let text = format!("{}; {}", label.to_string_lossy(), all.join("|"));
                CString::new(text).unwrap_or_default()
            })
            .collect();
        let mut variables: Vec<Variable> = self
            .settings
            .iter()
            .zip(&texts)
            .map(|((key, _, _), text)| Variable { key: key.as_ptr(), value: text.as_ptr() })
            .collect();
        variables.push(Variable { key: std::ptr::null(), value: std::ptr::null() });
        environment(sys::ENVIRONMENT_SET_VARIABLES, &mut variables[0]);
    }

    /// What the front end says each setting is now: by its place, and the default where it says
    /// nothing that is known.
    fn read(&self) -> Vec<i32> {
        self.settings
            .iter()
            .zip(&self.values)
            .zip(&self.defaults)
            .map(|(((key, names, _), values), &default)| {
                let mut variable = Variable { key: key.as_ptr(), value: std::ptr::null() };
                if !environment(sys::ENVIRONMENT_GET_VARIABLE, &mut variable)
                    || variable.value.is_null()
                {
                    return default;
                }
                // SAFETY: the front end's string, which lasts until it is asked again.
                let value = unsafe { CStr::from_ptr(variable.value) };
                names
                    .iter()
                    .position(|(name, _)| name.as_c_str() == value)
                    .map_or(default, |at| values[at])
            })
            .collect()
    }

    /// Tells the front end that a setting has another value.
    fn write(&self, setting: usize, value: i32) {
        let Some(at) = self.values[setting].iter().position(|&v| v == value) else { return };
        let (key, names, _) = &self.settings[setting];
        let mut variable = Variable { key: key.as_ptr(), value: names[at].0.as_ptr() };
        environment(sys::ENVIRONMENT_SET_VARIABLE, &mut variable);
    }
}

/// Four ports, each with a RetroPad or nothing.
fn controller_info() -> Vec<ControllerInfo> {
    /// Descriptions that only point at strings that last as long as the program.
    struct Types([ControllerDescription; 2]);
    // SAFETY: nothing writes them, and what they point at is never written.
    unsafe impl Sync for Types {}
    static TYPES: Types = Types([
        ControllerDescription { desc: c"RetroPad".as_ptr(), id: sys::DEVICE_JOYPAD },
        ControllerDescription { desc: c"None".as_ptr(), id: sys::DEVICE_NONE },
    ]);
    let port = || ControllerInfo { types: TYPES.0.as_ptr(), num_types: TYPES.0.len() as c_uint };
    let mut all: Vec<ControllerInfo> = (0..PLAYERS).map(|_| port()).collect();
    all.push(ControllerInfo { types: std::ptr::null(), num_types: 0 });
    all
}

/// Names the console's buttons and sticks on the RetroPad, for the front end's screens.
fn describe(emulator: &Emulator, console: &dyn Console) {
    static NAMES: OnceLock<Vec<CString>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let buttons = emulator.buttons.iter().map(|button| button.name);
        let axes = console.axes().iter().map(|axis| axis.names[1]);
        buttons
            .chain(axes)
            .map(|name| CString::new(name.replace('_', " ")).unwrap_or_default())
            .collect()
    });
    let mut all = Vec::new();
    for port in 0..PLAYERS as c_uint {
        for (button, name) in emulator.buttons.iter().zip(names) {
            let Some(&(id, _)) = RETROPAD.iter().find(|(_, pad)| *pad == button.pad) else {
                continue;
            };
            all.push(InputDescriptor {
                port,
                device: sys::DEVICE_JOYPAD,
                index: 0,
                id,
                description: name.as_ptr(),
            });
        }
        for (axis, name) in console.axes().iter().zip(&names[emulator.buttons.len()..]) {
            let (index, id) = match axis.pad {
                "left_x" => (sys::ANALOG_LEFT, sys::ANALOG_X),
                "left_y" => (sys::ANALOG_LEFT, sys::ANALOG_Y),
                "right_x" => (sys::ANALOG_RIGHT, sys::ANALOG_X),
                _ => (sys::ANALOG_RIGHT, sys::ANALOG_Y),
            };
            all.push(InputDescriptor {
                port,
                device: sys::DEVICE_ANALOG,
                index,
                id,
                description: name.as_ptr(),
            });
        }
    }
    all.push(InputDescriptor {
        port: 0,
        device: 0,
        index: 0,
        id: 0,
        description: std::ptr::null(),
    });
    environment(sys::ENVIRONMENT_SET_INPUT_DESCRIPTORS, &mut all[0]);
}

/// A RetroPad, read once a frame, as a gamepad is to the app.
#[derive(Default)]
struct RetroPad {
    buttons: u16,
    /// Left x and y, right x and y, from -1 to 1, with up above zero.
    sticks: [f32; 4],
    /// How far each button is pressed, from 0 to 1, by its id.
    pressure: [f32; 16],
}

/// The RetroPad's id of a gamepad's button, by position.
fn retropad_id(button: PadButton) -> Option<c_uint> {
    let pad = match button {
        PadButton::South => "south",
        PadButton::East => "east",
        PadButton::West => "west",
        PadButton::North => "north",
        PadButton::DPadUp => "up",
        PadButton::DPadDown => "down",
        PadButton::DPadLeft => "left",
        PadButton::DPadRight => "right",
        PadButton::LeftTrigger => "l1",
        PadButton::RightTrigger => "r1",
        PadButton::LeftTrigger2 => "l2",
        PadButton::RightTrigger2 => "r2",
        PadButton::LeftThumb => "l3",
        PadButton::RightThumb => "r3",
        PadButton::Start => "start",
        PadButton::Select => "select",
        _ => return None,
    };
    RETROPAD.iter().find(|(_, name)| *name == pad).map(|&(id, _)| id)
}

impl PadRead for RetroPad {
    fn is_pressed(&self, button: PadButton) -> bool {
        retropad_id(button).is_some_and(|id| self.buttons >> id & 1 != 0)
    }

    fn value(&self, axis: PadAxis) -> f32 {
        match axis {
            PadAxis::LeftStickX => self.sticks[0],
            PadAxis::LeftStickY => self.sticks[1],
            PadAxis::RightStickX => self.sticks[2],
            PadAxis::RightStickY => self.sticks[3],
            _ => 0.0,
        }
    }

    fn pressure(&self, button: PadButton) -> f32 {
        retropad_id(button).map_or(0.0, |id| self.pressure[id as usize])
    }
}

impl RetroPad {
    /// What a port holds now.
    fn read(input: InputState, port: c_uint, bitmasks: bool, analog: bool) -> Self {
        // SAFETY: the front end's function, with numbers that libretro.h names.
        let state = |device, index, id| unsafe { input(port, device, index, id) };
        let buttons = if bitmasks {
            state(sys::DEVICE_JOYPAD, 0, sys::JOYPAD_MASK) as u16
        } else {
            (0..16).fold(0, |all, id| all | u16::from(state(sys::DEVICE_JOYPAD, 0, id) != 0) << id)
        };
        let axis = |index, id| f32::from(state(sys::DEVICE_ANALOG, index, id)) / 32767.0;
        let sticks = [
            axis(sys::ANALOG_LEFT, sys::ANALOG_X),
            -axis(sys::ANALOG_LEFT, sys::ANALOG_Y),
            axis(sys::ANALOG_RIGHT, sys::ANALOG_X),
            -axis(sys::ANALOG_RIGHT, sys::ANALOG_Y),
        ]
        .map(|at| at.clamp(-1.0, 1.0));
        let mut pressure = [0.0; 16];
        for (id, pressure) in pressure.iter_mut().enumerate() {
            let held = buttons >> id & 1 != 0;
            let how_far =
                if analog { axis(sys::ANALOG_BUTTON, id as c_uint).clamp(0.0, 1.0) } else { 0.0 };
            *pressure = if how_far > 0.0 { how_far } else { f32::from(u8::from(held)) };
        }
        Self { buttons, sticks, pressure }
    }
}

/// Bounded stereo audio ring bridging a live (`Pace::Own`) core's [`SoundFeed`] to libretro's
/// per-frame `retro_run` audio batch callback.
struct LiveAudioState {
    samples: VecDeque<i16>,
    capacity_frames: usize,
    period_frames: usize,
    drained: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct LiveSoundSink(Mutex<LiveAudioState>);

impl LiveSoundSink {
    fn new(sample_rate: f64, frame_rate: f64) -> Self {
        let rate =
            if sample_rate.is_finite() && sample_rate > 0.0 { sample_rate } else { 48_000.0 };
        let fps = if frame_rate.is_finite() && frame_rate > 0.0 { frame_rate } else { 60.0 };
        let period_frames = (rate / fps).round().clamp(256.0, 4096.0) as usize;
        // ~100 ms of stereo headroom, at least 4 periods.
        let capacity_frames = (period_frames * 6).max(4096);
        Self(Mutex::new(LiveAudioState {
            samples: VecDeque::with_capacity(capacity_frames * 2),
            capacity_frames,
            period_frames,
            drained: None,
        }))
    }

    fn drain_into(&self, out: &mut Vec<i16>) {
        out.clear();
        let cb = {
            let mut state = lock(&self.0);
            if state.samples.is_empty() {
                return;
            }
            out.extend(state.samples.drain(..));
            state.drained.clone()
        };
        if let Some(cb) = cb {
            cb();
        }
    }
}

impl SoundSink for LiveSoundSink {
    fn push(&self, samples: &[i16]) {
        let even = &samples[..samples.len() / 2 * 2];
        if even.is_empty() {
            return;
        }
        let mut state = lock(&self.0);
        let max_samples = state.capacity_frames * 2;
        let room = max_samples.saturating_sub(state.samples.len());
        let take = even.len().min(room);
        if take > 0 {
            state.samples.extend(&even[..take]);
        }
    }

    fn queued(&self) -> usize {
        lock(&self.0).samples.len() / 2
    }

    fn period(&self) -> usize {
        lock(&self.0).period_frames
    }

    fn capacity(&self) -> usize {
        lock(&self.0).capacity_frames
    }

    fn on_drained(&self, drained: Arc<dyn Fn() + Send + Sync>) {
        lock(&self.0).drained = Some(drained);
    }
}

/// Waker gate for a live (`Pace::Own`) core so `retro_run` can wait up to one frame period for
/// the core's worker thread to signal a fresh picture instead of returning immediate duplicates.
struct LiveFrameGate {
    seq: Mutex<u64>,
    cvar: Condvar,
}

impl LiveFrameGate {
    fn new() -> Self {
        Self { seq: Mutex::new(0), cvar: Condvar::new() }
    }

    fn notify(&self) {
        let mut seq = lock(&self.seq);
        *seq = seq.wrapping_add(1);
        self.cvar.notify_all();
    }

    fn current(&self) -> u64 {
        *lock(&self.seq)
    }

    fn wait_next(&self, seen: u64, timeout: Duration) {
        let seq = lock(&self.seq);
        if *seq != seen {
            return;
        }
        let _ = self
            .cvar
            .wait_timeout_while(seq, timeout, |current| *current == seen)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// A game that is played.
struct Playing {
    console: Box<dyn Console>,
    emulator: &'static Emulator,
    source: Source,
    companions: CompanionFiles,
    game_name: Option<String>,
    data_dir: PathBuf,
    /// The console's own settings now, and when it was turned on.
    values: Vec<i32>,
    turned_on_with: Vec<i32>,
    controls: Controls,
    /// Where the console puts its picture, and what its older `draw` writes into.
    memory: Vec<u8>,
    scratch: Vec<u8>,
    /// Live (`Pace::Own`) sound sink, frame wake gate, and reusable drain buffer.
    live_sound: Option<Arc<LiveSoundSink>>,
    live_wake: Option<Arc<LiveFrameGate>>,
    audio_scratch: Vec<i16>,
    kept: Vec<Kept>,
    frames: u64,
    plugged: [bool; PLAYERS],
    /// The state that `retro_serialize_size` made, until the next frame.
    state: Option<Vec<u8>>,
    /// Why the game stopped, if it did.
    stopped: Option<String>,
    rumble: Option<SetRumbleState>,
    rumbled: [[u16; 2]; PLAYERS],
    bitmasks: bool,
    analog: bool,
}

impl Playing {
    fn load(core: Core, path: Option<PathBuf>, data: Option<Vec<u8>>) -> Result<Self, String> {
        let emulator = found(core.emulator);
        let (kinds, _) = kinds(core);
        let game_name =
            path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        let companions =
            match path.as_ref().and_then(|p| p.parent()).filter(|p| !p.as_os_str().is_empty()) {
                Some(dir) => CompanionFiles::from_dir(dir.to_path_buf()),
                None => CompanionFiles::empty(),
            };
        let source = Source::new(core.opens, &kinds, path, data)?;
        let data_dir = data_dir(emulator);
        let options = options(emulator);
        let values = options.read();
        let wake_gate = Arc::new(LiveFrameGate::new());
        let wake_for_core = Arc::clone(&wake_gate);
        let waker = Waker::from_fn(move || wake_for_core.notify());
        let mut start = Start::in_folder(&values, &data_dir)
            .with_settings(emulator.settings)
            .with_companions(companions.clone())
            .with_waker(waker);
        if let Some(name) = &game_name {
            start = start.with_game_name(name.clone());
        }
        let mut console = source.turn_on(emulator, &start)?;
        let is_live = console.pace() == Pace::Own;
        let (live_sound, live_wake) = if is_live {
            let sink = Arc::new(LiveSoundSink::new(console.sound_rate(), console.frame_rate()));
            console.sound_feed(SoundFeed::from_sink(sink.clone()));
            (Some(sink), Some(wake_gate))
        } else {
            (None, None)
        };
        let kept = keep_saves(&mut *console, &start, &data_dir)?;
        let mut format = sys::PIXEL_FORMAT_XRGB8888;
        if !environment(sys::ENVIRONMENT_SET_PIXEL_FORMAT, &mut format) {
            return Err("the front end does not take pictures in XRGB8888".into());
        }
        // A console's state need not keep one size (mdemu's changes as a Mega CD game runs):
        // the front end is told, as run-ahead and netplay would take a fixed size otherwise.
        let mut quirks = sys::SERIALIZATION_QUIRK_CORE_VARIABLE_SIZE;
        environment(sys::ENVIRONMENT_SET_SERIALIZATION_QUIRKS, &mut quirks);
        let analog = console.analog();
        let controls =
            Controls::new(emulator.name, emulator.buttons, console.axes()).with_analog(analog);
        let mut playing = Self {
            controls,
            emulator,
            source,
            companions,
            game_name,
            data_dir,
            turned_on_with: values.clone(),
            values,
            memory: Vec::new(),
            scratch: Vec::new(),
            live_sound,
            live_wake,
            audio_scratch: Vec::new(),
            kept,
            frames: 0,
            plugged: [true, false, false, false],
            state: None,
            stopped: None,
            rumble: None,
            rumbled: [[0; 2]; PLAYERS],
            bitmasks: environment(sys::ENVIRONMENT_GET_INPUT_BITMASKS, &mut false),
            analog: !analog.is_empty(),
            console,
        };
        describe(emulator, &*playing.console);
        if playing.console.rumbles() {
            let mut rumble = RumbleInterface { set_rumble_state: None };
            if environment(sys::ENVIRONMENT_GET_RUMBLE_INTERFACE, &mut rumble) {
                playing.rumble = rumble.set_rumble_state;
            }
            playing.console.set_rumble(playing.rumble.is_some());
        }
        if playing.console.uses_netpacket() {
            let mut cb = NetpacketCallback {
                start: Some(netpacket_start),
                receive: Some(netpacket_receive),
                stop: Some(netpacket_stop),
                poll: Some(netpacket_poll),
                connected: Some(netpacket_connected),
                disconnected: Some(netpacket_disconnected),
                protocol_version: std::ptr::null(),
            };
            environment(sys::ENVIRONMENT_SET_NETPACKET_INTERFACE, &mut cb);
        }
        playing.turned_on();
        playing.update_option_visibility();
        if is_live {
            playing.console.run(true);
        }
        // The first picture says the picture's size before the first frame.
        let size = playing.present().unwrap_or((0, 0));
        let fps = playing.console.frame_rate();
        let sample_rate = playing.console.sound_rate();
        let aspect = emulator
            .first_shape_for(playing.console.square(), playing.console.preferred_shape())
            as f32;
        let (base_width, base_height, max_width, max_height) = if size != (0, 0) {
            (size.0, size.1, size.0 * 2, size.1 * 2)
        } else if is_live {
            // Live cores render asynchronously and may not have produced a frame yet at load.
            // Give the front end a valid non-zero initial geometry; `resize` updates it once the
            // first picture arrives.
            (1280, 720, 1920, 1080)
        } else {
            (0, 0, 0, 0)
        };
        *lock(&AV) = SystemAvInfo {
            geometry: GameGeometry {
                base_width,
                base_height,
                // Room for a picture twice as large, such as a high resolution of the console.
                max_width,
                max_height,
                aspect_ratio: aspect,
            },
            timing: SystemTiming { fps, sample_rate },
        };
        Ok(playing)
    }

    /// What follows turning the console on: what is plugged in.
    fn turned_on(&mut self) {
        for (player, &plugged) in self.plugged.iter().enumerate() {
            self.console.plug(player, plugged);
        }
    }

    fn run(&mut self, front: Front) {
        self.state = None;
        self.update_settings();
        if self.stopped.is_none() {
            let input = self.input(front);
            if self.console.uses_mouse()
                && let Some(read) = front.input
            {
                let pointer = self.pointer(read);
                self.console.set_pointer(pointer);
            }
            if let Err(why) = self.console.step(&input) {
                self.stop(why);
            }
        }
        if let Some(video) = front.video {
            let shown = if self.stopped.is_some() {
                None
            } else if let Some(gate) = self.live_wake.clone() {
                let seen = gate.current();
                if let Some(size) = self.present() {
                    Some(size)
                } else {
                    let fps = self.console.frame_rate().max(1.0);
                    // Wait slightly longer than one nominal frame period so OS timer slack on a
                    // wall-clock paced live core does not cause spurious duplicate frames, while
                    // staying bounded if the core is stalled.
                    let timeout = Duration::from_secs_f64((1.25 / fps).clamp(0.005, 0.035));
                    gate.wait_next(seen, timeout);
                    self.present()
                }
            } else {
                self.present()
            };
            match shown {
                Some((width, height)) => {
                    let pitch = width as usize * 4;
                    // SAFETY: the picture has `height` rows of `pitch` bytes, and lasts for the call.
                    unsafe { video(self.memory.as_ptr().cast(), width, height, pitch) };
                }
                // SAFETY: a null picture is libretro's duplicate.
                None => unsafe { video(std::ptr::null(), 0, 0, 0) },
            }
        }
        if self.stopped.is_none() {
            self.sound(front);
            self.rumble();
        }
        self.frames += 1;
        if self.frames.is_multiple_of(KEEP_EVERY) {
            self.keep_saves();
        }
        let fps = self.console.frame_rate();
        let mut av = *lock(&AV);
        if av.timing.fps != fps {
            av.timing.fps = fps;
            *lock(&AV) = av;
            environment(sys::ENVIRONMENT_SET_SYSTEM_AV_INFO, &mut av);
        }
    }

    /// What each player holds, through the core's default mapping.
    fn input(&self, front: Front) -> [Input; PLAYERS] {
        let mut input = [Input::default(); PLAYERS];
        let Some(read) = front.input else { return input };
        for ((port, input), _) in (0..).zip(&mut input).zip(&self.plugged).filter(|(_, p)| **p) {
            let pad = RetroPad::read(read, port, self.bitmasks, self.analog);
            *input = self.controls.gamepad(&pad);
        }
        input
    }

    /// The light gun of the first port, as the mouse is to the app.
    fn pointer(&self, read: InputState) -> Pointer {
        // SAFETY: the front end's function, with numbers that libretro.h names.
        let state = |id| unsafe { read(0, sys::DEVICE_LIGHTGUN, 0, id) };
        let (width, height) = {
            let av = lock(&AV);
            (
                i32::try_from(av.geometry.base_width).unwrap_or(0),
                i32::try_from(av.geometry.base_height).unwrap_or(0),
            )
        };
        let across = |at: i16, size: i32| (i32::from(at) + 0x7fff) * size / 0xfffe;
        let dot = (state(sys::LIGHTGUN_IS_OFFSCREEN) == 0).then(|| {
            (
                across(state(sys::LIGHTGUN_SCREEN_X), width),
                across(state(sys::LIGHTGUN_SCREEN_Y), height),
            )
        });
        let buttons = [state(sys::LIGHTGUN_TRIGGER) != 0, state(sys::LIGHTGUN_AUX_A) != 0];
        Pointer { dot, buttons }
    }

    /// The console's picture, in memory and as libretro takes it, or none for the same as
    /// before.
    fn present(&mut self) -> Option<(u32, u32)> {
        let mut screen = Screen::in_memory(&mut self.memory, &mut self.scratch);
        let shown = self.console.present(&mut screen).map(|()| screen.pixels_put());
        let (width, height) = match shown {
            Ok(Some(size)) => size,
            Ok(None) => return None,
            Err(why) => {
                self.stop(why);
                return None;
            }
        };
        let bytes = width as usize * height as usize * 4;
        for dot in self.memory[..bytes].as_chunks_mut::<4>().0 {
            let [red, green, blue, _] = *dot;
            // XRGB8888 is a word for each dot, in the machine's own order.
            *dot = (u32::from(red) << 16 | u32::from(green) << 8 | u32::from(blue)).to_ne_bytes();
        }
        self.resize((width, height));
        Some((width, height))
    }

    /// Tells the front end of a picture of another size or aspect ratio.
    fn resize(&self, (width, height): (u32, u32)) {
        let mut av = *lock(&AV);
        let geometry = &mut av.geometry;
        if geometry.max_width == 0 {
            return;
        }
        let aspect =
            self.emulator.first_shape_for(self.console.square(), self.console.preferred_shape())
                as f32;
        let size_changed = (geometry.base_width, geometry.base_height) != (width, height);
        let aspect_changed = (geometry.aspect_ratio - aspect).abs() > 1e-4;
        if !size_changed && !aspect_changed {
            return;
        }
        (geometry.base_width, geometry.base_height) = (width, height);
        geometry.aspect_ratio = aspect;
        let larger = width > geometry.max_width || height > geometry.max_height;
        if larger {
            geometry.max_width = geometry.max_width.max(width);
            geometry.max_height = geometry.max_height.max(height);
        }
        *lock(&AV) = av;
        if larger {
            environment(sys::ENVIRONMENT_SET_SYSTEM_AV_INFO, &mut av);
        } else {
            environment(sys::ENVIRONMENT_SET_GEOMETRY, &mut av.geometry);
        }
    }

    fn sound(&mut self, front: Front) {
        let sound: &[i16] = if let Some(sink) = &self.live_sound {
            sink.drain_into(&mut self.audio_scratch);
            &self.audio_scratch
        } else {
            self.console.sound()
        };
        let mut left = &sound[..sound.len() / 2 * 2];
        if let Some(audio) = front.audio {
            while !left.is_empty() {
                // SAFETY: so many frames of two samples, for the call.
                let taken = unsafe { audio(left.as_ptr(), left.len() / 2) };
                if taken == 0 {
                    break;
                }
                left = &left[(taken * 2).min(left.len())..];
            }
        } else if let Some(one) = front.audio_sample {
            for frame in left.as_chunks::<2>().0 {
                // SAFETY: the front end's function, with a frame of sound.
                unsafe { one(frame[0], frame[1]) };
            }
        }
    }

    fn rumble(&mut self) {
        let Some(rumble) = self.rumble else { return };
        for (player, rumbled) in self.rumbled.iter_mut().enumerate() {
            let now = self.console.motors(player).map(|m| (m.clamp(0.0, 1.0) * 65535.0) as u16);
            if now != *rumbled {
                for (effect, strength) in
                    [sys::RUMBLE_STRONG, sys::RUMBLE_WEAK].into_iter().zip(now)
                {
                    // SAFETY: the front end's function, with a port and an effect that it has.
                    unsafe { rumble(player as c_uint, effect, strength) };
                }
                *rumbled = now;
            }
        }
    }

    /// Mirrors [`Console::shows_setting`] into libretro's `SET_CORE_OPTIONS_DISPLAY`.
    fn update_option_visibility(&self) {
        let opts = options(self.emulator);
        for (i, (key, _, _)) in opts.settings.iter().enumerate() {
            let mut disp =
                CoreOptionDisplay { key: key.as_ptr(), visible: self.console.shows_setting(i) };
            environment(sys::ENVIRONMENT_SET_CORE_OPTIONS_DISPLAY, &mut disp);
        }
    }

    /// Takes the settings that the front end changed: at once, or at the next reset.
    fn update_settings(&mut self) {
        let mut updated = false;
        if !environment(sys::ENVIRONMENT_GET_VARIABLE_UPDATE, &mut updated) || !updated {
            return;
        }
        let options = options(self.emulator);
        let now = options.read();
        let own = self.emulator.settings;
        for (setting, &value) in now.iter().enumerate() {
            if value == self.values[setting] {
                continue;
            }
            self.values[setting] = value;
            if own[setting].at_reset {
                say(&format!("{} is used after a reset", own[setting].label));
                continue;
            }
            self.console.set(setting, value);
            // Turning one on turns off the one that it excludes.
            if value != 0 {
                let this = &own[setting];
                let excluded = own.iter().enumerate().filter(|&(other, that)| {
                    other != setting && (that.name == this.excludes || that.excludes == this.name)
                });
                for (other, that) in excluded {
                    if self.values[other] != 0 {
                        self.values[other] = 0;
                        if !that.at_reset {
                            self.console.set(other, 0);
                        }
                        options.write(other, 0);
                    }
                }
            }
        }
        self.update_option_visibility();
    }

    /// The state for `retro_serialize`, made once until the next frame.
    fn state(&mut self) -> Option<&[u8]> {
        self.make_state(true)
    }

    /// The state for `retro_serialize_size`: silent when savestates are unsupported so front ends
    /// probing capability on game load do not show an on-screen error.
    fn state_quiet(&mut self) -> Option<&[u8]> {
        self.make_state(false)
    }

    fn make_state(&mut self, notify_error: bool) -> Option<&[u8]> {
        if self.stopped.is_some() {
            return None;
        }
        if self.state.is_none() {
            match self.console.save() {
                Ok(state) if !state.is_empty() => self.state = Some(wrapped(&state)),
                Ok(_) => return None,
                Err(why) => {
                    if notify_error {
                        say(&format!("The state cannot be saved: {why}"));
                    } else {
                        log::debug!(target: "libretro", "savestates unavailable: {why}");
                    }
                    return None;
                }
            }
        }
        self.state.as_deref()
    }

    fn load_state(&mut self, state: &[u8]) -> bool {
        // A save that the state does not have is copied first, as the app does.
        for kept in &self.kept {
            if let Some(now) = kept_now(&*self.console, kept.which)
                && let Err(e) = kept.file.back_up(now)
            {
                say(&format!("The state is not loaded, as the save cannot be copied first: {e}"));
                return false;
            }
        }
        match self.console.load_from(state, None) {
            Ok(()) => {
                self.state = None;
                self.stopped = None;
                self.turned_on();
                true
            }
            Err(why) => {
                say(&format!("The state cannot be loaded: {why}"));
                false
            }
        }
    }

    /// Writes the saves that changed.
    fn keep_saves(&mut self) {
        for kept in &mut self.kept {
            if let Some(now) = kept_now(&*self.console, kept.which) {
                kept.file.keep(now);
            }
        }
    }

    /// Turns the console off and on, with the settings that waited. What it keeps stays.
    fn turn_on_again(&mut self) {
        self.keep_saves();
        let was_live = self.console.pace() == Pace::Own;
        if was_live {
            // Release GPU/memory resources of a live core before starting its replacement.
            self.console.run(false);
            self.console.turn_off();
        }
        let wake_gate = Arc::new(LiveFrameGate::new());
        let wake_for_core = Arc::clone(&wake_gate);
        let waker = Waker::from_fn(move || wake_for_core.notify());
        let mut start = Start::in_folder(&self.values, &self.data_dir)
            .with_settings(self.emulator.settings)
            .with_companions(self.companions.clone())
            .with_waker(waker);
        if let Some(name) = &self.game_name {
            start = start.with_game_name(name.clone());
        }
        let mut console = match self.source.turn_on(self.emulator, &start) {
            Ok(console) => console,
            Err(why) => {
                if was_live {
                    self.stopped = Some(why.clone());
                }
                return say(&why);
            }
        };
        let is_live = console.pace() == Pace::Own;
        let (live_sound, live_wake) = if is_live {
            let sink = Arc::new(LiveSoundSink::new(console.sound_rate(), console.frame_rate()));
            console.sound_feed(SoundFeed::from_sink(sink.clone()));
            (Some(sink), Some(wake_gate))
        } else {
            (None, None)
        };
        let kept = match keep_saves(&mut *console, &start, &self.data_dir) {
            Ok(kept) => kept,
            Err(why) => return say(&why),
        };
        let rumbles = self.rumble.is_some() && console.rumbles();
        console.set_rumble(rumbles);
        drop(std::mem::replace(&mut self.console, console));
        self.live_sound = live_sound;
        self.live_wake = live_wake;
        self.kept = kept;
        self.turned_on_with.clone_from(&self.values);
        self.stopped = None;
        self.state = None;
        self.turned_on();
        self.update_option_visibility();
        if is_live {
            self.console.run(true);
        }
    }

    /// The game stops, until a state is loaded or it is reset.
    fn stop(&mut self, why: String) {
        say(&format!("The game stopped: {why}"));
        self.stopped = Some(why);
    }
}

/// Where the emulator's files are: in the front end's save folder, in one named as the
/// emulator is, or the app's own folder when the front end has none.
fn data_dir(emulator: &Emulator) -> PathBuf {
    for command in [sys::ENVIRONMENT_GET_SAVE_DIRECTORY, sys::ENVIRONMENT_GET_SYSTEM_DIRECTORY] {
        let mut folder: *const c_char = std::ptr::null();
        if environment(command, &mut folder) && !folder.is_null() {
            // SAFETY: the front end's string, for the call.
            let folder = unsafe { CStr::from_ptr(folder) }.to_string_lossy().into_owned();
            if !folder.is_empty() {
                return PathBuf::from(folder).join(emulator.name);
            }
        }
    }
    files::default_data_dir(emulator.name).unwrap_or_else(|| PathBuf::from(emulator.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_is_wrapped_and_unwrapped_and_one_of_the_app_is_read_as_it_is() {
        let state = [1, 2, 3];
        let mut buffer = wrapped(&state);
        assert_eq!(&buffer[..4], b"FGLR");
        buffer.extend([0; 5]);
        assert_eq!(unwrapped(&buffer), state);
        assert_eq!(unwrapped(&state), state);
        let plain = b"FGLRxxxxshort";
        assert_eq!(unwrapped(plain), plain, "a length beyond the end is not the adapter's");
    }

    #[test]
    fn values_are_named_as_libretro_shows_them() {
        let setting = |values| Setting {
            name: "x",
            label: "X",
            values,
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: false,
        };
        let names = |values| values_names(&setting(values));
        assert_eq!(names(Values::Toggle), ["disabled", "enabled"]);
        assert_eq!(names(Values::Choice(&["Auto", "NTSC"])), ["Auto", "NTSC"]);
        assert_eq!(names(Values::Range(0, 10, 5, "%")), ["0", "5", "10"]);
        let files = forge_app::standalone::Files {
            found: &["mine.pal"],
            ..forge_app::standalone::Files::new(&["Own"], "p")
        };
        assert_eq!(names(Values::Files(files)), ["Own", "mine.pal"]);
        let long = values(&setting(Values::Range(0, 1000, 1, "")));
        assert!(long.len() <= MOST_VALUES && long.len() > 100, "{}", long.len());
        assert_eq!(values(&setting(Values::Range(0, 10, 5, "%")))[1].1.as_deref(), Some("5%"));
    }

    fn values_names(setting: &Setting) -> Vec<String> {
        values(setting).into_iter().map(|(name, _, _)| name).collect()
    }

    #[test]
    fn the_retropad_is_the_standard_pad_by_position() {
        let pad =
            RetroPad { buttons: 1 << sys::JOYPAD_B | 1 << sys::JOYPAD_X, ..RetroPad::default() };
        assert!(pad.is_pressed(PadButton::South));
        assert!(pad.is_pressed(PadButton::North));
        assert!(!pad.is_pressed(PadButton::East));
        assert!(!pad.is_pressed(PadButton::Mode), "guide is the front end's");
    }

    #[test]
    fn live_sound_sink_buffers_stereo_samples_and_notifies_on_drain() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let sink = Arc::new(LiveSoundSink::new(48_000.0, 60.0));
        assert_eq!(sink.period(), 800);
        assert!(sink.capacity() >= 4096);
        assert_eq!(sink.queued(), 0);

        let drained_calls = Arc::new(AtomicUsize::new(0));
        let counter = drained_calls.clone();
        sink.on_drained(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));

        let feed = SoundFeed::from_sink(sink.clone());
        feed.push(&[100, -100, 200, -200, 999]); // trailing odd sample ignored
        assert_eq!(feed.queued(), 2);

        let mut out = Vec::new();
        sink.drain_into(&mut out);
        assert_eq!(out, [100, -100, 200, -200]);
        assert_eq!(feed.queued(), 0);
        assert_eq!(drained_calls.load(Ordering::Relaxed), 1);

        // Draining when empty does not invoke the callback unnecessarily.
        sink.drain_into(&mut out);
        assert!(out.is_empty());
        assert_eq!(drained_calls.load(Ordering::Relaxed), 1);

        // Overflow drops excess incoming frames rather than growing unboundedly.
        let cap = sink.capacity();
        let big = vec![42i16; (cap + 64) * 2];
        feed.push(&big);
        assert_eq!(feed.queued(), cap);
    }

    #[test]
    fn live_pace_own_console_runs_presents_and_streams_audio_through_adapter() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        static VIDEO_CALLS: AtomicUsize = AtomicUsize::new(0);
        static LAST_SIZE: Mutex<(u32, u32)> = Mutex::new((0, 0));
        static AUDIO_SAMPLES: Mutex<Vec<i16>> = Mutex::new(Vec::new());
        static LIVE_RUNNING: AtomicBool = AtomicBool::new(false);
        static LIVE_OFF: AtomicBool = AtomicBool::new(false);

        unsafe extern "C" fn env_cb(cmd: c_uint, data: *mut c_void) -> bool {
            match cmd {
                sys::ENVIRONMENT_SET_PIXEL_FORMAT => {
                    // SAFETY: adapter passes a valid pointer to c_uint.
                    unsafe { *data.cast::<c_uint>() == sys::PIXEL_FORMAT_XRGB8888 }
                }
                sys::ENVIRONMENT_GET_INPUT_BITMASKS => false,
                sys::ENVIRONMENT_SET_GEOMETRY | sys::ENVIRONMENT_SET_SYSTEM_AV_INFO => true,
                _ => false,
            }
        }

        unsafe extern "C" fn video_cb(
            data: *const c_void,
            width: c_uint,
            height: c_uint,
            _pitch: usize,
        ) {
            VIDEO_CALLS.fetch_add(1, Ordering::Relaxed);
            if !data.is_null() {
                *lock(&LAST_SIZE) = (width, height);
            }
        }

        unsafe extern "C" fn audio_cb(data: *const i16, frames: usize) -> usize {
            // SAFETY: adapter passes `frames * 2` readable i16 samples.
            let slice = unsafe { std::slice::from_raw_parts(data, frames * 2) };
            lock(&AUDIO_SAMPLES).extend_from_slice(slice);
            frames
        }

        struct MockLive {
            feed: Option<SoundFeed>,
            waker: Waker,
            async_ready: Arc<AtomicBool>,
            step_count: usize,
        }

        impl Console for MockLive {
            fn data(&self) -> Vec<u8> {
                b"mocklive".to_vec()
            }
            fn about(&self) -> (&'static str, String) {
                ("Mock", "live".into())
            }
            fn pace(&self) -> Pace {
                Pace::Own
            }
            fn run(&mut self, running: bool) {
                LIVE_RUNNING.store(running, Ordering::Relaxed);
            }
            fn turn_off(&mut self) {
                LIVE_OFF.store(true, Ordering::Relaxed);
            }
            fn sound_feed(&mut self, feed: SoundFeed) {
                self.feed = Some(feed);
            }
            fn step(&mut self, _input: &[Input; PLAYERS]) -> Result<(), String> {
                self.step_count += 1;
                if self.step_count == 1 {
                    if let Some(feed) = &self.feed {
                        feed.push(&[11, 22, 33, 44]);
                    }
                } else if self.step_count == 2 {
                    self.async_ready.store(false, Ordering::Release);
                    let ready = Arc::clone(&self.async_ready);
                    let waker = self.waker.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(2));
                        ready.store(true, Ordering::Release);
                        waker.wake();
                    });
                }
                Ok(())
            }
            fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
                // First present (during load) has no frame yet; after step 1 emits 320x180;
                // after step 2 waits for background worker wake and emits 640x480.
                if self.step_count == 0 {
                    return Ok(());
                }
                if self.step_count == 1 {
                    let px = screen.pixels(320, 180);
                    px.fill(0x7f);
                    return Ok(());
                }
                if self.async_ready.swap(false, Ordering::AcqRel) {
                    let px = screen.pixels(640, 480);
                    px.fill(0x3f);
                }
                Ok(())
            }
            fn square(&self) -> f64 {
                16.0 / 9.0
            }
            fn sound(&self) -> &[i16] {
                &[]
            }
            fn sound_rate(&self) -> f64 {
                48_000.0
            }
            fn frame_rate(&self) -> f64 {
                60.0
            }
            fn set(&mut self, _setting: usize, _value: i32) {}
            fn save(&mut self) -> Result<Vec<u8>, String> {
                Err("no savestates".into())
            }
            fn load_state(&mut self, _state: &[u8]) -> Result<(), String> {
                Err("no savestates".into())
            }
            fn battery(&self) -> Option<&[u8]> {
                None
            }
        }

        fn load_mock(_: &[u8], start: &Start) -> Result<Box<dyn Console>, String> {
            Ok(Box::new(MockLive {
                feed: None,
                waker: start.waker(),
                async_ready: Arc::new(AtomicBool::new(false)),
                step_count: 0,
            }))
        }

        static LIVE_EMU: Emulator = Emulator {
            name: "mocklive",
            version: "0.1.0",
            commit: None,
            files: &["bin"],
            buttons: &[],
            own_screen: true,
            settings: &[],
            help: "",
            load: load_mock,
        };

        fn make_core() -> Core {
            Core { emulator: &LIVE_EMU, opens: Opens::Files }
        }

        VIDEO_CALLS.store(0, Ordering::Relaxed);
        *lock(&LAST_SIZE) = (0, 0);
        lock(&AUDIO_SAMPLES).clear();
        LIVE_RUNNING.store(false, Ordering::Relaxed);
        LIVE_OFF.store(false, Ordering::Relaxed);

        set_environment(make_core, Some(env_cb));
        set_video(Some(video_cb));
        set_audio(Some(audio_cb));

        let payload = [0u8; 4];
        let info = GameInfo {
            path: std::ptr::null(),
            data: payload.as_ptr().cast(),
            size: payload.len(),
            meta: std::ptr::null(),
        };
        // SAFETY: `info` is valid for the duration of `load_game`.
        assert!(unsafe { load_game(make_core, &info) });
        assert!(LIVE_RUNNING.load(Ordering::Relaxed));

        // Initial AV geometry must be non-zero even before the first frame arrives.
        let mut av = SystemAvInfo::default();
        // SAFETY: `av` is a valid writable `SystemAvInfo`.
        unsafe { av_info(&raw mut av) };
        assert_eq!((av.geometry.base_width, av.geometry.base_height), (1280, 720));
        assert_eq!(av.timing.sample_rate, 48_000.0);

        // Unsupported savestates report 0 size cleanly.
        assert_eq!(serialize_size(), 0);

        // One `retro_run` delivers video (updating geometry) and drains pushed live audio.
        run();
        assert_eq!(VIDEO_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(*lock(&LAST_SIZE), (320, 180));
        assert_eq!(lock(&AUDIO_SAMPLES).as_slice(), &[11, 22, 33, 44]);

        // Second `retro_run` waits on `LiveFrameGate` until the background thread wakes it and
        // presents the 640x480 picture rather than immediately reporting a duplicate frame.
        run();
        assert_eq!(VIDEO_CALLS.load(Ordering::Relaxed), 2);
        assert_eq!(*lock(&LAST_SIZE), (640, 480));

        // Unload stops and turns off the live console cleanly.
        unload_game();
        assert!(!LIVE_RUNNING.load(Ordering::Relaxed));
        assert!(LIVE_OFF.load(Ordering::Relaxed));
    }

    #[test]
    fn live_frame_gate_wakes_immediately_when_notified() {
        let gate = Arc::new(LiveFrameGate::new());
        let seen = gate.current();
        gate.notify();
        assert_ne!(gate.current(), seen);
        // Already newer than `seen`: returns without sleeping.
        gate.wait_next(seen, Duration::from_secs(5));
    }
}
