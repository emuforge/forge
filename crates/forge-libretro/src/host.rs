//! **A libretro core played as one of ours.** A front end finds `*_libretro` libraries in a
//! folder ([`Found::find`]), and each becomes a forge-app [`Core`] ([`Found::core`]): its
//! [`Emulator`] is made from what the core says about itself, and its games are opened by their
//! paths ([`Opens::Loaded`]). forge-app plays it as it plays ours: the window, sound, gamepads,
//! the menu, savestates and saves.
//!
//! - **The picture** is taken in any of libretro's three formats and made RGBA once, as the core
//!   gives it. A core that draws with the GPU (`SET_HW_RENDER`) is refused, and says so: the host
//!   draws on the CPU only.
//! - **Input** is the standard pad, by position onto the RetroPad (B at the bottom, A on the
//!   right), with both sticks. libretro's keyboard, mouse and light gun are not given yet.
//! - **Core options** are the core's settings in the menu, and are kept as ours are.
//! - **The game's save** is the core's `SAVE_RAM`, kept as ours are, in `saves/`.
//! - **What the core asks of the front end** that is not here is answered "no", as libretro
//!   allows. Its system folder is `system/` in the data folder, and nothing is ever put there.
//!
//! **One libretro core runs in a process at a time,** as libretro's functions carry no context:
//! a core that is turned on ends the one before it. Loading a library runs its code: a front end
//! loads only what the player put in the folder that they named.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_uint, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use forge_app::screen::Screen;
use forge_app::standalone::{
    AXES, Axis, Button, Console, Core, Emulator, Input, LoadPaths, Opens, PLAYERS, Setting, Start,
    Values,
};

use crate::RETROPAD;
use crate::info::Info;
use crate::sys::{
    self, AudioSample, AudioSampleBatch, CoreOptionDefinition, CoreOptionV2Definition,
    CoreOptionsIntl, CoreOptionsV2, CoreOptionsV2Intl, Environment, GameInfo, InputPoll,
    InputState, LogCallback, LogPrintf, RumbleInterface, SystemAvInfo, SystemInfo, Variable,
    VideoRefresh,
};

/// libretro's functions in a core.
#[derive(Clone, Copy)]
#[allow(missing_docs, reason = "each is libretro's function of the same name")]
pub struct Table {
    pub api_version: unsafe extern "C" fn() -> c_uint,
    pub set_environment: unsafe extern "C" fn(Option<Environment>),
    pub set_video_refresh: unsafe extern "C" fn(Option<VideoRefresh>),
    pub set_audio_sample: unsafe extern "C" fn(Option<AudioSample>),
    pub set_audio_sample_batch: unsafe extern "C" fn(Option<AudioSampleBatch>),
    pub set_input_poll: unsafe extern "C" fn(Option<InputPoll>),
    pub set_input_state: unsafe extern "C" fn(Option<InputState>),
    pub init: unsafe extern "C" fn(),
    pub deinit: unsafe extern "C" fn(),
    pub get_system_info: unsafe extern "C" fn(*mut SystemInfo),
    pub get_system_av_info: unsafe extern "C" fn(*mut SystemAvInfo),
    pub set_controller_port_device: unsafe extern "C" fn(c_uint, c_uint),
    pub reset: unsafe extern "C" fn(),
    pub run: unsafe extern "C" fn(),
    pub serialize_size: unsafe extern "C" fn() -> usize,
    pub serialize: unsafe extern "C" fn(*mut c_void, usize) -> bool,
    pub unserialize: unsafe extern "C" fn(*const c_void, usize) -> bool,
    pub load_game: unsafe extern "C" fn(*const GameInfo) -> bool,
    pub unload_game: unsafe extern "C" fn(),
    pub get_memory_data: unsafe extern "C" fn(c_uint) -> *mut c_void,
    pub get_memory_size: unsafe extern "C" fn(c_uint) -> usize,
}

/// **The table of the `retro_*` functions that [`export!`](crate::export) made in this crate**:
/// a core of ours, played by the host without loading a library, for tests.
#[macro_export]
macro_rules! table {
    () => {
        $crate::host::Table {
            api_version: retro_api_version,
            set_environment: retro_set_environment,
            set_video_refresh: retro_set_video_refresh,
            set_audio_sample: retro_set_audio_sample,
            set_audio_sample_batch: retro_set_audio_sample_batch,
            set_input_poll: retro_set_input_poll,
            set_input_state: retro_set_input_state,
            init: retro_init,
            deinit: retro_deinit,
            get_system_info: retro_get_system_info,
            get_system_av_info: retro_get_system_av_info,
            set_controller_port_device: retro_set_controller_port_device,
            reset: retro_reset,
            run: retro_run,
            serialize_size: retro_serialize_size,
            serialize: retro_serialize,
            unserialize: retro_unserialize,
            load_game: retro_load_game,
            unload_game: retro_unload_game,
            get_memory_data: retro_get_memory_data,
            get_memory_size: retro_get_memory_size,
        }
    };
}

/// A core's library, loaded, or the functions of one that is linked in.
struct Library {
    _loaded: Option<libloading::Library>,
    table: Table,
}

impl Library {
    fn open(found: &Found) -> Result<Self, String> {
        if let Some(table) = found.linked {
            return Ok(Self { _loaded: None, table });
        }
        let path = &found.library;
        let wrong = |e: &dyn std::fmt::Display| format!("cannot load {}: {e}", path.display());
        // SAFETY: loading a library runs its code. The player put it in the folder of cores that
        // they named, which is what that folder is for.
        let loaded = unsafe { libloading::Library::new(path) }.map_err(|e| wrong(&e))?;
        macro_rules! get {
            ($name:literal) => {
                // SAFETY: libretro.h gives the function of this name this type.
                *unsafe { loaded.get(concat!($name, "\0").as_bytes()) }.map_err(|e| wrong(&e))?
            };
        }
        let table = Table {
            api_version: get!("retro_api_version"),
            set_environment: get!("retro_set_environment"),
            set_video_refresh: get!("retro_set_video_refresh"),
            set_audio_sample: get!("retro_set_audio_sample"),
            set_audio_sample_batch: get!("retro_set_audio_sample_batch"),
            set_input_poll: get!("retro_set_input_poll"),
            set_input_state: get!("retro_set_input_state"),
            init: get!("retro_init"),
            deinit: get!("retro_deinit"),
            get_system_info: get!("retro_get_system_info"),
            get_system_av_info: get!("retro_get_system_av_info"),
            set_controller_port_device: get!("retro_set_controller_port_device"),
            reset: get!("retro_reset"),
            run: get!("retro_run"),
            serialize_size: get!("retro_serialize_size"),
            serialize: get!("retro_serialize"),
            unserialize: get!("retro_unserialize"),
            load_game: get!("retro_load_game"),
            unload_game: get!("retro_unload_game"),
            get_memory_data: get!("retro_get_memory_data"),
            get_memory_size: get!("retro_get_memory_size"),
        };
        // SAFETY: libretro's function, which takes nothing.
        let version = unsafe { (table.api_version)() };
        if version != sys::API_VERSION {
            return Err(format!("{} has libretro's API version {version}, not 1", path.display()));
        }
        Ok(Self { _loaded: Some(loaded), table })
    }
}

/// A core option, as the core described it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CoreOption {
    key: String,
    label: String,
    /// Its values, and the label of each.
    values: Vec<(String, String)>,
    default: usize,
}

/// What the core is, once it was asked: its [`Emulator`], and its options in the order of the
/// emulator's settings.
struct Made {
    emulator: &'static Emulator,
    options: Vec<CoreOption>,
    need_path: bool,
}

/// **A libretro core that a front end found:** its library, and what its `.info` says.
pub struct Found {
    /// The library.
    pub library: PathBuf,
    /// What its `.info` says, or nothing when it has none.
    pub info: Info,
    linked: Option<Table>,
    made: OnceLock<Result<Made, String>>,
}

impl std::fmt::Debug for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Found").field("library", &self.library).finish_non_exhaustive()
    }
}

/// The ending of a libretro core's library on this platform, with its `_libretro`.
fn library_end() -> String {
    format!("_libretro{}", std::env::consts::DLL_SUFFIX)
}

impl Found {
    /// The libretro cores in a folder (`*_libretro.so` on Linux), by name, each with the `.info`
    /// beside it. Nothing is loaded.
    #[must_use]
    pub fn find(folder: &Path) -> Vec<Self> {
        let end = library_end();
        let mut found: Vec<Self> = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path.file_name().is_some_and(|name| name.to_string_lossy().ends_with(&end))
            })
            .map(Self::new)
            .collect();
        found.sort_by(|a, b| a.library.cmp(&b.library));
        found
    }

    /// A core's library, with its `.info` beside it if it has one.
    #[must_use]
    pub fn new(library: PathBuf) -> Self {
        let text = std::fs::read_to_string(library.with_extension("info")).unwrap_or_default();
        Self { info: Info::read(&text), library, linked: None, made: OnceLock::new() }
    }

    /// A core whose functions are linked into the program ([`table!`](crate::table)), with this
    /// `.info`: for tests. `name` is its library's name.
    #[must_use]
    pub fn linked(table: Table, name: &str, info: Info) -> Self {
        let library = PathBuf::from(format!("{name}{}", library_end()));
        Self { info, library, linked: Some(table), made: OnceLock::new() }
    }

    /// Its name: its library's, without `_libretro` and the ending (`snes9x`).
    #[must_use]
    pub fn name(&self) -> String {
        let file = self.library.file_name().unwrap_or_default().to_string_lossy();
        file.strip_suffix(&library_end()).unwrap_or(&file).to_owned()
    }

    /// **The core, as forge-app takes it.** The first time, its library is loaded, asked what it
    /// is and for its options, and let go: that is its [`Emulator`], for as long as the program
    /// runs. It is kept, and so is this (`Box::leak`).
    ///
    /// # Errors
    /// The library cannot be loaded, or is not a libretro core.
    pub fn core(&'static self) -> Result<Core, String> {
        let made = self.made.get_or_init(|| self.ask()).as_ref().map_err(Clone::clone)?;
        Ok(Core { emulator: made.emulator, opens: Opens::Loaded(self) })
    }

    /// Loads the library, asks what it is and for its options, and lets it go.
    fn ask(&self) -> Result<Made, String> {
        let library = Library::open(self)?;
        let table = library.table;
        let generation = begin(table, State::new(self, HashMap::new()))?;
        let mut info = SystemInfo {
            library_name: std::ptr::null(),
            library_version: std::ptr::null(),
            valid_extensions: std::ptr::null(),
            need_fullpath: false,
            block_extract: false,
        };
        // SAFETY: libretro's order: the environment first, then what it is, and init.
        unsafe {
            (table.set_environment)(Some(environment));
            (table.get_system_info)(&mut info);
        }
        // SAFETY: the core's strings, which last as long as its library.
        let text = |p: *const c_char| unsafe { owned(p) };
        let version = text(info.library_version);
        let extensions = text(info.valid_extensions);
        let need_path = info.need_fullpath;
        // SAFETY: libretro's order.
        unsafe { (table.init)() };
        let options = state(|state| state.options.clone()).unwrap_or_default();
        // SAFETY: libretro's order: deinit after init.
        unsafe { (table.deinit)() };
        end(generation);
        drop(library);
        let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        let mut files: Vec<&'static str> = extensions
            .split('|')
            .map(|kind| kind.trim().trim_start_matches('.').to_lowercase())
            .filter(|kind| !kind.is_empty())
            .map(leak)
            .collect();
        // The host takes a game out of a ZIP for a core that reads it from memory.
        if !need_path && !files.contains(&"zip") {
            files.push("zip");
        }
        let settings: Vec<Setting> = options.iter().map(|option| setting(option, leak)).collect();
        let emulator = Emulator {
            // Its files are in a folder of this name, apart from an emulator of ours of the same name.
            name: leak(format!("{}_libretro", self.name())),
            version: leak(version),
            commit: None,
            files: Box::leak(files.into_boxed_slice()),
            buttons: &BUTTONS,
            // libretro says nothing of a screen of its own: 4:3 at first, as on a television.
            own_screen: false,
            settings: Box::leak(settings.into_boxed_slice()),
            help: leak(format!("A libretro core: {}", self.library.display())),
            load: |_, _| Err("a libretro core opens its games by their paths".into()),
        };
        Ok(Made { emulator: Box::leak(Box::new(emulator)), options, need_path })
    }
}

impl LoadPaths for Found {
    fn load(&self, path: &Path, start: &Start) -> Result<Box<dyn Console>, String> {
        let made = self.made.get().and_then(|m| m.as_ref().ok());
        let made = made.ok_or("the core was not asked what it is first (Found::core)")?;
        Ok(Box::new(Session::open(self, made, path, start)?))
    }
}

/// A core option as one of our settings: on or off where those are its only values.
fn setting(option: &CoreOption, leak: impl Fn(String) -> &'static str) -> Setting {
    let values = match toggle(option) {
        Some(_) => Values::Toggle,
        None => {
            let labels: Vec<&'static str> =
                option.values.iter().map(|(_, label)| leak(label.clone())).collect();
            Values::Choice(Box::leak(labels.into_boxed_slice()))
        }
    };
    let default = match toggle(option) {
        Some([off, _]) => i32::from(option.default != off),
        None => option.default as i32,
    };
    Setting {
        name: leak(option.key.clone()),
        label: leak(option.label.clone()),
        values,
        default,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    }
}

/// Where "disabled" and "enabled" are, for an option that has only those.
fn toggle(option: &CoreOption) -> Option<[usize; 2]> {
    let at = |name: &str| option.values.iter().position(|(value, _)| value == name);
    match (option.values.len(), at("disabled"), at("enabled")) {
        (2, Some(off), Some(on)) => Some([off, on]),
        _ => None,
    }
}

/// The value of an option that a setting's value is.
fn option_value(option: &CoreOption, value: i32) -> Option<usize> {
    match toggle(option) {
        Some([off, on]) => Some(if value == 0 { off } else { on }),
        None => usize::try_from(value).ok().filter(|&at| at < option.values.len()),
    }
}

/// The RetroPad's buttons, in the order of their ids: a bit for each in [`Input::buttons`].
static BUTTONS: [Button; 16] = {
    let names = [
        "b", "y", "select", "start", "up", "down", "left", "right", "a", "x", "l", "r", "l2", "r2",
        "l3", "r3",
    ];
    let mut buttons = [Button { name: "", pad: "" }; 16];
    let mut id = 0;
    while id < 16 {
        buttons[id] = Button { name: names[id], pad: RETROPAD[id].1 };
        id += 1;
    }
    buttons
};

/// The RetroPad's sticks.
static AXES_OF_PAD: [Axis; AXES] = [
    Axis { names: ["left_stick_left", "left_stick_right"], pad: "left_x", keys: i16::MAX },
    Axis { names: ["left_stick_down", "left_stick_up"], pad: "left_y", keys: i16::MAX },
    Axis { names: ["right_stick_left", "right_stick_right"], pad: "right_x", keys: i16::MAX },
    Axis { names: ["right_stick_down", "right_stick_up"], pad: "right_y", keys: i16::MAX },
];

/// What the core's callbacks see: one core at a time.
struct State {
    generation: u64,
    /// The options that the core described, with the value of each now (by its place).
    options: Vec<CoreOption>,
    now: Vec<usize>,
    /// The values of each option that are given to the core, by their keys.
    chosen: HashMap<String, String>,
    /// The text of each value, which the core is lent.
    texts: Vec<Vec<CString>>,
    updated: bool,
    system: CString,
    save: CString,
    path: CString,
    format: c_uint,
    picture: Vec<u8>,
    size: (u32, u32),
    new_picture: bool,
    sound: Vec<i16>,
    input: [Input; PLAYERS],
    av: SystemAvInfo,
    gpu_asked: bool,
    rumble_asked: bool,
    motors: [[u16; 2]; PLAYERS],
    shutdown: bool,
    /// The functions of the core that runs.
    table: Option<Table>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn lock() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Something with the state of the core that runs, if one does.
fn state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    lock().as_mut().map(f)
}

impl State {
    fn new(found: &Found, chosen: HashMap<String, String>) -> Self {
        let text =
            |path: &Path| CString::new(path.to_string_lossy().as_bytes()).unwrap_or_default();
        Self {
            generation: 0,
            options: Vec::new(),
            now: Vec::new(),
            chosen,
            texts: Vec::new(),
            updated: false,
            system: CString::default(),
            save: CString::default(),
            path: text(&found.library),
            format: sys::PIXEL_FORMAT_0RGB1555,
            picture: Vec::new(),
            size: (0, 0),
            new_picture: false,
            sound: Vec::new(),
            input: [Input::default(); PLAYERS],
            av: SystemAvInfo::default(),
            gpu_asked: false,
            rumble_asked: false,
            motors: [[0; 2]; PLAYERS],
            shutdown: false,
            table: None,
        }
    }

    /// Takes the options that the core described, each with the value that was chosen for it,
    /// or its default.
    fn describe(&mut self, options: Vec<CoreOption>) {
        self.now = options
            .iter()
            .map(|option| {
                let chosen = self.chosen.get(&option.key);
                chosen
                    .and_then(|value| option.values.iter().position(|(v, _)| v == value))
                    .unwrap_or(option.default)
            })
            .collect();
        self.texts = options
            .iter()
            .map(|option| {
                let values = option.values.iter();
                values.map(|(value, _)| CString::new(value.as_str()).unwrap_or_default()).collect()
            })
            .collect();
        self.options = options;
        self.updated = true;
    }
}

/// Starts a core's turn: one that ran before is unloaded first, as one core runs at a time.
fn begin(table: Table, mut new: State) -> Result<u64, String> {
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    new.generation = generation;
    new.table = Some(table);
    let before = lock().replace(new);
    if let Some(before) = before
        && let Some(table) = before.table
    {
        log::info!(target: "libretro", "the libretro core that ran before is turned off");
        // SAFETY: libretro's end, for the core that ran: its library is still loaded, as the
        // session that holds it has not been dropped.
        unsafe {
            (table.unload_game)();
            (table.deinit)();
        }
    }
    Ok(generation)
}

/// Ends a core's turn, if it is still its turn.
fn end(generation: u64) -> bool {
    let mut state = lock();
    if state.as_ref().is_some_and(|s| s.generation == generation) {
        *state = None;
        true
    } else {
        false
    }
}

/// A string of the core's, or nothing.
///
/// # Safety
/// `p` is null or a string that lasts for the call.
unsafe fn owned(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: as the caller promises.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// The core's log. libretro's is `printf`'s, with arguments after the format, and Rust cannot
/// take a variadic call. On Linux for x86-64 and ARM64, the first arguments that are whole
/// numbers or pointers are where a function's next parameters are, so four of them are read;
/// elsewhere, only the format is shown. A number with a point is not read: it is `?`.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
unsafe extern "C" fn log(
    level: c_uint,
    format: *const c_char,
    a: usize,
    b: usize,
    c: usize,
    d: usize,
) {
    // SAFETY: the core's format, with its arguments where they are.
    let text = unsafe { printf(format, &[a, b, c, d]) };
    log_text(level, &text);
}

/// The core's log, where its arguments cannot be read: the format alone.
#[cfg(not(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
unsafe extern "C" fn log(level: c_uint, format: *const c_char) {
    // SAFETY: the core's string.
    log_text(level, &unsafe { owned(format) });
}

fn log_text(level: c_uint, text: &str) {
    let text = text.trim_end();
    match level {
        sys::LOG_ERROR => log::error!(target: "libretro", "{text}"),
        sys::LOG_WARN => log::warn!(target: "libretro", "{text}"),
        sys::LOG_INFO => log::info!(target: "libretro", "{text}"),
        _ => log::debug!(target: "libretro", "{text}"),
    }
}

/// `printf`'s text, for the conversions of whole numbers, characters, strings and pointers.
///
/// # Safety
/// `format` is a string, and each of its `%s` has a string or null in `args`, in its place.
#[cfg_attr(
    not(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))),
    allow(dead_code)
)]
unsafe fn printf(format: *const c_char, args: &[usize]) -> String {
    // SAFETY: as the caller promises.
    let format = unsafe { owned(format) };
    let mut args = args.iter().copied();
    let mut out = String::with_capacity(format.len());
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut long = false;
        let conversion = loop {
            match chars.next() {
                Some(flag @ ('-' | '+' | ' ' | '#' | '0'..='9' | '.' | 'h')) => {
                    let _ = flag;
                }
                Some('l' | 'z' | 'j' | 't' | 'q' | 'L') => long = true,
                other => break other,
            }
        };
        let mut next = || args.next();
        match conversion {
            Some('%') => out.push('%'),
            Some('d' | 'i') => match next() {
                Some(n) if long => out += &(n as i64).to_string(),
                Some(n) => out += &(n as u32 as i32).to_string(),
                None => out.push('?'),
            },
            Some('u') => match next() {
                Some(n) if long => out += &(n as u64).to_string(),
                Some(n) => out += &(n as u32).to_string(),
                None => out.push('?'),
            },
            Some(x @ ('x' | 'X' | 'p')) => match next() {
                Some(n) => {
                    let n = if long || x == 'p' { n as u64 } else { u64::from(n as u32) };
                    let text = if x == 'X' { format!("{n:X}") } else { format!("{n:x}") };
                    out += if x == 'p' { "0x" } else { "" };
                    out += &text;
                }
                None => out.push('?'),
            },
            Some('c') => out.push(next().map_or('?', |n| char::from(n as u8))),
            Some('s') => {
                // SAFETY: as the caller promises, a string or null.
                let text = |p: usize| unsafe { owned(p as *const c_char) };
                out += &next().map_or("?".into(), text);
            }
            Some('f' | 'F' | 'e' | 'E' | 'g' | 'G' | 'a' | 'A') => out.push('?'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

unsafe extern "C" fn rumble(port: c_uint, effect: c_uint, strength: u16) -> bool {
    state(|state| {
        let motor = usize::from(effect == sys::RUMBLE_WEAK);
        if let Some(motors) = state.motors.get_mut(port as usize) {
            motors[motor] = strength;
        }
    })
    .is_some()
}

/// The options that the core describes, in any of libretro's forms.
///
/// # Safety
/// `data` is what libretro.h says that `command` takes.
unsafe fn options_of(command: c_uint, data: *const c_void) -> Option<Vec<CoreOption>> {
    // SAFETY: each form is read as libretro.h describes it, up to its end.
    unsafe {
        let text = |p| owned(p);
        let values = |values: &[sys::CoreOptionValue]| {
            values
                .iter()
                .take_while(|v| !v.value.is_null())
                .map(|v| {
                    let value = text(v.value);
                    let label = if v.label.is_null() { value.clone() } else { text(v.label) };
                    (value, label)
                })
                .collect::<Vec<_>>()
        };
        let default = |values: &[(String, String)], default: *const c_char| {
            let default = text(default);
            values.iter().position(|(v, _)| *v == default).unwrap_or(0)
        };
        let v1 = |mut p: *const CoreOptionDefinition| {
            let mut all = Vec::new();
            while !p.is_null() && !(*p).key.is_null() {
                let d = &*p;
                let values = values(&d.values);
                all.push(CoreOption {
                    key: text(d.key),
                    label: text(d.desc),
                    default: default(&values, d.default_value),
                    values,
                });
                p = p.add(1);
            }
            all
        };
        let v2 = |options: *const CoreOptionsV2| {
            let mut all = Vec::new();
            let mut p: *const CoreOptionV2Definition =
                options.as_ref().map_or(std::ptr::null(), |o| o.definitions);
            while !p.is_null() && !(*p).key.is_null() {
                let d = &*p;
                let values = values(&d.values);
                all.push(CoreOption {
                    key: text(d.key),
                    label: text(d.desc),
                    default: default(&values, d.default_value),
                    values,
                });
                p = p.add(1);
            }
            all
        };
        Some(match command {
            sys::ENVIRONMENT_SET_VARIABLES => {
                let mut all = Vec::new();
                let mut p = data.cast::<Variable>();
                while !p.is_null() && !(*p).key.is_null() {
                    // "Label; first|second", and the first is the default.
                    let description = text((*p).value);
                    let (label, values) =
                        description.split_once("; ").unwrap_or((&description, ""));
                    let values = values.split('|').map(|v| (v.to_owned(), v.to_owned())).collect();
                    all.push(CoreOption {
                        key: text((*p).key),
                        label: label.into(),
                        values,
                        default: 0,
                    });
                    p = p.add(1);
                }
                all
            }
            sys::ENVIRONMENT_SET_CORE_OPTIONS => v1(data.cast()),
            sys::ENVIRONMENT_SET_CORE_OPTIONS_INTL => {
                v1(data.cast::<CoreOptionsIntl>().as_ref()?.us)
            }
            sys::ENVIRONMENT_SET_CORE_OPTIONS_V2 => v2(data.cast()),
            sys::ENVIRONMENT_SET_CORE_OPTIONS_V2_INTL => {
                v2(data.cast::<CoreOptionsV2Intl>().as_ref()?.us)
            }
            _ => return None,
        })
    }
}

/// What the core asks of the front end, and tells it.
unsafe extern "C" fn environment(command: c_uint, data: *mut c_void) -> bool {
    let command_number = command & !sys::ENVIRONMENT_EXPERIMENTAL;
    // SAFETY: `data` is what libretro.h says that each command takes.
    let options = unsafe { options_of(command, data) };
    let mut guard = lock();
    let Some(state) = guard.as_mut() else { return false };
    if let Some(options) = options {
        state.describe(options);
        return true;
    }
    // SAFETY: as above, for each command.
    unsafe {
        match command {
            sys::ENVIRONMENT_GET_CAN_DUPE => *data.cast::<bool>() = true,
            sys::ENVIRONMENT_GET_SYSTEM_DIRECTORY | sys::ENVIRONMENT_GET_CORE_ASSETS_DIRECTORY => {
                *data.cast::<*const c_char>() = state.system.as_ptr();
            }
            sys::ENVIRONMENT_GET_SAVE_DIRECTORY => {
                *data.cast::<*const c_char>() = state.save.as_ptr()
            }
            sys::ENVIRONMENT_GET_LIBRETRO_PATH => {
                *data.cast::<*const c_char>() = state.path.as_ptr()
            }
            sys::ENVIRONMENT_SET_PIXEL_FORMAT => {
                let format = *data.cast::<c_uint>();
                if format > sys::PIXEL_FORMAT_RGB565 {
                    return false;
                }
                state.format = format;
            }
            sys::ENVIRONMENT_GET_VARIABLE => {
                let variable = &mut *data.cast::<Variable>();
                let key = owned(variable.key);
                let at = state.options.iter().position(|option| option.key == key);
                let Some(at) = at else {
                    variable.value = std::ptr::null();
                    return false;
                };
                variable.value = state.texts[at][state.now[at]].as_ptr();
            }
            sys::ENVIRONMENT_SET_VARIABLE => {
                if data.is_null() {
                    return true;
                }
                let variable = &*data.cast::<Variable>();
                let (key, value) = (owned(variable.key), owned(variable.value));
                let at = state.options.iter().position(|option| option.key == key);
                let Some(at) = at else { return false };
                let Some(value) = state.options[at].values.iter().position(|(v, _)| *v == value)
                else {
                    return false;
                };
                state.now[at] = value;
                state.updated = true;
            }
            sys::ENVIRONMENT_GET_VARIABLE_UPDATE => {
                *data.cast::<bool>() = std::mem::take(&mut state.updated);
            }
            sys::ENVIRONMENT_GET_CORE_OPTIONS_VERSION => *data.cast::<c_uint>() = 2,
            sys::ENVIRONMENT_GET_LOG_INTERFACE => {
                // SAFETY: the core calls it as printf, with the format and maybe more. A function
                // with fixed parameters reads its first ones where a variadic call puts them on
                // the platforms that `log` reads more of, and the format alone elsewhere.
                let callback: LogPrintf = std::mem::transmute(log as *const ());
                (*data.cast::<LogCallback>()).log = Some(callback);
            }
            sys::ENVIRONMENT_GET_RUMBLE_INTERFACE => {
                state.rumble_asked = true;
                (*data.cast::<RumbleInterface>()).set_rumble_state = Some(rumble);
            }
            sys::ENVIRONMENT_SET_SYSTEM_AV_INFO => state.av = *data.cast::<SystemAvInfo>(),
            sys::ENVIRONMENT_SET_GEOMETRY => state.av.geometry = *data.cast(),
            sys::ENVIRONMENT_SET_HW_RENDER => {
                state.gpu_asked = true;
                return false;
            }
            sys::ENVIRONMENT_GET_INPUT_BITMASKS => {}
            sys::ENVIRONMENT_GET_INPUT_MAX_USERS => *data.cast::<c_uint>() = PLAYERS as c_uint,
            sys::ENVIRONMENT_GET_LANGUAGE => *data.cast::<c_uint>() = 0,
            sys::ENVIRONMENT_GET_AUDIO_VIDEO_ENABLE => *data.cast::<c_uint>() = 3,
            sys::ENVIRONMENT_GET_FASTFORWARDING => *data.cast::<bool>() = false,
            sys::ENVIRONMENT_SHUTDOWN => state.shutdown = true,
            sys::ENVIRONMENT_SET_MESSAGE => {
                let message = &*data.cast::<sys::Message>();
                log::info!(target: "libretro", "{}", owned(message.msg));
            }
            // Told, and nothing more is needed of the host.
            sys::ENVIRONMENT_SET_INPUT_DESCRIPTORS
            | sys::ENVIRONMENT_SET_CONTROLLER_INFO
            | sys::ENVIRONMENT_SET_SERIALIZATION_QUIRKS
            | sys::ENVIRONMENT_SET_PERFORMANCE_LEVEL
            | sys::ENVIRONMENT_SET_SUPPORT_NO_GAME
            | sys::ENVIRONMENT_SET_CORE_OPTIONS_DISPLAY
            | sys::ENVIRONMENT_SET_CORE_OPTIONS_UPDATE_DISPLAY_CALLBACK => {}
            _ => {
                log::debug!(target: "libretro", "the core asked for {command_number}, which is not given");
                return false;
            }
        }
    }
    true
}

/// A picture of the core's, in its format, made RGBA once.
unsafe extern "C" fn video(data: *const c_void, width: c_uint, height: c_uint, pitch: usize) {
    // Null is the same as before, and -1 is a picture on the GPU, which the host never gives.
    if data.is_null() || data as usize == usize::MAX {
        return;
    }
    let mut guard = lock();
    let Some(state) = guard.as_mut() else { return };
    let (w, h) = (width as usize, height as usize);
    state.picture.resize(w * h * 4, 0);
    let format = state.format;
    for (y, out) in state.picture.chunks_exact_mut(w * 4).enumerate().take(h) {
        // SAFETY: the core gives `height` rows of `pitch` bytes, for the call.
        let row = unsafe { data.cast::<u8>().add(y * pitch) };
        for (x, out) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            // SAFETY: within the row, which has a word or a half word for each dot.
            *out = unsafe {
                match format {
                    sys::PIXEL_FORMAT_XRGB8888 => {
                        let p = row.cast::<u32>().add(x).read_unaligned();
                        [(p >> 16) as u8, (p >> 8) as u8, p as u8, 255]
                    }
                    sys::PIXEL_FORMAT_RGB565 => {
                        let p = row.cast::<u16>().add(x).read_unaligned();
                        let (r, g, b) = ((p >> 11) & 31, (p >> 5) & 63, p & 31);
                        [
                            (r << 3 | r >> 2) as u8,
                            (g << 2 | g >> 4) as u8,
                            (b << 3 | b >> 2) as u8,
                            255,
                        ]
                    }
                    _ => {
                        let p = row.cast::<u16>().add(x).read_unaligned();
                        let (r, g, b) = ((p >> 10) & 31, (p >> 5) & 31, p & 31);
                        [
                            (r << 3 | r >> 2) as u8,
                            (g << 3 | g >> 2) as u8,
                            (b << 3 | b >> 2) as u8,
                            255,
                        ]
                    }
                }
            };
        }
    }
    state.size = (width, height);
    state.new_picture = true;
}

unsafe extern "C" fn audio_sample(left: i16, right: i16) {
    state(|state| state.sound.extend([left, right]));
}

unsafe extern "C" fn audio_batch(data: *const i16, frames: usize) -> usize {
    if data.is_null() {
        return 0;
    }
    // SAFETY: the core gives this many frames of two samples, for the call.
    let sound = unsafe { std::slice::from_raw_parts(data, frames * 2) };
    state(|state| state.sound.extend_from_slice(sound));
    frames
}

unsafe extern "C" fn input_poll() {}

unsafe extern "C" fn input_state(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16 {
    let Some(input) = state(|state| state.input.get(port as usize).copied()).flatten() else {
        return 0;
    };
    match (device & sys::DEVICE_MASK, index, id) {
        (sys::DEVICE_JOYPAD, _, sys::JOYPAD_MASK) => input.buttons as u16 as i16,
        (sys::DEVICE_JOYPAD, _, 0..16) => i16::from(input.buttons >> id & 1 != 0),
        (
            sys::DEVICE_ANALOG,
            sys::ANALOG_LEFT | sys::ANALOG_RIGHT,
            sys::ANALOG_X | sys::ANALOG_Y,
        ) => {
            let axis = input.axes[(2 * index + id) as usize];
            // libretro's down is above zero.
            if id == sys::ANALOG_Y { axis.saturating_neg() } else { axis }
        }
        (sys::DEVICE_ANALOG, sys::ANALOG_BUTTON, 0..16) if input.buttons >> id & 1 != 0 => i16::MAX,
        _ => 0,
    }
}

/// A libretro core with a game: a console, to forge-app.
struct Session {
    library: Library,
    generation: u64,
    name: String,
    /// The game, as the core was given it, which lasts as long as it may be read.
    _game: Vec<u8>,
    /// What the game's id is made from.
    data: Vec<u8>,
    sound: Vec<i16>,
    av: SystemAvInfo,
    /// The keys of the core's options, in the order of the emulator's settings.
    options: Vec<CoreOption>,
    rumbles: bool,
    shown: bool,
}

impl Session {
    fn open(found: &Found, made: &Made, path: &Path, start: &Start) -> Result<Self, String> {
        let name = found.name();
        let library = Library::open(found)?;
        let table = library.table;
        let chosen = made
            .options
            .iter()
            .zip(start.settings())
            .filter_map(|(option, &value)| {
                option_value(option, value)
                    .map(|at| (option.key.clone(), option.values[at].0.clone()))
            })
            .collect();
        let mut new = State::new(found, chosen);
        let folder = |name: &str| {
            start
                .folder(name)
                .map(|path| CString::new(path.to_string_lossy().as_bytes()).unwrap_or_default())
        };
        new.system = folder("system")?;
        new.save = folder("saves")?;
        let game_path = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| format!("{} cannot be given to a libretro core", path.display()))?;
        // A core that reads the game from memory gets it out of a ZIP first. One that opens the
        // file itself gets it as it is: a ZIP only when it says that it reads them, as nothing is
        // unpacked to disk for it.
        let zip = path.extension().is_some_and(|end| end.eq_ignore_ascii_case("zip"));
        if made.need_path && zip && !made.emulator.files.contains(&"zip") {
            return Err(format!(
                "{name} opens a game's file itself, and does not read ZIPs: give it the game unpacked"
            ));
        }
        let game = if made.need_path {
            Vec::new()
        } else {
            forge_app::files::read_game(path, made.emulator.files)?
        };
        let data = if game.is_empty() { id_data(path)? } else { game.clone() };
        let generation = begin(table, new)?;
        let failed = |why: String| {
            end(generation);
            Err(why)
        };
        // SAFETY: libretro's order, with the host's functions, which take what libretro.h says.
        let loaded = unsafe {
            (table.set_environment)(Some(environment));
            (table.set_video_refresh)(Some(video));
            (table.set_audio_sample)(Some(audio_sample));
            (table.set_audio_sample_batch)(Some(audio_batch));
            (table.set_input_poll)(Some(input_poll));
            (table.set_input_state)(Some(input_state));
            (table.init)();
            let info = GameInfo {
                path: game_path.as_ptr(),
                data: if game.is_empty() { std::ptr::null() } else { game.as_ptr().cast() },
                size: game.len(),
                meta: std::ptr::null(),
            };
            (table.load_game)(&info)
        };
        let (gpu, rumbles) = state(|s| (s.gpu_asked, s.rumble_asked)).unwrap_or_default();
        if !loaded {
            // SAFETY: libretro's end, after init.
            unsafe { (table.deinit)() };
            let mut why = format!("{name} could not start {}", path.display());
            if gpu {
                why += ": it draws with the GPU (OpenGL or Vulkan), which the host does not give a libretro core";
            } else if found.info.needs_maker_files() {
                why += ". Its .info names files of the console's maker, which are not part of emuforge";
            }
            return failed(why);
        }
        let mut av = SystemAvInfo::default();
        // SAFETY: libretro's order: after the game is loaded.
        unsafe { (table.get_system_av_info)(&mut av) };
        state(|s| s.av = av);
        let session = Self {
            library,
            generation,
            name,
            _game: game,
            data,
            sound: Vec::new(),
            av,
            options: made.options.clone(),
            rumbles,
            shown: false,
        };
        // The game's save from before is put in its memory.
        if let Some(memory) = session.save_ram()
            && let Some(kept) = start.battery(&session.data)?
        {
            if kept.len() != memory.len() {
                let why =
                    format!("it has {} bytes, and the game's has {}", kept.len(), memory.len());
                return Err(start.wrong_save(&why));
            }
            memory.copy_from_slice(&kept);
        }
        Ok(session)
    }

    fn turn(&self) -> bool {
        lock().as_ref().is_some_and(|s| s.generation == self.generation)
    }

    /// The game's save in the core's memory. It is the core's, and only read or written
    /// between calls into it.
    #[allow(clippy::mut_from_ref, reason = "the memory is the core's, not the session's")]
    fn save_ram(&self) -> Option<&mut [u8]> {
        let table = self.library.table;
        // SAFETY: the core's memory of this size, while its game is loaded.
        unsafe {
            let size = (table.get_memory_size)(sys::MEMORY_SAVE_RAM);
            let data = (table.get_memory_data)(sys::MEMORY_SAVE_RAM).cast::<u8>();
            (size > 0 && !data.is_null()).then(|| std::slice::from_raw_parts_mut(data, size))
        }
    }
}

/// What a game that the core opens by its path is known by: the file, or its start and its
/// size when it is large.
fn id_data(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    const MOST: u64 = 16 << 20;
    let wrong = |e: std::io::Error| format!("cannot read {}: {e}", path.display());
    let file = std::fs::File::open(path).map_err(wrong)?;
    let size = file.metadata().map_err(wrong)?.len();
    let mut data = Vec::new();
    file.take(MOST.min(1 << 20).max(if size <= MOST { size } else { 0 }))
        .read_to_end(&mut data)
        .map_err(wrong)?;
    if size > MOST {
        data.extend_from_slice(&size.to_le_bytes());
    }
    Ok(data)
}

impl Console for Session {
    fn data(&self) -> Vec<u8> {
        self.data.clone()
    }

    fn about(&self) -> (&'static str, String) {
        ("Core", format!("{} (libretro)", self.name))
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        if !self.turn() {
            return Err("another libretro core runs now".into());
        }
        state(|s| {
            s.input = *input;
            s.sound.clear();
        });
        // SAFETY: a game is loaded.
        unsafe { (self.library.table.run)() };
        let ended = state(|s| {
            std::mem::swap(&mut self.sound, &mut s.sound);
            self.av = s.av;
            s.shutdown
        });
        if ended == Some(true) {
            return Err(format!("{} ended the game", self.name));
        }
        Ok(())
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        let mut guard = lock();
        let Some(state) = guard.as_mut().filter(|s| s.generation == self.generation) else {
            return Ok(());
        };
        if std::mem::take(&mut state.new_picture) {
            let (width, height) = state.size;
            screen.pixels(width, height).copy_from_slice(&state.picture);
            self.shown = true;
        } else if !self.shown {
            // Before the first frame: black, of the size that the core says.
            let geometry = self.av.geometry;
            let (width, height) = (geometry.base_width.max(1), geometry.base_height.max(1));
            screen.pixels(width, height).fill(0);
            self.shown = true;
        }
        Ok(())
    }

    fn square(&self) -> f64 {
        let geometry = self.av.geometry;
        if geometry.aspect_ratio > 0.0 {
            f64::from(geometry.aspect_ratio)
        } else {
            f64::from(geometry.base_width.max(1)) / f64::from(geometry.base_height.max(1))
        }
    }

    fn sound(&self) -> &[i16] {
        &self.sound
    }

    fn sound_rate(&self) -> f64 {
        self.av.timing.sample_rate
    }

    fn frame_rate(&self) -> f64 {
        self.av.timing.fps
    }

    fn axes(&self) -> &'static [Axis] {
        &AXES_OF_PAD
    }

    fn set(&mut self, setting: usize, value: i32) {
        let Some(option) = self.options.get(setting) else { return };
        let Some(at) = option_value(option, value) else { return };
        state(|s| {
            if let Some(place) = s.options.iter().position(|o| o.key == option.key) {
                s.now[place] = at;
                s.updated = true;
            }
        });
    }

    fn save(&mut self) -> Result<Vec<u8>, String> {
        let table = self.library.table;
        // SAFETY: a game is loaded; the buffer has the size that the core asked for.
        unsafe {
            let size = (table.serialize_size)();
            if size == 0 {
                return Err(format!("{} does not save states", self.name));
            }
            let mut state = vec![0; size];
            if !(table.serialize)(state.as_mut_ptr().cast(), size) {
                return Err(format!("{} could not save the state", self.name));
            }
            Ok(state)
        }
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        // SAFETY: a game is loaded; the state lasts for the call.
        if unsafe { (self.library.table.unserialize)(state.as_ptr().cast(), state.len()) } {
            Ok(())
        } else {
            Err(format!("{} could not load the state", self.name))
        }
    }

    fn battery(&self) -> Option<&[u8]> {
        self.save_ram().map(|memory| &*memory)
    }

    fn reset(&mut self) -> bool {
        // SAFETY: a game is loaded.
        unsafe { (self.library.table.reset)() };
        true
    }

    fn plug(&mut self, player: usize, plugged: bool) {
        let device = if plugged { sys::DEVICE_JOYPAD } else { sys::DEVICE_NONE };
        // SAFETY: a game is loaded, and the port is one of the four.
        unsafe { (self.library.table.set_controller_port_device)(player as c_uint, device) };
    }

    fn rumbles(&self) -> bool {
        self.rumbles
    }

    fn motors(&self, player: usize) -> [f32; 2] {
        let motors = state(|s| s.motors.get(player).copied()).flatten().unwrap_or_default();
        motors.map(|m| f32::from(m) / 65535.0)
    }

    fn turn_off(&mut self) {
        if end(self.generation) {
            // SAFETY: libretro's end, while its library is loaded.
            unsafe {
                (self.library.table.unload_game)();
                (self.library.table.deinit)();
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.turn_off();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_s_format_is_filled_in() {
        let name = c"core";
        let args = [name.as_ptr() as usize, (-3i32) as u32 as usize, 255, 0];
        // SAFETY: the format's string is in its place.
        let text = unsafe { printf(c"%s: %d, %02x%% %lu %f %c".as_ptr(), &args) };
        assert_eq!(text, "core: -3, ff% 0 ? ?");
    }
}
