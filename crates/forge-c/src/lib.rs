//! **emuforge's zero-overhead core interface in C** (`include/emuforge.h`), both ways:
//!
//! - **Core side ([`export!`]):** one macro gives an emulator's cdylib the full `emuforge_*` C API,
//!   including zero-copy video presentation (direct mapped CPU buffer or Vulkan external memory),
//!   zero-copy audio, live (`Pace::Own`) core support, rumble, pointer/touch input, game
//!   identification, and embedded integrator assets (controller SVG, layout TOML, and icon PNG).
//! - **Host side ([`host`]):** discovers and dynamically loads `emuforge_*` core libraries at
//!   runtime and wraps each as a standard [`forge_app::standalone::Core`] with zero frame-loop
//!   copies.
//!
//! No panic crosses into C: each exported function catches panics and answers with an error.

pub use forge_app;
use serde::{Deserialize, Serialize};

pub mod ffi;
#[cfg(not(target_family = "wasm"))]
pub mod host;

/// Canonical game identity returned by `emuforge_identify` so front ends need no compile-time
/// dependency on individual emulator crates.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    /// Canonical emuforge game id (the same id used by the emulator's lab and compatibility DB).
    pub id: String,
    /// Optional internal ROM/disc title string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional product code or serial number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Optional region string parsed from the game header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Optional version/revision string parsed from the game header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Number of leading dumper/copier header bytes stripped to produce canonical ROM data
    /// (for example `16` for iNES or `512` for SMC). Front ends can hash `&file[header_skip..]`
    /// to obtain headerless catalog hashes without linking core crates.
    #[serde(default)]
    pub header_skip: usize,
}

/// Core-specific game identification function (`emuforge_identify`).
pub type IdentifyFn = fn(&std::path::Path) -> Result<Identity, String>;

/// Optional static integrator assets and metadata exposed alongside a core via `emuforge_*`.
#[derive(Clone, Copy)]
pub struct Assets {
    /// Canonical system folder id (matching ES-DE / emuforge frontend, e.g. `"nes"`, `"xbox"`).
    pub system_id: &'static str,
    /// Human-readable console name (e.g. `"Nintendo Entertainment System"`).
    pub system_name: &'static str,
    /// Brand-free controller diagram SVG (`assets/controller/<id>-controller.svg`).
    pub controller_svg: Option<&'static str>,
    /// Normalized hotspot and stick layout TOML (`assets/controller/<id>-layout.toml`).
    pub controller_layout: Option<&'static str>,
    /// Emulator icon PNG bytes (`packaging/linux/<id>.png`).
    pub icon_png: Option<&'static [u8]>,
    /// SPDX license expression (e.g. `"MPL-2.0"`, `"GPL-3.0-or-later"`).
    pub license: &'static str,
    /// Repository slug (e.g. `"emuforge/nesemu"`).
    pub repository: &'static str,
    /// Optional core-specific game identifier (strips headers / reads disc headers).
    /// When `None`, `emuforge_identify` falls back to reading the game file and hashing with SHA-1.
    pub identify: Option<IdentifyFn>,
}

impl Assets {
    /// Empty asset bundle used when a core calls `forge_c::export!(CORE)` without assets.
    pub const EMPTY: Self = Self {
        system_id: "",
        system_name: "",
        controller_svg: None,
        controller_layout: None,
        icon_png: None,
        license: "",
        repository: "",
        identify: None,
    };
}

/// **Gives an emulator's library emuforge's C API,** over its core (and optional [`Assets`]):
///
/// ```ignore
/// // Minimal (no embedded controller SVG/icon):
/// forge_c::export!(forge_testcore::CORE);
///
/// // Full (with controller SVG, layout TOML, icon PNG, and custom identify):
/// forge_c::export!(nesemu::CORE, ASSETS);
/// ```
#[macro_export]
macro_rules! export {
    ($core:expr) => {
        $crate::export!($core, $crate::Assets::EMPTY);
    };
    ($core:expr, $assets:expr) => {
        fn __forge_c_core() -> $crate::forge_app::standalone::Core {
            $core
        }

        fn __forge_c_assets() -> $crate::Assets {
            $assets
        }

        /// On Android, forge-app links `android-activity`'s `ANativeActivity_onCreate`, which
        /// references `android_main`. A dynamic core library loaded via `dlopen` has no activity
        /// of its own, so this stub is never called; defining it prevents `dlopen` from failing
        /// with an unresolved `android_main` symbol.
        #[cfg(target_os = "android")]
        #[unsafe(no_mangle)]
        fn android_main(_app: $crate::forge_app::standalone::AndroidApp) {}

        /// The version of the interface (`emuforge.h`).
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_interface() -> u32 {
            $crate::ffi::INTERFACE
        }

        /// What the core is, as JSON.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_hello() -> *const ::std::ffi::c_char {
            $crate::ffi::hello(__forge_c_core, __forge_c_assets)
        }

        /// Brand-free controller SVG, or NULL.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_controller_svg() -> *const ::std::ffi::c_char {
            $crate::ffi::controller_svg(__forge_c_core, __forge_c_assets)
        }

        /// Controller layout TOML, or NULL.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_controller_layout() -> *const ::std::ffi::c_char {
            $crate::ffi::controller_layout(__forge_c_core, __forge_c_assets)
        }

        /// Emulator icon PNG bytes, or NULL.
        ///
        /// # Safety
        /// `size` is null or writable.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_icon_png(size: *mut usize) -> *const u8 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::icon_png(__forge_c_assets, size) }
        }

        /// Identifies a game file and returns canonical identity JSON (free with `emuforge_free`).
        ///
        /// # Safety
        /// `path` is a valid UTF-8 C string.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_identify(
            path: *const ::std::ffi::c_char,
        ) -> *mut ::std::ffi::c_char {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::identify(__forge_c_core, __forge_c_assets, path) }
        }

        /// Identifies a game that the host reads (free with `emuforge_free`).
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_identify_through(
            path: *const ::std::ffi::c_char,
            files: *const $crate::ffi::FilesC,
        ) -> *mut ::std::ffi::c_char {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::identify_through(__forge_c_core, __forge_c_assets, path, files) }
        }

        /// Opens a game.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_open(
            options: *const $crate::ffi::Options,
            error: *mut *mut ::std::ffi::c_char,
        ) -> *mut $crate::ffi::Session {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::open(__forge_c_core, options, error) }
        }

        /// Ends the game.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_close(session: *mut $crate::ffi::Session) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::close(session) }
        }

        /// Session pace (0 = Steps, 1 = Own).
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_pace(session: *mut $crate::ffi::Session) -> u32 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::pace(session) }
        }

        /// Starts or pauses a live (`Pace::Own`) core.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_running(
            session: *mut $crate::ffi::Session,
            running: ::std::ffi::c_int,
        ) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::set_running(session, running) }
        }

        /// Runtime session metadata JSON (free with `emuforge_free`).
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_session_info(
            session: *mut $crate::ffi::Session,
        ) -> *mut ::std::ffi::c_char {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::session_info(session) }
        }

        /// Runs one frame.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_step(
            session: *mut $crate::ffi::Session,
            input: *const $crate::ffi::Input,
            players: usize,
        ) -> ::std::ffi::c_int {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::step(session, input, players) }
        }

        /// Sets mouse / touch / light-gun pointer state.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_pointer(
            session: *mut $crate::ffi::Session,
            x: i32,
            y: i32,
            left: ::std::ffi::c_int,
            right: ::std::ffi::c_int,
            on_screen: ::std::ffi::c_int,
        ) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::set_pointer(session, x, y, left, right, on_screen) }
        }

        /// Sets extra console keys bitmask (`u128` split into low and high 64 bits).
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_keys(
            session: *mut $crate::ffi::Session,
            lo: u64,
            hi: u64,
        ) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::set_keys(session, lo, hi) }
        }

        /// Zero-copy presentation into a host screen callback table.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_present(
            session: *mut $crate::ffi::Session,
            host: *const $crate::ffi::ScreenHostC,
        ) -> ::std::ffi::c_int {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::present(session, host) }
        }

        /// The last picture (CPU fallback).
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_picture(
            session: *mut $crate::ffi::Session,
            width: *mut u32,
            height: *mut u32,
        ) -> *const u8 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::picture(session, width, height) }
        }

        /// Zero-copy lent stereo sound for stepped cores.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_sound(
            session: *mut $crate::ffi::Session,
            frames: *mut usize,
            rate: *mut f64,
        ) -> *const i16 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::sound(session, frames, rate) }
        }

        /// Attaches a zero-copy host audio sink for live cores.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_sound_host(
            session: *mut $crate::ffi::Session,
            host: *const $crate::ffi::SoundHostC,
        ) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::set_sound_host(session, host) }
        }

        /// How many frames a second the game has.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_frame_rate(session: *mut $crate::ffi::Session) -> f64 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::frame_rate(session) }
        }

        /// The picture's aspect ratio when dots are square.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_square(session: *mut $crate::ffi::Session) -> f64 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::square(session) }
        }

        /// Optional console-requested aspect ratio (0.0 when none).
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_preferred_shape(
            session: *mut $crate::ffi::Session,
        ) -> f64 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::preferred_shape(session) }
        }

        /// Which of its system's controllers the game reads now.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_controller(
            session: *mut $crate::ffi::Session,
            name: *mut std::ffi::c_char,
            size: usize,
        ) -> usize {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::controller(session, name, size) }
        }

        /// Which players are plugged in.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_plug(session: *mut $crate::ffi::Session, players: u32) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::plug(session, players) }
        }

        /// Enables or disables console rumble.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_rumble_enabled(
            session: *mut $crate::ffi::Session,
            on: ::std::ffi::c_int,
        ) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::set_rumble_enabled(session, on) }
        }

        /// Reads a player's dual-motor rumble intensities (`0.0..=1.0`).
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_motors(
            session: *mut $crate::ffi::Session,
            player: u32,
            low: *mut f32,
            high: *mut f32,
        ) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::motors(session, player, low, high) }
        }

        /// Sets one of the console's own settings directly by index.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_setting(
            session: *mut $crate::ffi::Session,
            index: u32,
            value: i32,
        ) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::set_setting(session, index, value) }
        }

        /// Whether one of the console's own settings applies to the current game.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_shows_setting(
            session: *mut $crate::ffi::Session,
            index: u32,
        ) -> ::std::ffi::c_int {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::shows_setting(session, index) }
        }

        /// Presses the console's hardware reset button if it has one.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_reset_button(
            session: *mut $crate::ffi::Session,
        ) -> ::std::ffi::c_int {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::reset_button(session) }
        }

        /// The whole state.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_save(
            session: *mut $crate::ffi::Session,
            size: *mut usize,
        ) -> *mut u8 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::save(session, size) }
        }

        /// Goes on from a state.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_load(
            session: *mut $crate::ffi::Session,
            state: *const u8,
            size: usize,
        ) -> ::std::ffi::c_int {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::load(session, state, size) }
        }

        /// Saves a state with optional sidecar files into `files_dir`.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_save_into(
            session: *mut $crate::ffi::Session,
            files_dir: *const ::std::ffi::c_char,
            size: *mut usize,
            files_json: *mut *mut ::std::ffi::c_char,
        ) -> *mut u8 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::save_into(session, files_dir, size, files_json) }
        }

        /// Loads a state with optional sidecar files from `files_dir`.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_load_from(
            session: *mut $crate::ffi::Session,
            state: *const u8,
            size: usize,
            files_dir: *const ::std::ffi::c_char,
        ) -> ::std::ffi::c_int {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::load_from(session, state, size, files_dir) }
        }

        /// Lent pointer to battery/SRM save bytes, or NULL.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_save_data(
            session: *mut $crate::ffi::Session,
            size: *mut usize,
        ) -> *const u8 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::save_data(session, size) }
        }

        /// Imports battery/SRM save bytes into the running console.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_load_save_data(
            session: *mut $crate::ffi::Session,
            data: *const u8,
            size: usize,
        ) -> ::std::ffi::c_int {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::load_save_data(session, data, size) }
        }

        /// Lent pointer to per-port memory card / Controller Pak save bytes, or NULL.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_card_data(
            session: *mut $crate::ffi::Session,
            port: u32,
            size: *mut usize,
        ) -> *const u8 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::card_data(session, port, size) }
        }

        /// A control message, and its answer.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_call(
            session: *mut $crate::ffi::Session,
            call: *const ::std::ffi::c_char,
        ) -> *mut ::std::ffi::c_char {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::call(session, call) }
        }

        /// The next event.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_next_event(
            session: *mut $crate::ffi::Session,
        ) -> *mut ::std::ffi::c_char {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::next_event(session) }
        }

        /// Frees text that a function here gave.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_free(text: *mut ::std::ffi::c_char) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::free(text) }
        }

        /// Frees bytes that `emuforge_save` or `emuforge_save_into` gave.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_free_bytes(bytes: *mut u8, size: usize) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::free_bytes(bytes, size) }
        }
    };
}
