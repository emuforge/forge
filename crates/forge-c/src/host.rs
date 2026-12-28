//! **Dynamic host for `forge-c` cores:** discovers, probes, and loads `emuforge_*` shared
//! libraries at runtime and wraps each as a standard [`forge_app::standalone::Core`] with zero
//! frame-loop copies.
//!
//! - CPU cores write pixels once directly into the host's mapped GPU buffer via `emuforge_present`.
//! - GPU cores (Vulkan) share external memory FDs and semaphores directly via `emuforge_present`.
//! - Stepped audio is lent directly as `&[i16]` with zero copy; live (`Pace::Own`) audio pushes
//!   directly into the host's [`SoundFeed`].
//! - Integrator assets (`controller_svg`, `controller_layout`, `icon_png`) and game identification
//!   (`identify`) are available without opening a game.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use forge_app::files::BridgedPath;
use forge_app::screen::{Screen, SharedPicture};
use forge_app::standalone::{
    Axis, Button, Console, Core, Emulator, Files, Input, LoadPaths, Memory, Opens, PLAYERS, Pace,
    Pointer, Setting, SoundFeed, Start, Values, Waker,
};
use forge_disc::opened::{self, ReadAt};
use serde_json::{Map, Value, json};

use crate::Identity;
#[cfg(target_os = "android")]
use crate::ffi::HardwarePictureC;
#[cfg(target_os = "macos")]
use crate::ffi::IosurfacePictureC;
#[cfg(unix)]
use crate::ffi::{DmabufPictureC, SharedBufferC};
use crate::ffi::{
    FilesC, INTERFACE, Input as CInput, Options, READS_FILES, ScreenHostC, Session, SharedPictureC,
    SoundHostC,
};

/// Function table resolved from a dynamic `emuforge_*` library (or an in-process core).
#[derive(Clone, Copy)]
#[allow(missing_docs, reason = "each field matches its C function in emuforge.h")]
pub struct Table {
    pub interface: unsafe extern "C" fn() -> u32,
    pub hello: unsafe extern "C" fn() -> *const c_char,
    pub controller_svg: Option<unsafe extern "C" fn() -> *const c_char>,
    pub controller_layout: Option<unsafe extern "C" fn() -> *const c_char>,
    pub icon_png: Option<unsafe extern "C" fn(*mut usize) -> *const u8>,
    pub identify: Option<unsafe extern "C" fn(*const c_char) -> *mut c_char>,
    pub identify_through: Option<unsafe extern "C" fn(*const c_char, *const FilesC) -> *mut c_char>,
    pub open: unsafe extern "C" fn(*const Options, *mut *mut c_char) -> *mut Session,
    pub close: unsafe extern "C" fn(*mut Session),
    pub pace: Option<unsafe extern "C" fn(*mut Session) -> u32>,
    pub set_running: Option<unsafe extern "C" fn(*mut Session, c_int)>,
    pub session_info: Option<unsafe extern "C" fn(*mut Session) -> *mut c_char>,
    pub step: unsafe extern "C" fn(*mut Session, *const CInput, usize) -> c_int,
    pub set_pointer: Option<unsafe extern "C" fn(*mut Session, i32, i32, c_int, c_int, c_int)>,
    pub set_keys: Option<unsafe extern "C" fn(*mut Session, u64, u64)>,
    pub present: Option<unsafe extern "C" fn(*mut Session, *const ScreenHostC) -> c_int>,
    pub picture: unsafe extern "C" fn(*mut Session, *mut u32, *mut u32) -> *const u8,
    pub sound: unsafe extern "C" fn(*mut Session, *mut usize, *mut f64) -> *const i16,
    pub set_sound_host: Option<unsafe extern "C" fn(*mut Session, *const SoundHostC)>,
    pub frame_rate: unsafe extern "C" fn(*mut Session) -> f64,
    pub square: Option<unsafe extern "C" fn(*mut Session) -> f64>,
    pub preferred_shape: Option<unsafe extern "C" fn(*mut Session) -> f64>,
    pub controller: Option<unsafe extern "C" fn(*mut Session, *mut c_char, usize) -> usize>,
    pub plug: unsafe extern "C" fn(*mut Session, u32),
    pub set_rumble_enabled: Option<unsafe extern "C" fn(*mut Session, c_int)>,
    pub motors: Option<unsafe extern "C" fn(*mut Session, u32, *mut f32, *mut f32)>,
    pub set_setting: Option<unsafe extern "C" fn(*mut Session, u32, i32)>,
    pub shows_setting: Option<unsafe extern "C" fn(*mut Session, u32) -> c_int>,
    pub reset_button: Option<unsafe extern "C" fn(*mut Session) -> c_int>,
    pub save: unsafe extern "C" fn(*mut Session, *mut usize) -> *mut u8,
    pub load: unsafe extern "C" fn(*mut Session, *const u8, usize) -> c_int,
    pub save_into: Option<
        unsafe extern "C" fn(*mut Session, *const c_char, *mut usize, *mut *mut c_char) -> *mut u8,
    >,
    pub load_from:
        Option<unsafe extern "C" fn(*mut Session, *const u8, usize, *const c_char) -> c_int>,
    pub save_data: Option<unsafe extern "C" fn(*mut Session, *mut usize) -> *const u8>,
    pub load_save_data: Option<unsafe extern "C" fn(*mut Session, *const u8, usize) -> c_int>,
    pub card_data: Option<unsafe extern "C" fn(*mut Session, u32, *mut usize) -> *const u8>,
    pub call: unsafe extern "C" fn(*mut Session, *const c_char) -> *mut c_char,
    pub next_event: unsafe extern "C" fn(*mut Session) -> *mut c_char,
    pub free: unsafe extern "C" fn(*mut c_char),
    pub free_bytes: unsafe extern "C" fn(*mut u8, usize),
}

/// Builds a [`Table`] from the `emuforge_*` functions exported in the current crate, for tests.
#[macro_export]
macro_rules! table {
    () => {
        $crate::host::Table {
            interface: emuforge_interface,
            hello: emuforge_hello,
            controller_svg: Some(emuforge_controller_svg),
            controller_layout: Some(emuforge_controller_layout),
            icon_png: Some(emuforge_icon_png),
            identify: Some(emuforge_identify),
            identify_through: Some(emuforge_identify_through),
            open: emuforge_open,
            close: emuforge_close,
            pace: Some(emuforge_pace),
            set_running: Some(emuforge_set_running),
            session_info: Some(emuforge_session_info),
            step: emuforge_step,
            set_pointer: Some(emuforge_set_pointer),
            set_keys: Some(emuforge_set_keys),
            present: Some(emuforge_present),
            picture: emuforge_picture,
            sound: emuforge_sound,
            set_sound_host: Some(emuforge_set_sound_host),
            frame_rate: emuforge_frame_rate,
            square: Some(emuforge_square),
            preferred_shape: Some(emuforge_preferred_shape),
            controller: Some(emuforge_controller),
            plug: emuforge_plug,
            set_rumble_enabled: Some(emuforge_set_rumble_enabled),
            motors: Some(emuforge_motors),
            set_setting: Some(emuforge_set_setting),
            shows_setting: Some(emuforge_shows_setting),
            reset_button: Some(emuforge_reset_button),
            save: emuforge_save,
            load: emuforge_load,
            save_into: Some(emuforge_save_into),
            load_from: Some(emuforge_load_from),
            save_data: Some(emuforge_save_data),
            load_save_data: Some(emuforge_load_save_data),
            card_data: Some(emuforge_card_data),
            call: emuforge_call,
            next_event: emuforge_next_event,
            free: emuforge_free,
            free_bytes: emuforge_free_bytes,
        }
    };
}

/// Loaded library handle kept alive while any [`DynamicConsole`] or [`Found`] uses its symbols.
struct LoadedLib {
    _lib: Option<libloading::Library>,
    table: Table,
}

// SAFETY: loaded C function pointers and OS library handles are immutable and safe to share.
unsafe impl Send for LoadedLib {}
// SAFETY: loaded C function pointers and OS library handles are immutable and safe to share.
unsafe impl Sync for LoadedLib {}

impl LoadedLib {
    /// Whether the core reads its game through the host's files.
    fn reads_files(&self) -> bool {
        // SAFETY: `emuforge_interface` takes no arguments and returns the ABI version u32.
        let version = unsafe { (self.table.interface)() };
        version & 0xffff >= READS_FILES
    }

    fn open(path: &Path) -> Result<Self, String> {
        let wrong = |e: &dyn std::fmt::Display| format!("cannot load {}: {e}", path.display());
        // SAFETY: loading a dynamic core library from the cores directory runs its loader init.
        let lib = unsafe { libloading::Library::new(path) }.map_err(|e| wrong(&e))?;
        macro_rules! req {
            ($name:literal) => {
                // SAFETY: `emuforge.h` defines this symbol's exact C ABI signature.
                *unsafe { lib.get(concat!($name, "\0").as_bytes()) }.map_err(|e| wrong(&e))?
            };
        }
        macro_rules! opt {
            ($name:literal) => {
                // SAFETY: optional v0.2 symbol matching `emuforge.h` signature.
                unsafe { lib.get(concat!($name, "\0").as_bytes()) }.ok().map(|s| *s)
            };
        }
        let table = Table {
            interface: req!("emuforge_interface"),
            hello: req!("emuforge_hello"),
            controller_svg: opt!("emuforge_controller_svg"),
            controller_layout: opt!("emuforge_controller_layout"),
            icon_png: opt!("emuforge_icon_png"),
            identify: opt!("emuforge_identify"),
            identify_through: opt!("emuforge_identify_through"),
            open: req!("emuforge_open"),
            close: req!("emuforge_close"),
            pace: opt!("emuforge_pace"),
            set_running: opt!("emuforge_set_running"),
            session_info: opt!("emuforge_session_info"),
            step: req!("emuforge_step"),
            set_pointer: opt!("emuforge_set_pointer"),
            set_keys: opt!("emuforge_set_keys"),
            present: opt!("emuforge_present"),
            picture: req!("emuforge_picture"),
            sound: req!("emuforge_sound"),
            set_sound_host: opt!("emuforge_set_sound_host"),
            frame_rate: req!("emuforge_frame_rate"),
            square: opt!("emuforge_square"),
            preferred_shape: opt!("emuforge_preferred_shape"),
            controller: opt!("emuforge_controller"),
            plug: req!("emuforge_plug"),
            set_rumble_enabled: opt!("emuforge_set_rumble_enabled"),
            motors: opt!("emuforge_motors"),
            set_setting: opt!("emuforge_set_setting"),
            shows_setting: opt!("emuforge_shows_setting"),
            reset_button: opt!("emuforge_reset_button"),
            save: req!("emuforge_save"),
            load: req!("emuforge_load"),
            save_into: opt!("emuforge_save_into"),
            load_from: opt!("emuforge_load_from"),
            save_data: opt!("emuforge_save_data"),
            load_save_data: opt!("emuforge_load_save_data"),
            card_data: opt!("emuforge_card_data"),
            call: req!("emuforge_call"),
            next_event: req!("emuforge_next_event"),
            free: req!("emuforge_free"),
            free_bytes: req!("emuforge_free_bytes"),
        };
        Ok(Self { _lib: Some(lib), table })
    }
}

/// A discovered `emuforge` core library ready to identify games, supply controller art, or run
/// games via [`Found::core`].
#[derive(Clone)]
pub struct Found {
    /// Path to the shared library on disk (empty for an in-process test [`Table`]).
    pub library: PathBuf,
    /// Core id (e.g. `"nesemu"`).
    pub name: String,
    /// Core version string.
    pub version: String,
    /// Build commit hash or tag, if embedded.
    pub commit: Option<String>,
    /// Canonical system folder id (e.g. `"nes"`, `"xbox"`), if provided.
    pub system_id: Option<String>,
    /// Human-readable console name, if provided.
    pub system_name: Option<String>,
    /// SPDX license string, if provided.
    pub license: Option<String>,
    /// Repository slug (e.g. `"emuforge/nesemu"`), if provided.
    pub repository: Option<String>,
    /// Supported game file extensions (without leading dot).
    pub files: Vec<String>,
    /// Whether the console has its own screen (handheld) vs television.
    pub own_screen: bool,
    /// How games are opened (`"files"`, `"discs"`, `"paths"`).
    pub opens: String,
    /// Embedded brand-free controller diagram SVG, if provided by the core.
    pub controller_svg: Option<String>,
    /// Embedded controller layout TOML, if provided by the core.
    pub controller_layout: Option<String>,
    /// Embedded emulator icon PNG bytes, if provided by the core.
    pub icon_png: Option<Vec<u8>>,
    /// Raw JSON returned by `emuforge_hello()`.
    pub hello: Value,
    loaded: Arc<LoadedLib>,
    /// Cached [`Core`] built on first [`Found::core`] call so repeated calls never re-leak.
    core_cache: Arc<std::sync::OnceLock<Core>>,
}

impl std::fmt::Debug for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Found")
            .field("library", &self.library)
            .field("name", &self.name)
            .field("version", &self.version)
            .field("commit", &self.commit)
            .field("system_id", &self.system_id)
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

impl Found {
    /// Whether it plays a disc that is read through a source
    /// ([`forge_disc::opened::provide_sources`]), such as from a server. One that does not needs
    /// the file.
    #[must_use]
    pub fn reads_sources(&self) -> bool {
        self.loaded.reads_files()
    }

    /// Probes a shared library file to check whether it exports a compatible `emuforge_*` core.
    ///
    /// # Errors
    /// The library cannot be opened, does not export `emuforge_*`, has an incompatible major
    /// interface version, or returns invalid `hello` JSON.
    pub fn probe(path: &Path) -> Result<Self, String> {
        let loaded = Arc::new(LoadedLib::open(path)?);
        Self::from_loaded(path.to_path_buf(), loaded)
    }

    /// Wraps an in-process [`Table`] (from [`crate::table!`]) for unit/integration tests.
    ///
    /// # Errors
    /// Invalid interface version or `hello` JSON.
    pub fn from_table(table: Table) -> Result<Self, String> {
        let loaded = Arc::new(LoadedLib { _lib: None, table });
        Self::from_loaded(PathBuf::new(), loaded)
    }

    fn from_loaded(library: PathBuf, loaded: Arc<LoadedLib>) -> Result<Self, String> {
        let t = loaded.table;
        // SAFETY: `emuforge_interface` takes no arguments and returns the ABI version u32.
        let version_word = unsafe { (t.interface)() };
        if (version_word >> 16) != (INTERFACE >> 16) {
            return Err(format!(
                "incompatible emuforge C ABI major version {} (host expects {})",
                version_word >> 16,
                INTERFACE >> 16
            ));
        }
        // SAFETY: `emuforge_hello` returns a lent NUL-terminated UTF-8 JSON string.
        let hello_ptr = unsafe { (t.hello)() };
        if hello_ptr.is_null() {
            return Err("emuforge_hello() returned null".into());
        }
        // SAFETY: valid C string lent until library unload.
        let hello_str = unsafe { CStr::from_ptr(hello_ptr) }
            .to_str()
            .map_err(|e| format!("emuforge_hello() is not UTF-8: {e}"))?;
        let hello: Value = serde_json::from_str(hello_str)
            .map_err(|e| format!("emuforge_hello() is not JSON: {e}"))?;
        let emu = &hello["emulator"];
        let name = emu["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("emuforge_hello() missing emulator.name")?
            .to_owned();
        let version = emu["version"].as_str().unwrap_or("0.0.0").to_owned();
        let commit = emu["commit"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let system_id = emu["system_id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let system_name = emu["system_name"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let license = emu["license"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let repository = emu["repository"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let files: Vec<String> = emu["files"]
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let own_screen = emu["own_screen"].as_bool().unwrap_or(false);
        let opens = emu["opens"].as_str().unwrap_or("files").to_owned();

        let controller_svg = t.controller_svg.and_then(|f| {
            // SAFETY: lent UTF-8 C string or null.
            let p = unsafe { f() };
            if p.is_null() {
                return None;
            }
            // SAFETY: non-null lent C string valid until library unload.
            unsafe { CStr::from_ptr(p) }.to_str().ok().map(str::to_owned)
        });
        let controller_layout = t.controller_layout.and_then(|f| {
            // SAFETY: lent UTF-8 C string or null.
            let p = unsafe { f() };
            if p.is_null() {
                return None;
            }
            // SAFETY: non-null lent C string valid until library unload.
            unsafe { CStr::from_ptr(p) }.to_str().ok().map(str::to_owned)
        });
        let icon_png = t.icon_png.and_then(|f| {
            let mut sz = 0usize;
            // SAFETY: lent byte buffer of length `sz`, or null.
            let p = unsafe { f(&raw mut sz) };
            if p.is_null() || sz == 0 {
                return None;
            }
            // SAFETY: non-null lent slice of `sz` bytes valid until library unload.
            Some(unsafe { std::slice::from_raw_parts(p, sz) }.to_vec())
        });

        Ok(Self {
            library,
            name,
            version,
            commit,
            system_id,
            system_name,
            license,
            repository,
            files,
            own_screen,
            opens,
            controller_svg,
            controller_layout,
            icon_png,
            hello,
            loaded,
            core_cache: Arc::new(std::sync::OnceLock::new()),
        })
    }

    /// Scans `dir` (and one level of subdirectories) for compatible `emuforge_*` shared libraries.
    #[must_use]
    pub fn find(dir: &Path) -> Vec<Self> {
        let mut found = Vec::new();
        let ext = std::env::consts::DLL_EXTENSION;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return found;
        };
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
                candidates.push(p);
            } else if p.is_dir()
                && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("framework"))
            {
                if let Some(stem) = p.file_stem() {
                    let bin = p.join(stem);
                    if bin.is_file() {
                        candidates.push(bin);
                    }
                }
            } else if p.is_dir()
                && let Ok(sub) = std::fs::read_dir(&p)
            {
                for sub_entry in sub.flatten() {
                    let sp = sub_entry.path();
                    if sp.is_file() && sp.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
                        candidates.push(sp);
                    }
                }
            }
        }
        candidates.sort();
        for path in candidates {
            match Self::probe(&path) {
                Ok(core) => found.push(core),
                Err(why) => {
                    log::debug!(target: "core", "skipping {}: {why}", path.display());
                }
            }
        }
        found
    }

    /// Asks the core to identify `path`, returning its canonical emuforge id and header metadata.
    ///
    /// # Errors
    /// The core does not export `emuforge_identify` or could not identify the file, or the file is
    /// a picked disc's and the core is older than `emuforge_identify_through`.
    pub fn identify(&self, path: &Path) -> Result<Identity, String> {
        let table = &self.loaded.table;
        let nul = |_| "path contains NUL byte".to_owned();
        let raw = if BridgedPath::is_costly(path) {
            let func = table
                .identify_through
                .ok_or_else(|| format!("{} is too old to identify this game", self.name))?;
            let c_path = CString::new(path.to_string_lossy().as_bytes()).map_err(nul)?;
            let files = OpenFiles::default();
            let lent = files.table();
            // SAFETY: `c_path` and `files` are valid for the call, which closes what it opened.
            unsafe { func(c_path.as_ptr(), &raw const lent) }
        } else {
            let func = table
                .identify
                .ok_or_else(|| format!("{} does not export emuforge_identify", self.name))?;
            let bridged = BridgedPath::open(path, None)?;
            let c_path = CString::new(bridged.path().to_string_lossy().as_bytes()).map_err(nul)?;
            // SAFETY: `c_path` is a valid C string.
            unsafe { func(c_path.as_ptr()) }
        };
        if raw.is_null() {
            return Err("emuforge_identify returned null".into());
        }
        // SAFETY: `raw` is a valid C string returned by `emuforge_identify`.
        let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
        // SAFETY: freed exactly once via the core's `emuforge_free`.
        unsafe { (self.loaded.table.free)(raw) };
        let val: Value =
            serde_json::from_str(&text).map_err(|e| format!("bad identify JSON: {e}"))?;
        if let Some(ok) = val.get("ok") {
            serde_json::from_value(ok.clone()).map_err(|e| format!("bad identity: {e}"))
        } else {
            let msg = val["error"]["text"].as_str().unwrap_or("identify failed");
            Err(msg.to_owned())
        }
    }

    /// Builds (and caches) a [`forge_app::standalone::Core`] backed by this dynamically loaded
    /// core library. Repeated calls reuse the cached `Core` with zero additional allocations.
    ///
    /// # Errors
    /// The core's `hello` metadata could not be parsed into an [`Emulator`].
    pub fn core(&self) -> Result<Core, String> {
        let core = self.core_cache.get_or_init(|| {
            let name = leak_str(self.name.clone());
            let version = leak_str(self.version.clone());
            let commit = self.commit.clone().map(leak_str);
            let files: &'static [&'static str] = Box::leak(
                self.files
                    .iter()
                    .map(|s| leak_str(s.clone()))
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            );
            let buttons = parse_buttons(&self.hello);
            let settings = parse_settings(&self.hello);
            let emulator: &'static Emulator = Box::leak(Box::new(Emulator {
                name,
                version,
                commit,
                files,
                buttons,
                own_screen: self.own_screen,
                settings,
                help: "",
                load: |_, _| Err("dynamic forge-c cores open games by path".into()),
            }));
            let loader: &'static dyn LoadPaths =
                Box::leak(Box::new(DynamicLoader { loaded: Arc::clone(&self.loaded), settings }));
            Core { emulator, opens: Opens::Loaded(loader) }
        });
        Ok(*core)
    }
}

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn parse_buttons(hello: &Value) -> &'static [Button] {
    let items = hello["buttons_schema"].as_array().or_else(|| hello["buttons"].as_array());
    let Some(items) = items else {
        return &[];
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(name) = item["name"].as_str() else { continue };
        let pad = item["pad"].as_str().unwrap_or("none");
        out.push(Button { name: leak_str(name.to_owned()), pad: leak_str(pad.to_owned()) });
    }
    Box::leak(out.into_boxed_slice())
}

fn parse_settings(hello: &Value) -> &'static [Setting] {
    let Some(items) = hello["settings_schema"].as_array() else {
        return &[];
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item["id"].as_str() else { continue };
        let label = item["name"].as_str().unwrap_or(id);
        let default = item["default"].as_i64().unwrap_or(0) as i32;
        let at_reset = item["at_reset"].as_bool().unwrap_or(false);
        let on_controls = item["on_controls"].as_bool().unwrap_or(false);
        let excludes = item["excludes"].as_str().unwrap_or("");
        let per_game = item["per_game"].as_bool().unwrap_or(false);
        let kind = item["kind"].as_str().unwrap_or("toggle");
        let values = match kind {
            "toggle" => Values::Toggle,
            "choice" => {
                let choices: &'static [&'static str] = Box::leak(
                    item["choices"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(|s| leak_str(s.to_owned())))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                        .into_boxed_slice(),
                );
                Values::Choice(choices)
            }
            "range" => {
                let min = item["min"].as_i64().unwrap_or(0) as i32;
                let max = item["max"].as_i64().unwrap_or(100) as i32;
                let step = item["step"].as_i64().unwrap_or(1) as i32;
                let unit = leak_str(item["unit"].as_str().unwrap_or("").to_owned());
                Values::Range(min, max, step, unit)
            }
            "files" => {
                let choices: &'static [&'static str] = Box::leak(
                    item["choices"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(|s| leak_str(s.to_owned())))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                        .into_boxed_slice(),
                );
                let folder = leak_str(item["folder"].as_str().unwrap_or("").to_owned());
                Values::Files(Files { choices, folder, found: &[] })
            }
            _ => Values::Toggle,
        };
        out.push(Setting {
            name: leak_str(id.to_owned()),
            label: leak_str(label.to_owned()),
            values,
            default,
            at_reset,
            on_controls,
            excludes: leak_str(excludes.to_owned()),
            per_game,
        });
    }
    Box::leak(out.into_boxed_slice())
}

struct DynamicLoader {
    loaded: Arc<LoadedLib>,
    settings: &'static [Setting],
}

/// The last number that was given, and the files by their numbers.
type Numbered = (i64, HashMap<i64, Arc<dyn ReadAt>>);

/// The files that a core has open through [`opened::open_at`].
#[derive(Default)]
struct OpenFiles {
    all: Mutex<Numbered>,
}

impl OpenFiles {
    fn table(&self) -> FilesC {
        FilesC {
            size: size_of::<FilesC>() as u32,
            ctx: (&raw const *self).cast_mut().cast(),
            open: Some(files_open),
            read: Some(files_read),
            close: Some(files_close),
        }
    }

    fn all(&self) -> std::sync::MutexGuard<'_, Numbered> {
        self.all.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

unsafe extern "C" fn files_open(ctx: *mut c_void, path: *const c_char, length: *mut u64) -> i64 {
    // SAFETY: `ctx` is an `OpenFiles` that its console keeps until the core closed.
    let files = unsafe { &*ctx.cast::<OpenFiles>() };
    // SAFETY: the core gives a C string.
    let path = unsafe { CStr::from_ptr(path) }.to_string_lossy().into_owned();
    match std::panic::catch_unwind(|| opened::open_at(Path::new(&path))) {
        Ok(Ok(file)) => {
            // SAFETY: the core gives a place for the length.
            unsafe { *length = file.size() };
            let mut all = files.all();
            all.0 += 1;
            let number = all.0;
            all.1.insert(number, file);
            number
        }
        Ok(Err(e)) => {
            log::debug!(target: "core", "{path}: {e}");
            -1
        }
        Err(_) => -1,
    }
}

unsafe extern "C" fn files_read(
    ctx: *mut c_void,
    number: i64,
    offset: u64,
    bytes: *mut u8,
    count: usize,
) -> c_int {
    // SAFETY: as in `files_open`.
    let files = unsafe { &*ctx.cast::<OpenFiles>() };
    // The others are not kept waiting while this one reads.
    let Some(file) = files.all().1.get(&number).cloned() else { return -1 };
    // SAFETY: the core gives this many bytes to write to.
    let bytes = unsafe { std::slice::from_raw_parts_mut(bytes, count) };
    let read = std::panic::AssertUnwindSafe(|| file.read_at(offset, bytes));
    match std::panic::catch_unwind(read) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            log::warn!(target: "core", "reading the game at {offset:#x}: {e}");
            -1
        }
        Err(_) => -1,
    }
}

unsafe extern "C" fn files_close(ctx: *mut c_void, number: i64) {
    // SAFETY: as in `files_open`.
    let files = unsafe { &*ctx.cast::<OpenFiles>() };
    let file = files.all().1.remove(&number);
    drop(file);
}

unsafe extern "C" fn waker_trampoline(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` points to a heap-allocated `Waker` kept alive in `DynamicConsole::_waker`.
    let waker = unsafe { &*(ctx.cast::<Waker>()) };
    waker.wake();
}

impl LoadPaths for DynamicLoader {
    fn load(&self, path: &Path, start: &Start) -> Result<Box<dyn Console>, String> {
        if self.loaded.reads_files() && BridgedPath::is_costly(path) {
            match self.open(BridgedPath::as_is(path), true, start) {
                Ok(console) => return Ok(console),
                Err(why) => log::warn!(target: "core", "the game is copied for its core: {why}"),
            }
        }
        let bridged = BridgedPath::open(path, Some(start.data_dir()))?;
        self.open(bridged, opened::has_source(path), start)
    }
}

impl DynamicLoader {
    /// Opens a game, which the core reads through this program when it is `lent`.
    fn open(
        &self,
        bridged: BridgedPath,
        lent: bool,
        start: &Start,
    ) -> Result<Box<dyn Console>, String> {
        let c_game = CString::new(bridged.path().to_string_lossy().as_bytes())
            .map_err(|_| "game path contains NUL byte".to_owned())?;
        let c_data = CString::new(start.data_dir().to_string_lossy().as_bytes())
            .map_err(|_| "data_dir contains NUL byte".to_owned())?;
        // Serialize initial core settings as JSON object matching `emuforge.h`.
        let mut map = Map::new();
        for (i, s) in self.settings.iter().enumerate() {
            if let Some(&val) = start.settings().get(i) {
                let json_val = match s.values {
                    Values::Toggle => Value::Bool(val != 0),
                    Values::Choice(_) | Values::Files(_) => Value::String(s.values.show(val)),
                    Values::Range(..) => json!(val),
                };
                map.insert(s.name.to_owned(), json_val);
            }
        }
        let settings_str = Value::Object(map).to_string();
        let c_settings =
            CString::new(settings_str).map_err(|_| "settings contain NUL byte".to_owned())?;
        let boxed_waker = Box::new(start.waker());
        let waker_ptr: *mut c_void = (&raw const *boxed_waker).cast_mut().cast();
        let options = Options {
            size: size_of::<Options>() as u32,
            game: c_game.as_ptr(),
            data_dir: c_data.as_ptr(),
            settings: c_settings.as_ptr(),
            waker: Some(waker_trampoline),
            waker_ctx: waker_ptr,
            flags: 0,
            files: std::ptr::null(),
        };
        let mut error_ptr: *mut c_char = std::ptr::null_mut();
        let files = lent.then(Box::<OpenFiles>::default);
        if files.is_some() && !self.loaded.reads_files() {
            return Err("this build of the core is too old to play a game from a server".into());
        }
        let table = files.as_deref().map(OpenFiles::table);
        let options = Options {
            files: table.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            ..options
        };
        // SAFETY: `options` and pointers stay valid for the duration of `emuforge_open`, and
        // `boxed_waker` stays pinned on the heap inside `DynamicConsole` until after `close`.
        let session = unsafe { (self.loaded.table.open)(&raw const options, &raw mut error_ptr) };
        if session.is_null() {
            let msg = if error_ptr.is_null() {
                "core failed to open game".into()
            } else {
                // SAFETY: returned by `emuforge_open` and freed once with `emuforge_free`.
                let s = unsafe { CStr::from_ptr(error_ptr) }.to_string_lossy().into_owned();
                // SAFETY: freeing core error string.
                unsafe { (self.loaded.table.free)(error_ptr) };
                serde_json::from_str::<Value>(&s)
                    .ok()
                    .and_then(|v| v["text"].as_str().map(str::to_owned))
                    .unwrap_or(s)
            };
            return Err(msg);
        }
        Ok(Box::new(DynamicConsole::new(
            Arc::clone(&self.loaded),
            session,
            boxed_waker,
            bridged,
            files,
        )))
    }
}

/// Cached runtime properties queried once when a session opens.
struct SessionMeta {
    id: String,
    title: Option<String>,
    about_label: &'static str,
    about_text: String,
    pace: Pace,
    rumbles: bool,
    uses_mouse: bool,
    changes_discs: bool,
    axes: &'static [Axis],
    analog: &'static [usize],
    keys: &'static [&'static str],
    memory: &'static [Memory],
    sound_rate: f64,
}

struct DynamicConsole {
    loaded: Arc<LoadedLib>,
    session: *mut Session,
    meta: SessionMeta,
    plugged_mask: u32,
    _waker: Box<Waker>,
    /// The game and each disc that was put in since, where the core reads it.
    bridges: Vec<BridgedPath>,
    /// What the core reads its game through, until it closed.
    files: Option<Box<OpenFiles>>,
    sound_feed: Option<Box<HostSound>>,
}

impl DynamicConsole {
    fn new(
        loaded: Arc<LoadedLib>,
        session: *mut Session,
        waker: Box<Waker>,
        bridge: BridgedPath,
        files: Option<Box<OpenFiles>>,
    ) -> Self {
        let t = loaded.table;
        let info_val = t.session_info.and_then(|f| {
            // SAFETY: `session` is live; returned C string freed with `emuforge_free`.
            let raw = unsafe { f(session) };
            if raw.is_null() {
                return None;
            }
            // SAFETY: valid C string.
            let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
            // SAFETY: freed once.
            unsafe { (t.free)(raw) };
            serde_json::from_str::<Value>(&text).ok()
        });
        let info = info_val.unwrap_or_else(|| json!({}));
        let id = info["id"].as_str().unwrap_or("").to_owned();
        let title = info["title"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let about_label = leak_str(info["about_label"].as_str().unwrap_or("Core").to_owned());
        let about_text = info["about_text"].as_str().unwrap_or("").to_owned();
        let pace = if t.pace.is_some_and(|f| {
            // SAFETY: `session` is valid.
            unsafe { f(session) == 1 }
        }) {
            Pace::Own
        } else {
            Pace::Steps
        };
        let rumbles = info["rumbles"].as_bool().unwrap_or(false);
        let uses_mouse = info["uses_mouse"].as_bool().unwrap_or(false);
        let axes: &'static [Axis] = Box::leak(
            info["axes"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| {
                            let names = a["names"].as_array()?;
                            let n0 = leak_str(names.first()?.as_str()?.to_owned());
                            let n1 = leak_str(names.get(1)?.as_str()?.to_owned());
                            let pad = leak_str(a["pad"].as_str()?.to_owned());
                            let keys = a["keys"].as_i64().unwrap_or(i64::from(i16::MAX)) as i16;
                            Some(Axis { names: [n0, n1], pad, keys })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
                .into_boxed_slice(),
        );
        let analog: &'static [usize] = Box::leak(
            info["analog"]
                .as_array()
                .map(|arr| {
                    arr.iter().filter_map(|v| v.as_u64().map(|n| n as usize)).collect::<Vec<_>>()
                })
                .unwrap_or_default()
                .into_boxed_slice(),
        );
        let keys: &'static [&'static str] = Box::leak(
            info["keys"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| leak_str(s.to_owned())))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
                .into_boxed_slice(),
        );
        let memory: &'static [Memory] = Box::leak(
            info["memory"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|m| {
                            Some(Memory {
                                name: leak_str(m["name"].as_str()?.to_owned()),
                                size: m["size"].as_u64()?,
                                about: leak_str(m["about"].as_str().unwrap_or("").to_owned()),
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
                .into_boxed_slice(),
        );
        let sound_rate = info["sound_rate"].as_f64().filter(|&r| r > 0.0).unwrap_or(48_000.0);

        Self {
            loaded,
            session,
            meta: SessionMeta {
                id,
                title,
                about_label,
                about_text,
                pace,
                rumbles,
                uses_mouse,
                changes_discs: info["changes_discs"].as_bool().unwrap_or(false),
                axes,
                analog,
                keys,
                memory,
                sound_rate,
            },
            plugged_mask: 1,
            _waker: waker,
            files,
            bridges: vec![bridge],
            sound_feed: None,
        }
    }

    fn call_json(&self, call: Value) -> Result<Value, String> {
        let c = CString::new(call.to_string()).map_err(|_| "invalid JSON".to_owned())?;
        // SAFETY: `session` is live; returned C string freed via `emuforge_free`.
        let raw = unsafe { (self.loaded.table.call)(self.session, c.as_ptr()) };
        if raw.is_null() {
            return Err("core call returned null".into());
        }
        // SAFETY: valid C string.
        let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
        // SAFETY: freed once.
        unsafe { (self.loaded.table.free)(raw) };
        let val: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if let Some(ok) = val.get("ok") {
            Ok(ok.clone())
        } else {
            Err(val["error"]["text"].as_str().unwrap_or("core call failed").to_owned())
        }
    }
}

impl Drop for DynamicConsole {
    fn drop(&mut self) {
        if !self.session.is_null() {
            // The device's thread goes on after the core closed, and must not call into it.
            if let Some(sound) = &self.sound_feed {
                sound.close();
            }
            // Close the core session BEFORE dropping `_waker` or `sound_feed` so background
            // live-core threads can never invoke freed callbacks.
            // SAFETY: `session` was returned by `emuforge_open` and is closed once here.
            unsafe { (self.loaded.table.close)(self.session) };
            self.session = std::ptr::null_mut();
        }
    }
}

// --- Zero-copy ScreenHostC trampolines forwarding straight into `forge_app::screen::Screen` ---

/// What a [`ScreenHostC`]'s context points to, for as long as `emuforge_present` runs.
struct HostScreen<'a, 'b> {
    screen: &'a mut Screen<'b>,
    #[cfg_attr(not(target_os = "android"), expect(dead_code, reason = "held by Android pictures"))]
    loaded: &'a Arc<LoadedLib>,
}

unsafe extern "C" fn host_map_pixels(
    ctx: *mut c_void,
    width: u32,
    height: u32,
    out_len: *mut usize,
) -> *mut u8 {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    let buf = screen.pixels(width, height);
    // SAFETY: `out_len` is writable or null.
    if let Some(out) = unsafe { out_len.as_mut() } {
        *out = buf.len();
    }
    buf.as_mut_ptr()
}

unsafe extern "C" fn host_viewport(ctx: *mut c_void, width: *mut u32, height: *mut u32) -> c_int {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &*(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    match screen.viewport() {
        Some((w, h)) => {
            // SAFETY: caller provides writable pointers.
            unsafe {
                if let Some(wp) = width.as_mut() {
                    *wp = w;
                }
                if let Some(hp) = height.as_mut() {
                    *hp = h;
                }
            }
            1
        }
        None => 0,
    }
}

unsafe extern "C" fn host_sharing(
    ctx: *mut c_void,
    devices: *mut [u8; 16],
    max_devices: usize,
    driver: *mut u8,
) -> usize {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &*(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    let Some(sharing) = screen.sharing() else {
        return 0;
    };
    let count = sharing.devices.len().min(max_devices);
    if !devices.is_null() {
        for (i, uuid) in sharing.devices.iter().take(count).enumerate() {
            // SAFETY: `devices` has space for at least `count` `[u8; 16]` elements.
            unsafe { devices.add(i).write(*uuid) };
        }
    }
    if !driver.is_null() {
        // SAFETY: `driver` points to 16 writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(sharing.driver.as_ptr(), driver, 16) };
    }
    count
}

#[cfg(unix)]
unsafe extern "C" fn host_share_buffers(
    ctx: *mut c_void,
    buffers: *const SharedBufferC,
    count: usize,
) -> c_int {
    use std::os::fd::BorrowedFd;
    if buffers.is_null() && count > 0 {
        return -1;
    }
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    let slice = if count == 0 {
        &[]
    } else {
        // SAFETY: `buffers` points to `count` valid `SharedBufferC` entries.
        unsafe { std::slice::from_raw_parts(buffers, count) }
    };
    let mut owned = Vec::with_capacity(slice.len());
    for b in slice {
        let dup = |raw: i32| -> Option<std::os::fd::OwnedFd> {
            // SAFETY: core lends valid open FDs for the duration of `share_buffers`.
            unsafe { BorrowedFd::borrow_raw(raw) }.try_clone_to_owned().ok()
        };
        let (Some(memory), Some(ready), Some(released)) =
            (dup(b.memory_fd), dup(b.ready_fd), dup(b.released_fd))
        else {
            return -1;
        };
        owned.push(forge_app::screen::SharedBuffer {
            id: b.id,
            memory,
            allocation: b.allocation,
            size: b.size,
            dedicated: b.dedicated != 0,
            ready,
            released,
        });
    }
    match screen.share(owned) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

unsafe extern "C" fn host_show_shared(ctx: *mut c_void, pic: *const SharedPictureC) -> c_int {
    // SAFETY: `pic` is a valid pointer per `emuforge.h`.
    let Some(pic) = (unsafe { pic.as_ref() }) else { return -1 };
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    let sp = SharedPicture {
        id: pic.id,
        size: (pic.width, pic.height),
        offset: pic.offset,
        stride: pic.stride,
    };
    if screen.shared(sp).is_ok() { 0 } else { -1 }
}

#[cfg(unix)]
unsafe extern "C" fn host_accepts_dmabuf(ctx: *mut c_void) -> c_int {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &*(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    c_int::from(screen.accepts_dmabuf())
}

#[cfg(unix)]
unsafe extern "C" fn host_show_dmabuf(ctx: *mut c_void, pic: *const DmabufPictureC) -> c_int {
    // SAFETY: `pic` is a valid pointer per `emuforge.h`.
    let Some(pic) = (unsafe { pic.as_ref() }) else { return -1 };
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    let dp = forge_app::screen::DmabufPicture {
        fd: pic.fd,
        size: (pic.width, pic.height),
        offset: pic.offset,
        stride: pic.stride,
        drm_format: pic.drm_format,
        modifier: pic.modifier,
    };
    if screen.dmabuf(dp).is_ok() { 0 } else { -1 }
}

#[cfg(unix)]
unsafe extern "C" fn host_accepts_dmabuf_ring(ctx: *mut c_void) -> c_int {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &*(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    c_int::from(screen.accepts_dmabuf_ring())
}

#[cfg(unix)]
unsafe extern "C" fn host_show_dmabuf_async(
    ctx: *mut c_void,
    id: u64,
    pic: *const DmabufPictureC,
) -> c_int {
    // SAFETY: `pic` is a valid pointer per `emuforge.h`.
    let Some(pic) = (unsafe { pic.as_ref() }) else { return -1 };
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    let dp = forge_app::screen::DmabufPicture {
        fd: pic.fd,
        size: (pic.width, pic.height),
        offset: pic.offset,
        stride: pic.stride,
        drm_format: pic.drm_format,
        modifier: pic.modifier,
    };
    if screen.dmabuf_push(id, dp).is_ok() { 0 } else { -1 }
}

#[cfg(unix)]
unsafe extern "C" fn host_wait_dmabuf(ctx: *mut c_void, id: u64) {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    screen.dmabuf_wait(id);
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn host_accepts_iosurface(ctx: *mut c_void) -> c_int {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &*(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    c_int::from(screen.accepts_iosurface())
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn host_show_iosurface(ctx: *mut c_void, pic: *const IosurfacePictureC) -> c_int {
    // SAFETY: `pic` is a valid pointer per `emuforge.h`.
    let Some(pic) = (unsafe { pic.as_ref() }) else { return -1 };
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    let ip = forge_app::screen::IosurfacePicture {
        iosurface: pic.iosurface,
        iosurface_id: pic.iosurface_id,
        size: (pic.width, pic.height),
        bytes_per_row: pic.bytes_per_row,
        pixel_format: pic.pixel_format,
    };
    if screen.iosurface(ip).is_ok() { 0 } else { -1 }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn host_accepts_iosurface_ring(ctx: *mut c_void) -> c_int {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &*(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    c_int::from(screen.accepts_iosurface_ring())
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn host_show_iosurface_async(
    ctx: *mut c_void,
    id: u64,
    pic: *const IosurfacePictureC,
) -> c_int {
    // SAFETY: `pic` is a valid pointer per `emuforge.h`.
    let Some(pic) = (unsafe { pic.as_ref() }) else { return -1 };
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    let ip = forge_app::screen::IosurfacePicture {
        iosurface: pic.iosurface,
        iosurface_id: pic.iosurface_id,
        size: (pic.width, pic.height),
        bytes_per_row: pic.bytes_per_row,
        pixel_format: pic.pixel_format,
    };
    if screen.iosurface_push(id, ip).is_ok() { 0 } else { -1 }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn host_wait_iosurface(ctx: *mut c_void, id: u64) {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &mut *(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    screen.iosurface_wait(id);
}

#[cfg(target_os = "android")]
unsafe extern "C" fn host_accepts_hardware(ctx: *mut c_void) -> c_int {
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let screen = unsafe { &*(*ctx.cast::<HostScreen<'_, '_>>()).screen };
    if screen.awaits_window() { 2 } else { c_int::from(screen.has_window()) }
}

/// A core's picture until it is given back, once. It holds the core's library, as the app gives the
/// last picture back after the core closed.
#[cfg(any(target_os = "android", all(test, unix)))]
struct Lent {
    give_back: crate::ffi::GiveBackFn,
    ctx: *mut c_void,
    _loaded: Arc<dyn std::any::Any + Send + Sync>,
}

// SAFETY: `emuforge.h` lets the host give a picture back on any thread.
#[cfg(any(target_os = "android", all(test, unix)))]
unsafe impl Send for Lent {}

#[cfg(any(target_os = "android", all(test, unix)))]
impl Lent {
    fn give(self, released: Option<std::os::fd::OwnedFd>) {
        let lent = std::mem::ManuallyDrop::new(self);
        // SAFETY: `lent` is not dropped, so its library is taken out of it once.
        let _loaded = unsafe { std::ptr::read(&raw const lent._loaded) };
        let fd = released.map_or(-1, std::os::fd::IntoRawFd::into_raw_fd);
        // SAFETY: the core's own function and context, called once, with its library loaded.
        unsafe { (lent.give_back)(lent.ctx, fd) };
    }
}

#[cfg(any(target_os = "android", all(test, unix)))]
impl Drop for Lent {
    fn drop(&mut self) {
        // SAFETY: as in `give`, which leaves nothing to drop.
        unsafe { (self.give_back)(self.ctx, -1) };
    }
}

#[cfg(target_os = "android")]
unsafe extern "C" fn host_show_hardware(ctx: *mut c_void, pic: *const HardwarePictureC) -> c_int {
    use std::os::fd::{FromRawFd, OwnedFd};
    // SAFETY: `pic` is a valid pointer per `emuforge.h`.
    let Some(pic) = (unsafe { pic.as_ref() }) else { return -1 };
    // SAFETY: the core hands over a sync file of its own, or a negative number.
    let ready = (pic.ready_fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(pic.ready_fd) });
    let Some(give_back) = pic.give_back else { return -1 };
    // SAFETY: `ctx` is a `HostScreen` valid for the duration of `emuforge_present`.
    let host = unsafe { &mut *ctx.cast::<HostScreen<'_, '_>>() };
    let lent = Lent { give_back, ctx: pic.give_back_ctx, _loaded: host.loaded.clone() };
    let Some(buffer) = std::ptr::NonNull::new(pic.buffer) else { return -1 };
    let size = (pic.width, pic.height);
    // SAFETY: the core lends a live `AHardwareBuffer*` for this call, and leaves its memory alone
    // until it is given back.
    let mut picture = unsafe {
        forge_app::screen::HardwarePicture::rgba_from_raw(
            buffer,
            size,
            ready,
            Box::new(move |released| lent.give(released)),
        )
    };
    picture.corner = (pic.left, pic.top);
    picture.rgba = pic.rgba != 0;
    picture.full_range = pic.full_range != 0;
    if host.screen.hardware(picture).is_ok() { 0 } else { -1 }
}

// --- Zero-copy SoundHostC trampolines forwarding straight into `SoundFeed` ---

unsafe extern "C" fn host_sound_push(ctx: *mut c_void, samples: *const i16, len: usize) {
    if ctx.is_null() || (samples.is_null() && len > 0) {
        return;
    }
    // SAFETY: `ctx` points to the pinned `SoundFeed` in `DynamicConsole::sound_feed`.
    let feed = unsafe { &(*ctx.cast::<HostSound>()).feed };
    // SAFETY: `samples` has `len` elements.
    let slice = if len == 0 { &[] } else { unsafe { std::slice::from_raw_parts(samples, len) } };
    feed.push(slice);
}

unsafe extern "C" fn host_sound_queued(ctx: *mut c_void) -> usize {
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: `ctx` points to `HostSound`.
    unsafe { &(*ctx.cast::<HostSound>()).feed }.queued()
}

unsafe extern "C" fn host_sound_period(ctx: *mut c_void) -> usize {
    if ctx.is_null() {
        return 512;
    }
    // SAFETY: `ctx` points to `HostSound`.
    unsafe { &(*ctx.cast::<HostSound>()).feed }.period()
}

unsafe extern "C" fn host_sound_capacity(ctx: *mut c_void) -> usize {
    if ctx.is_null() {
        return 16384;
    }
    // SAFETY: `ctx` points to `HostSound`.
    unsafe { &(*ctx.cast::<HostSound>()).feed }.capacity()
}

/// Where a core's sound goes, and the way back by which it is told that the device has taken some.
struct HostSound {
    feed: SoundFeed,
    /// Whether the core is there to be told. The device's thread goes on after a core closed.
    open: Arc<RwLock<bool>>,
}

impl HostSound {
    fn new(feed: SoundFeed) -> Self {
        Self { feed, open: Arc::new(RwLock::new(true)) }
    }

    /// The core is told nothing from now on. One that is being told is waited for.
    fn close(&self) {
        *self.open.write().unwrap_or_else(std::sync::PoisonError::into_inner) = false;
    }
}

struct SendDrain {
    cb: unsafe extern "C" fn(*mut c_void),
    ctx: usize,
    open: Arc<RwLock<bool>>,
}

impl SendDrain {
    /// Tells the core. The device's thread never waits here.
    fn tell(&self) {
        if let Ok(open) = self.open.try_read()
            && *open
        {
            // SAFETY: the core keeps `cb_ctx` until it is closed, which waits for `open`.
            unsafe { (self.cb)(self.ctx as *mut c_void) };
        }
    }
}

// SAFETY: core's drain callback is thread-safe per `emuforge.h`.
unsafe impl Send for SendDrain {}
// SAFETY: core's drain callback is thread-safe per `emuforge.h`.
unsafe impl Sync for SendDrain {}

unsafe extern "C" fn host_sound_on_drained(
    ctx: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void),
    cb_ctx: *mut c_void,
) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` points to `HostSound`.
    let sound = unsafe { &*(ctx.cast::<HostSound>()) };
    let drain = SendDrain { cb, ctx: cb_ctx as usize, open: sound.open.clone() };
    sound.feed.on_drained(Arc::new(move || drain.tell()));
}

impl Console for DynamicConsole {
    fn data(&self) -> Vec<u8> {
        self.meta.id.as_bytes().to_vec()
    }

    fn game_id(&self) -> Option<String> {
        (!self.meta.id.is_empty()).then(|| self.meta.id.clone())
    }

    fn about(&self) -> (&'static str, String) {
        (self.meta.about_label, self.meta.about_text.clone())
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        let c_inputs: [CInput; PLAYERS] = std::array::from_fn(|i| CInput {
            size: size_of::<CInput>() as u32,
            buttons: input[i].buttons,
            axes: input[i].axes,
            pressure: input[i].pressure,
        });
        // SAFETY: `session` is live and `c_inputs` has `PLAYERS` entries.
        let rc = unsafe { (self.loaded.table.step)(self.session, c_inputs.as_ptr(), PLAYERS) };
        if rc == 0 {
            Ok(())
        } else {
            let why = self
                .call_json(json!({"call": "info"}))
                .ok()
                .and_then(|v| v["stopped"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "the core stopped".into());
            Err(why)
        }
    }

    fn changes_discs(&self) -> bool {
        self.meta.changes_discs
    }

    fn insert_disc_at(&mut self, path: &Path) -> Result<(), String> {
        if opened::has_source(path) && self.files.is_none() {
            return Err("the game was not started from the server".into());
        }
        let bridged = if self.files.is_some() && BridgedPath::is_costly(path) {
            BridgedPath::as_is(path)
        } else {
            BridgedPath::open(path, None)?
        };
        let at = bridged.path().to_string_lossy().into_owned();
        self.bridges.push(bridged);
        let done = self.call_json(json!({ "call": "insert_disc", "path": at }))?;
        if let Some(id) = done["id"].as_str() {
            id.clone_into(&mut self.meta.id);
        }
        self.meta.title = done["title"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        Ok(())
    }

    fn uses_mouse(&self) -> bool {
        self.meta.uses_mouse
    }

    fn set_pointer(&mut self, pointer: Pointer) {
        if let Some(f) = self.loaded.table.set_pointer {
            let (on_screen, x, y) = match pointer.dot {
                Some((x, y)) => (1, x, y),
                None => (0, 0, 0),
            };
            // SAFETY: `session` is live.
            unsafe {
                f(
                    self.session,
                    x,
                    y,
                    c_int::from(pointer.buttons[0]),
                    c_int::from(pointer.buttons[1]),
                    on_screen,
                );
            }
        }
    }

    fn keys(&self) -> &'static [&'static str] {
        self.meta.keys
    }

    fn set_keys(&mut self, held: u128) {
        if let Some(f) = self.loaded.table.set_keys {
            // SAFETY: `session` is live.
            unsafe { f(self.session, held as u64, (held >> 64) as u64) };
        }
    }

    fn axes(&self) -> &'static [Axis] {
        self.meta.axes
    }

    fn pace(&self) -> Pace {
        self.meta.pace
    }

    fn run(&mut self, running: bool) {
        if let Some(f) = self.loaded.table.set_running {
            // SAFETY: `session` is live.
            unsafe { f(self.session, c_int::from(running)) };
        }
    }

    fn sound_feed(&mut self, feed: SoundFeed) {
        let Some(f) = self.loaded.table.set_sound_host else { return };
        let boxed = Box::new(HostSound::new(feed));
        let ptr: *mut c_void = (&raw const *boxed).cast_mut().cast();
        let host = SoundHostC {
            size: size_of::<SoundHostC>() as u32,
            ctx: ptr,
            push: Some(host_sound_push),
            queued: Some(host_sound_queued),
            period: Some(host_sound_period),
            capacity: Some(host_sound_capacity),
            on_drained: Some(host_sound_on_drained),
        };
        // SAFETY: `boxed` stays pinned in `self.sound_feed` until replaced or dropped after `close`.
        unsafe { f(self.session, &raw const host) };
        if let Some(before) = self.sound_feed.replace(boxed) {
            before.close();
        }
    }

    fn title(&self) -> Option<String> {
        self.meta.title.clone()
    }

    fn analog(&self) -> &'static [usize] {
        self.meta.analog
    }

    fn rumbles(&self) -> bool {
        self.meta.rumbles
    }

    fn set_rumble(&mut self, on: bool) {
        if let Some(f) = self.loaded.table.set_rumble_enabled {
            // SAFETY: `session` is live.
            unsafe { f(self.session, c_int::from(on)) };
        }
    }

    fn motors(&self, player: usize) -> [f32; 2] {
        if let Some(f) = self.loaded.table.motors {
            let (mut lo, mut hi) = (0.0f32, 0.0f32);
            // SAFETY: `session` is live.
            unsafe { f(self.session, player as u32, &raw mut lo, &raw mut hi) };
            return [lo, hi];
        }
        [0.0, 0.0]
    }

    fn plug(&mut self, player: usize, plugged: bool) {
        if player < 32 {
            if plugged {
                self.plugged_mask |= 1 << player;
            } else {
                self.plugged_mask &= !(1 << player);
            }
            self.plugged_mask |= 1;
        }
        // SAFETY: `session` is live.
        unsafe { (self.loaded.table.plug)(self.session, self.plugged_mask) };
    }

    fn reset(&mut self) -> bool {
        self.loaded.table.reset_button.is_some_and(|f| {
            // SAFETY: `session` is live.
            unsafe { f(self.session) != 0 }
        })
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        if let Some(present_fn) = self.loaded.table.present {
            let mut on = HostScreen { screen, loaded: &self.loaded };
            let host = ScreenHostC {
                size: size_of::<ScreenHostC>() as u32,
                ctx: (&raw mut on).cast(),
                map_pixels: Some(host_map_pixels),
                viewport: Some(host_viewport),
                sharing: Some(host_sharing),
                #[cfg(unix)]
                share_buffers: Some(host_share_buffers),
                #[cfg(not(unix))]
                share_buffers: None,
                show_shared: Some(host_show_shared),
                #[cfg(unix)]
                accepts_dmabuf: Some(host_accepts_dmabuf),
                #[cfg(not(unix))]
                accepts_dmabuf: None,
                #[cfg(unix)]
                show_dmabuf: Some(host_show_dmabuf),
                #[cfg(not(unix))]
                show_dmabuf: None,
                #[cfg(unix)]
                accepts_dmabuf_ring: Some(host_accepts_dmabuf_ring),
                #[cfg(not(unix))]
                accepts_dmabuf_ring: None,
                #[cfg(unix)]
                show_dmabuf_async: Some(host_show_dmabuf_async),
                #[cfg(not(unix))]
                show_dmabuf_async: None,
                #[cfg(unix)]
                wait_dmabuf: Some(host_wait_dmabuf),
                #[cfg(not(unix))]
                wait_dmabuf: None,
                #[cfg(target_os = "macos")]
                accepts_iosurface: Some(host_accepts_iosurface),
                #[cfg(not(target_os = "macos"))]
                accepts_iosurface: None,
                #[cfg(target_os = "macos")]
                show_iosurface: Some(host_show_iosurface),
                #[cfg(not(target_os = "macos"))]
                show_iosurface: None,
                #[cfg(target_os = "macos")]
                accepts_iosurface_ring: Some(host_accepts_iosurface_ring),
                #[cfg(not(target_os = "macos"))]
                accepts_iosurface_ring: None,
                #[cfg(target_os = "macos")]
                show_iosurface_async: Some(host_show_iosurface_async),
                #[cfg(not(target_os = "macos"))]
                show_iosurface_async: None,
                #[cfg(target_os = "macos")]
                wait_iosurface: Some(host_wait_iosurface),
                #[cfg(not(target_os = "macos"))]
                wait_iosurface: None,
                #[cfg(target_os = "android")]
                accepts_hardware: Some(host_accepts_hardware),
                #[cfg(not(target_os = "android"))]
                accepts_hardware: None,
                #[cfg(target_os = "android")]
                show_hardware: Some(host_show_hardware),
                #[cfg(not(target_os = "android"))]
                show_hardware: None,
            };
            // SAFETY: `session` is live and `on` stays valid for the duration of `present_fn`.
            let rc = unsafe { present_fn(self.session, &raw const host) };
            if rc < 0 {
                return Err("core presentation failed".into());
            }
            return Ok(());
        }
        // Fallback for older v0.1 cores without `emuforge_present`:
        let (mut w, mut h) = (0u32, 0u32);
        // SAFETY: `session` is live.
        let ptr = unsafe { (self.loaded.table.picture)(self.session, &raw mut w, &raw mut h) };
        if !ptr.is_null() && w > 0 && h > 0 {
            let len = w as usize * h as usize * 4;
            // SAFETY: lent RGBA8 buffer of `w * h * 4` bytes.
            let src = unsafe { std::slice::from_raw_parts(ptr, len) };
            let dst = screen.pixels(w, h);
            if dst.len() == src.len() {
                dst.copy_from_slice(src);
            }
        }
        Ok(())
    }

    fn square(&self) -> f64 {
        self.loaded.table.square.map_or(4.0 / 3.0, |f| {
            // SAFETY: `session` is live.
            unsafe { f(self.session) }
        })
    }

    fn preferred_shape(&self) -> Option<f64> {
        self.loaded.table.preferred_shape.and_then(|f| {
            // SAFETY: `session` is live.
            let r = unsafe { f(self.session) };
            (r > 0.0 && r.is_finite()).then_some(r)
        })
    }

    fn controller(&self) -> Option<String> {
        let mut name = [0u8; 256];
        // SAFETY: `session` is live, and `name` has room for what it says.
        let length = unsafe {
            self.loaded.table.controller?(self.session, name.as_mut_ptr().cast(), name.len())
        };
        let name = std::str::from_utf8(name.get(..length)?).ok()?;
        (!name.is_empty()).then(|| name.to_owned())
    }

    fn sound(&self) -> &[i16] {
        let mut frames = 0usize;
        let mut rate = 0.0f64;
        // SAFETY: `session` is live; returns a direct lent pointer to the core's stereo buffer.
        let ptr =
            unsafe { (self.loaded.table.sound)(self.session, &raw mut frames, &raw mut rate) };
        if ptr.is_null() || frames == 0 {
            return &[];
        }
        // SAFETY: core guarantees `frames * 2` valid `i16` samples until next session mutation.
        unsafe { std::slice::from_raw_parts(ptr, frames * 2) }
    }

    fn sound_rate(&self) -> f64 {
        self.meta.sound_rate
    }

    fn frame_rate(&self) -> f64 {
        // SAFETY: `session` is live.
        unsafe { (self.loaded.table.frame_rate)(self.session) }
    }

    fn set(&mut self, setting: usize, value: i32) {
        if let Some(f) = self.loaded.table.set_setting {
            // SAFETY: `session` is live.
            unsafe { f(self.session, setting as u32, value) };
        }
    }

    fn shows_setting(&self, setting: usize) -> bool {
        self.loaded.table.shows_setting.is_none_or(|f| {
            // SAFETY: `session` is live.
            unsafe { f(self.session, setting as u32) != 0 }
        })
    }

    fn save(&mut self) -> Result<Vec<u8>, String> {
        let mut size = 0usize;
        // SAFETY: `session` is live; returned buffer freed via `emuforge_free_bytes`.
        let ptr = unsafe { (self.loaded.table.save)(self.session, &raw mut size) };
        if ptr.is_null() {
            return Err("the core could not save its state".into());
        }
        // SAFETY: valid slice of `size` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
        // SAFETY: freed once.
        unsafe { (self.loaded.table.free_bytes)(ptr, size) };
        Ok(bytes)
    }

    fn save_into(&mut self, files: &Path) -> Result<(Vec<u8>, Vec<String>), String> {
        let Some(f) = self.loaded.table.save_into else {
            return Ok((self.save()?, Vec::new()));
        };
        let c_dir = CString::new(files.to_string_lossy().as_bytes())
            .map_err(|_| "files_dir contains NUL byte".to_owned())?;
        let mut size = 0usize;
        let mut files_json: *mut c_char = std::ptr::null_mut();
        // SAFETY: `session` is live; buffers freed via `emuforge_free_bytes` and `emuforge_free`.
        let ptr = unsafe { f(self.session, c_dir.as_ptr(), &raw mut size, &raw mut files_json) };
        let needs = if files_json.is_null() {
            Vec::new()
        } else {
            // SAFETY: valid C string.
            let text = unsafe { CStr::from_ptr(files_json) }.to_string_lossy().into_owned();
            // SAFETY: freed once.
            unsafe { (self.loaded.table.free)(files_json) };
            serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
        };
        if ptr.is_null() {
            return Err("the core could not save its state".into());
        }
        // SAFETY: valid slice of `size` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
        // SAFETY: freed once.
        unsafe { (self.loaded.table.free_bytes)(ptr, size) };
        Ok((bytes, needs))
    }

    fn load_from(&mut self, state: &[u8], files: Option<&Path>) -> Result<(), String> {
        if let Some(f) = self.loaded.table.load_from {
            let c_dir = files.and_then(|p| CString::new(p.to_string_lossy().as_bytes()).ok());
            let dir_ptr = c_dir.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
            // SAFETY: `session` is live and `state` is valid for `state.len()` bytes.
            let rc = unsafe { f(self.session, state.as_ptr(), state.len(), dir_ptr) };
            return if rc == 0 { Ok(()) } else { Err("the core could not load this state".into()) };
        }
        self.load_state(state)
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        // SAFETY: `session` is live and `state` has `state.len()` bytes.
        let rc = unsafe { (self.loaded.table.load)(self.session, state.as_ptr(), state.len()) };
        if rc == 0 { Ok(()) } else { Err("the core could not load this state".into()) }
    }

    fn battery(&self) -> Option<&[u8]> {
        let f = self.loaded.table.save_data?;
        let mut size = 0usize;
        // SAFETY: `session` is live; returns lent pointer or null.
        let ptr = unsafe { f(self.session, &raw mut size) };
        if ptr.is_null() || size == 0 {
            return None;
        }
        // SAFETY: valid lent slice of `size` bytes.
        Some(unsafe { std::slice::from_raw_parts(ptr, size) })
    }

    fn load_battery(&mut self, kept: &[u8]) -> bool {
        self.loaded.table.load_save_data.is_some_and(|f| {
            // SAFETY: `session` is live and `kept` has `kept.len()` bytes.
            unsafe { f(self.session, kept.as_ptr(), kept.len()) == 0 }
        })
    }

    fn loads_own_saves(&self) -> bool {
        true
    }

    fn card(&self, port: usize) -> Option<&[u8]> {
        let f = self.loaded.table.card_data?;
        let mut size = 0usize;
        // SAFETY: `session` is live; returns lent pointer or null.
        let ptr = unsafe { f(self.session, port as u32, &raw mut size) };
        if ptr.is_null() || size == 0 {
            return None;
        }
        // SAFETY: valid lent slice of `size` bytes.
        Some(unsafe { std::slice::from_raw_parts(ptr, size) })
    }

    fn memory(&self) -> &'static [Memory] {
        self.meta.memory
    }

    fn read_memory(&mut self, region: usize, at: u64, into: &mut [u8]) -> Result<(), String> {
        let region_name = self.meta.memory.get(region).ok_or("unknown memory region")?.name;
        let ok = self.call_json(json!({
            "call": "read_memory",
            "region": region_name,
            "address": at,
            "length": into.len(),
        }))?;
        let hex = ok["data"].as_str().ok_or("missing hex data")?;
        decode_hex(hex, into)
    }

    fn write_memory(&mut self, region: usize, at: u64, from: &[u8]) -> Result<(), String> {
        let region_name = self.meta.memory.get(region).ok_or("unknown memory region")?.name;
        let mut hex = String::with_capacity(from.len() * 2);
        for &b in from {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        self.call_json(json!({
            "call": "write_memory",
            "region": region_name,
            "address": at,
            "data": hex,
        }))?;
        Ok(())
    }
}

fn decode_hex(hex: &str, into: &mut [u8]) -> Result<(), String> {
    if hex.len() != into.len() * 2 {
        return Err("memory length mismatch".into());
    }
    let bytes = hex.as_bytes();
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("invalid hex digit".to_owned()),
    };
    for (i, dst) in into.iter_mut().enumerate() {
        *dst = (nibble(bytes[2 * i])? << 4) | nibble(bytes[2 * i + 1])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_picture_is_given_back_once_while_its_core_is_loaded() {
        use std::os::fd::OwnedFd;
        use std::sync::Mutex;
        let library: Arc<dyn std::any::Any + Send + Sync> = Arc::new(());
        let given = Arc::new(Mutex::new(Vec::new()));
        let lend = || {
            let (given, loaded) = (Arc::clone(&given), Arc::downgrade(&library));
            let back: crate::ffi::GiveBack = Box::new(move |fd: Option<OwnedFd>| {
                given.lock().expect("a list").push((fd.is_some(), loaded.strong_count()));
            });
            Lent {
                give_back: crate::ffi::give_back,
                ctx: Box::into_raw(Box::new(back)).cast(),
                _loaded: Arc::clone(&library),
            }
        };
        let (shown, dropped) = (lend(), lend());
        let fence = std::fs::File::open("/dev/null").expect("a file");
        std::thread::spawn(move || shown.give(Some(fence.into()))).join().expect("given back");
        drop(dropped);
        // The host's own hold is one, and the picture's is the other.
        assert_eq!(*given.lock().expect("a list"), [(true, 3), (false, 2)]);
        assert_eq!(Arc::strong_count(&library), 1);
    }

    #[test]
    fn a_core_reads_the_hosts_files_through_the_c_interface() {
        let folder = std::env::temp_dir().join(format!("forge-c-files-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let made: Vec<u8> = (0..9000u32).map(|n| (n >> 2) as u8).collect();
        let path = folder.join("disc.bin");
        std::fs::write(&path, &made).expect("a file");

        let files = OpenFiles::default();
        let core = crate::ffi::HostFiles::new(files.table());
        assert!(core.open(&folder.join("none.bin")).is_err());
        let (one, two) = (core.open(&path).expect("a file"), core.open(&path).expect("a file"));
        assert_eq!(one.size(), 9000);
        std::thread::scope(|scope| {
            for file in [&one, &two, &one, &two] {
                scope.spawn(|| {
                    for n in 0..200u64 {
                        let (at, mut bytes) = (n * 43, [0; 400]);
                        file.read_at(at, &mut bytes).expect("read");
                        assert!(bytes == made[at as usize..at as usize + 400]);
                    }
                });
            }
        });
        assert!(one.read_at(8999, &mut [0; 2]).is_err());
        assert!(one.read_at(u64::MAX, &mut [0; 2]).is_err());
        drop(one);
        assert_eq!(files.all().1.len(), 1);
        drop(two);
        assert!(files.all().1.is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// A device that tells its console whenever the test says so.
    #[derive(Default)]
    struct Device(Mutex<Option<Arc<dyn Fn() + Send + Sync>>>);

    impl forge_app::standalone::SoundSink for Device {
        fn push(&self, _: &[i16]) {}
        fn queued(&self) -> usize {
            0
        }
        fn period(&self) -> usize {
            512
        }
        fn capacity(&self) -> usize {
            4096
        }
        fn on_drained(&self, drained: Arc<dyn Fn() + Send + Sync>) {
            *self.0.lock().expect("a device") = Some(drained);
        }
    }

    #[test]
    fn a_core_that_closed_is_not_told_of_the_sound() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

        /// What a core keeps until it is closed.
        struct Kept {
            there: AtomicBool,
            told: AtomicU32,
        }
        unsafe extern "C" fn told(ctx: *mut c_void) {
            // SAFETY: the test keeps it for as long as the device.
            let kept = unsafe { &*ctx.cast::<Kept>() };
            for _ in 0..50 {
                assert!(kept.there.load(Ordering::SeqCst), "the core is gone");
                std::hint::spin_loop();
            }
            kept.told.fetch_add(1, Ordering::SeqCst);
        }

        for _ in 0..200 {
            let device = Arc::new(Device::default());
            let sound = HostSound::new(SoundFeed::from_sink(device.clone()));
            let kept = Kept { there: AtomicBool::new(true), told: AtomicU32::new(0) };
            let (ctx, its) = ((&raw const sound).cast_mut().cast(), (&raw const kept).cast_mut());
            // SAFETY: both are here until the device's thread ended.
            unsafe { host_sound_on_drained(ctx, told, its.cast()) };
            let end = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let device = scope.spawn(|| {
                    while !end.load(Ordering::SeqCst) {
                        let drained = device.0.lock().expect("a device").clone();
                        drained.expect("a console")();
                    }
                });
                while kept.told.load(Ordering::SeqCst) == 0 {
                    std::hint::spin_loop();
                }
                // As a console is dropped: then what the core kept is gone.
                sound.close();
                kept.there.store(false, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_micros(200));
                end.store(true, Ordering::SeqCst);
                device.join().expect("the device's thread goes on");
            });
        }
    }
}
