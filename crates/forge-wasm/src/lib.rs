//! **emuforge's core interface for WebAssembly:** one macro ([`export!`]) gives any stepped
//! emulator core a standalone `wasm32-unknown-unknown` module with zero host imports, exposing
//! `emuforge_hello` (self-describing buttons, settings, files and capabilities as JSON),
//! `emuforge_call` (live settings, reset, memory read/write and info), zero-copy RGBA pictures,
//! interleaved stereo 16-bit audio, savestates and battery save RAM.
//!
//! Front ends in JavaScript or TypeScript load the resulting `.wasm` through `js/emuforge-wasm.mjs`
//! (zero dependencies, no Emscripten, no `wasm-bindgen`).

pub use forge_app;

pub mod abi;

/// **Gives an emulator's WebAssembly crate emuforge's Wasm ABI,** over its core: an expression of
/// forge-app's `Core` (`nesemu::CORE`, or `forge_testcore::CORE`), evaluated when first needed.
///
/// ```ignore
/// forge_wasm::export!(nesemu::CORE);
/// ```
#[macro_export]
macro_rules! export {
    ($core:expr) => {
        fn __forge_wasm_core() -> $crate::forge_app::standalone::Core {
            $core
        }

        /// The version of the emuforge interface (`0x0000_0001` for `0.1`).
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_interface() -> u32 {
            $crate::abi::INTERFACE
        }

        /// Allocates `len` bytes in Wasm linear memory for passing ROMs, JSON or states from the
        /// host. Free with `emuforge_dealloc`.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_alloc(len: usize) -> *mut u8 {
            $crate::abi::alloc(len)
        }

        /// Frees memory previously returned by `emuforge_alloc`.
        ///
        /// # Safety
        /// `ptr` must have been returned by `emuforge_alloc` with the same `len`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_dealloc(ptr: *mut u8, len: usize) {
            // SAFETY: caller upholds the `emuforge_alloc` / `emuforge_dealloc` contract.
            unsafe { $crate::abi::dealloc(ptr, len) }
        }

        /// Sets the host's local wall-clock time (whole seconds since 1970-01-01 00:00:00, without
        /// a time zone) before opening a game with a real-time clock.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_set_time(seconds: u64) {
            $crate::abi::set_time(seconds)
        }

        /// Mounts a named companion file (such as MSU-1 `.msu`/`.pcm`, MD+, HDNes packs, `.pal`,
        /// or `.ovr`) in memory so subsequent `emuforge_open` sessions can read it via
        /// `Start::companion`. Replaces any previously mounted file with the same name.
        ///
        /// # Safety
        /// Each `(ptr, len)` pair with `len > 0` must point to valid readable bytes in Wasm memory.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_mount_file(
            name_ptr: *const u8,
            name_len: usize,
            data_ptr: *const u8,
            data_len: usize,
        ) {
            // SAFETY: caller guarantees valid readable slices for all non-empty inputs.
            unsafe { $crate::abi::mount_file(name_ptr, name_len, data_ptr, data_len) }
        }

        /// Clears all companion files previously mounted via `emuforge_mount_file`.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_clear_mounts() {
            $crate::abi::clear_mounts()
        }

        /// Pointer to UTF-8 JSON describing the core (`hello`: name, version, commit, files,
        /// buttons, settings, calls and events). Needs no game.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_hello_ptr() -> *const u8 {
            $crate::abi::hello_ptr(__forge_wasm_core)
        }

        /// Byte length of the JSON buffer returned by `emuforge_hello_ptr`.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_hello_len() -> usize {
            $crate::abi::hello_len(__forge_wasm_core)
        }

        /// Pointer to the UTF-8 error JSON from the most recent failed call.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_last_error_ptr() -> *const u8 {
            $crate::abi::last_error_ptr()
        }

        /// Byte length of the error JSON from `emuforge_last_error_ptr`.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_last_error_len() -> usize {
            $crate::abi::last_error_len()
        }

        /// Opens a game from bytes in Wasm memory (`.zip` archives are unpacked automatically).
        /// Returns an opaque session handle, or null on error (`emuforge_last_error_*`).
        ///
        /// # Safety
        /// Each `(ptr, len)` pair with `len > 0` must point to valid readable bytes in Wasm memory.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_open(
            rom_ptr: *const u8,
            rom_len: usize,
            name_ptr: *const u8,
            name_len: usize,
            settings_ptr: *const u8,
            settings_len: usize,
        ) -> *mut $crate::abi::Session {
            // SAFETY: caller guarantees valid readable slices for all non-empty inputs.
            unsafe {
                $crate::abi::open(
                    __forge_wasm_core,
                    rom_ptr,
                    rom_len,
                    name_ptr,
                    name_len,
                    settings_ptr,
                    settings_len,
                )
            }
        }

        /// Opens a game from files that the host reads as they are needed: `files` is a JSON list of
        /// `{"name", "size", "file"}`, `read` the place of the host's function
        /// ([`Reader`]($crate::abi::Reader)) in the module's function table, and `name` the game's
        /// own file. Returns a session handle, or null on error (`emuforge_last_error_*`).
        ///
        /// # Safety
        /// Each `(ptr, len)` pair with `len > 0` must point to valid readable bytes, and `read` be
        /// the place of a function of that type.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_open_files(
            files_ptr: *const u8,
            files_len: usize,
            read: $crate::abi::Reader,
            name_ptr: *const u8,
            name_len: usize,
            settings_ptr: *const u8,
            settings_len: usize,
        ) -> *mut $crate::abi::Session {
            // SAFETY: caller guarantees valid inputs.
            unsafe {
                $crate::abi::open_files(
                    __forge_wasm_core,
                    (files_ptr, files_len),
                    read,
                    (name_ptr, name_len),
                    (settings_ptr, settings_len),
                )
            }
        }

        /// Puts another disc in while the game runs, from files as for `emuforge_open_files`.
        /// Returns `0` on success, `-1` if the core does not change discs or cannot read it.
        ///
        /// # Safety
        /// `session` must be live, and the rest as for `emuforge_open_files`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_insert_disc_files(
            session: *mut $crate::abi::Session,
            files_ptr: *const u8,
            files_len: usize,
            read: $crate::abi::Reader,
            name_ptr: *const u8,
            name_len: usize,
        ) -> i32 {
            // SAFETY: caller guarantees valid inputs.
            unsafe {
                $crate::abi::insert_disc_files(
                    session,
                    (files_ptr, files_len),
                    read,
                    (name_ptr, name_len),
                )
            }
        }

        /// Closes a session and frees its memory.
        ///
        /// # Safety
        /// `session` must be null or a handle returned by `emuforge_open` and not yet closed.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_close(session: *mut $crate::abi::Session) {
            // SAFETY: caller guarantees `session` is valid and closed at most once.
            unsafe { $crate::abi::close(session) }
        }

        /// Sets one player's buttons (bitmask in `hello.buttons` order) and up to four axes
        /// (`-32767..=32767`, up and right positive) for subsequent frames.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_input(
            session: *mut $crate::abi::Session,
            player: u32,
            buttons: u32,
            ax0: i32,
            ax1: i32,
            ax2: i32,
            ax3: i32,
        ) {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::set_input(session, player, buttons, ax0, ax1, ax2, ax3) }
        }

        /// How far one player's two triggers (`l2` and `r2`) are pressed, from 0 to 255, for a game
        /// that reads that, such as a pedal. It holds until it is set again.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_triggers(
            session: *mut $crate::abi::Session,
            player: u32,
            left: u32,
            right: u32,
        ) {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::set_triggers(session, player, left, right) }
        }

        /// Sets mouse / light-gun / paddle pointer coordinates in picture pixels and two buttons.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_pointer(
            session: *mut $crate::abi::Session,
            valid: u32,
            x: i32,
            y: i32,
            left: u32,
            right: u32,
        ) {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::set_pointer(session, valid, x, y, left, right) }
        }

        /// Tells the core which players are plugged in (bit `n` for player `n + 1`).
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_plug(session: *mut $crate::abi::Session, players: u32) {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::plug(session, players) }
        }

        /// Runs one frame using the inputs set via `emuforge_set_input`. Returns `0` on success,
        /// `-1` if the game stopped with an error.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_step(session: *mut $crate::abi::Session) -> i32 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::step(session) }
        }

        /// Pointer to the latest frame's RGBA8888 pixels (`width * height * 4` bytes).
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_picture_ptr(
            session: *mut $crate::abi::Session,
        ) -> *const u8 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::picture_ptr(session) }
        }

        /// Width of the latest picture in pixels.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_picture_width(session: *mut $crate::abi::Session) -> u32 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::picture_width(session) }
        }

        /// Height of the latest picture in pixels.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_picture_height(
            session: *mut $crate::abi::Session,
        ) -> u32 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::picture_height(session) }
        }

        /// Sets the 4-byte GPU command-packet formats accepted by the host (`count * 4` bytes at
        /// `ptr`). Passing `count == 0` disables GPU packets and reverts to CPU RGBA8888 pixels.
        /// Returns `0` on success, `-1` on error.
        ///
        /// # Safety
        /// `session` must be live and `(ptr, count * 4)` must point to valid readable bytes when
        /// `count > 0`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_gpu_formats(
            session: *mut $crate::abi::Session,
            ptr: *const u8,
            count: usize,
        ) -> i32 {
            // SAFETY: caller guarantees `session` and `(ptr, count * 4)` are valid.
            unsafe { $crate::abi::set_gpu_formats(session, ptr, count) }
        }

        /// Sets the host's physical viewport dimensions `(width, height)` for resolution-independent
        /// renderers (`0` clears it).
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_set_viewport(
            session: *mut $crate::abi::Session,
            width: u32,
            height: u32,
        ) {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::set_viewport(session, width, height) }
        }

        /// Little-endian FourCC format tag of the latest binary GPU command packet, or `0` when
        /// the latest frame produced CPU RGBA8888 pixels.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_gpu_packet_format(
            session: *mut $crate::abi::Session,
        ) -> u32 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::gpu_packet_format(session) }
        }

        /// Pointer to the latest binary GPU command packet in Wasm linear memory, or null when none.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_gpu_packet_ptr(
            session: *mut $crate::abi::Session,
        ) -> *const u8 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::gpu_packet_ptr(session) }
        }

        /// Byte length of the latest binary GPU command packet (`0` when none).
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_gpu_packet_len(
            session: *mut $crate::abi::Session,
        ) -> usize {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::gpu_packet_len(session) }
        }

        /// Delivers an optional asynchronous binary feedback payload from the host GPU renderer
        /// (such as a 1x downsampled framebuffer readback for CPU-readback effects).
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`, and `(ptr, len)` must
        /// point to valid readable bytes when `len > 0`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_gpu_feedback(
            session: *mut $crate::abi::Session,
            format: u32,
            ptr: *const u8,
            len: usize,
        ) {
            // SAFETY: caller guarantees `session` is live and `(ptr, len)` is readable.
            unsafe { $crate::abi::gpu_feedback(session, format, ptr, len) }
        }

        /// Display aspect ratio (`width / height`), such as `4/3` for TV consoles or native ratio
        /// for handhelds.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_aspect(session: *mut $crate::abi::Session) -> f64 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::aspect(session) }
        }

        /// Exact console frame rate in frames per second.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_frame_rate(session: *mut $crate::abi::Session) -> f64 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::frame_rate(session) }
        }

        /// Pointer to the latest frame's interleaved stereo `i16` samples (`frames * 2` values).
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_sound_ptr(
            session: *mut $crate::abi::Session,
        ) -> *const i16 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::sound_ptr(session) }
        }

        /// Number of stereo sample pairs produced in the latest frame.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_sound_frames(
            session: *mut $crate::abi::Session,
        ) -> usize {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::sound_frames(session) }
        }

        /// Sound sample rate in stereo frames per second.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_sound_rate(session: *mut $crate::abi::Session) -> f64 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::sound_rate(session) }
        }

        /// Captures a savestate into the session's buffer and returns its byte length (`0` on
        /// error). Read bytes from `emuforge_save_ptr`.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_save(session: *mut $crate::abi::Session) -> usize {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::save(session) }
        }

        /// Pointer to the bytes captured by the most recent `emuforge_save`.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_save_ptr(
            session: *mut $crate::abi::Session,
        ) -> *const u8 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::save_ptr(session) }
        }

        /// Restores a savestate previously captured by `emuforge_save`. Returns `0` on success,
        /// `-1` on error (leaving the running state unchanged).
        ///
        /// # Safety
        /// `session` must be live and `(ptr, len)` must point to valid readable bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_load(
            session: *mut $crate::abi::Session,
            ptr: *const u8,
            len: usize,
        ) -> i32 {
            // SAFETY: caller guarantees `session` and `(ptr, len)` are valid.
            unsafe { $crate::abi::load(session, ptr, len) }
        }

        /// Pointer to battery-backed save RAM, or null when the game has none.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_save_data_ptr(
            session: *mut $crate::abi::Session,
        ) -> *const u8 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::save_data_ptr(session) }
        }

        /// Byte length of battery-backed save RAM (`0` when the game has none).
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_save_data_len(
            session: *mut $crate::abi::Session,
        ) -> usize {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::save_data_len(session) }
        }

        /// Loads battery-backed save RAM into the running game. Returns `0` on success, `-1` if
        /// the game has no battery save or the length does not match.
        ///
        /// # Safety
        /// `session` must be live and `(ptr, len)` must point to valid readable bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_load_save_data(
            session: *mut $crate::abi::Session,
            ptr: *const u8,
            len: usize,
        ) -> i32 {
            // SAFETY: caller guarantees `session` and `(ptr, len)` are valid.
            unsafe { $crate::abi::load_save_data(session, ptr, len) }
        }

        /// Puts another disc in while the game runs: the bytes of a `.chd`. Returns `0` on
        /// success, `-1` if the core does not change discs or cannot read it.
        ///
        /// # Safety
        /// `session` must be live and `(ptr, len)` must point to valid readable bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_insert_disc(
            session: *mut $crate::abi::Session,
            ptr: *const u8,
            len: usize,
        ) -> i32 {
            // SAFETY: caller guarantees `session` and `(ptr, len)` are valid.
            unsafe { $crate::abi::insert_disc(session, ptr, len) }
        }

        /// Returns `1` if battery-backed save RAM changed since the last check or load, clearing
        /// the dirty flag; otherwise `0`.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_save_data_dirty(
            session: *mut $crate::abi::Session,
        ) -> u32 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::save_data_dirty(session) }
        }

        /// Pointer to per-port memory card / Controller Pak data (`port` in `0..4`), or null.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_card_ptr(
            session: *mut $crate::abi::Session,
            port: u32,
        ) -> *const u8 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::card_ptr(session, port) }
        }

        /// Byte length of per-port memory card / Controller Pak data (`0` when absent).
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_card_len(
            session: *mut $crate::abi::Session,
            port: u32,
        ) -> usize {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::card_len(session, port) }
        }

        /// Loads per-port memory card / Controller Pak bytes into `port` (`0..4`). Returns `0` on
        /// success, `-1` on failure.
        ///
        /// # Safety
        /// `session` must be live and `(ptr, len)` must point to valid readable bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_load_card(
            session: *mut $crate::abi::Session,
            port: u32,
            ptr: *const u8,
            len: usize,
        ) -> i32 {
            // SAFETY: caller guarantees `session` and `(ptr, len)` are valid.
            unsafe { $crate::abi::load_card(session, port, ptr, len) }
        }

        /// Returns `1` if `port`'s memory card / Controller Pak changed since the last check or
        /// load, clearing the dirty flag; otherwise `0`.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_card_dirty(
            session: *mut $crate::abi::Session,
            port: u32,
        ) -> u32 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::card_dirty(session, port) }
        }

        /// Executes one JSON control call (such as `{"call":"settings"}` or
        /// `{"call":"set","setting":"region","value":"PAL"}`). Returns the byte length of the JSON
        /// answer readable from `emuforge_call_ptr`.
        ///
        /// # Safety
        /// `session` must be live and `(ptr, len)` must point to valid UTF-8 bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_call(
            session: *mut $crate::abi::Session,
            ptr: *const u8,
            len: usize,
        ) -> usize {
            // SAFETY: caller guarantees `session` and `(ptr, len)` are valid.
            unsafe { $crate::abi::call(session, ptr, len) }
        }

        /// Pointer to the UTF-8 JSON answer produced by the most recent `emuforge_call`.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_call_ptr(
            session: *mut $crate::abi::Session,
        ) -> *const u8 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::call_ptr(session) }
        }

        /// Pops the next queued JSON event into the session's event buffer and returns its byte
        /// length (`0` when no events are queued). Read bytes from `emuforge_event_ptr`.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_next_event(session: *mut $crate::abi::Session) -> usize {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::next_event(session) }
        }

        /// Pointer to the UTF-8 JSON event produced by the most recent `emuforge_next_event`.
        ///
        /// # Safety
        /// `session` must be a live handle returned by `emuforge_open`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_event_ptr(
            session: *mut $crate::abi::Session,
        ) -> *const u8 {
            // SAFETY: caller guarantees `session` is live.
            unsafe { $crate::abi::event_ptr(session) }
        }
    };
}
