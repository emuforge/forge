//! **emuforge's core interface in C** (`include/emuforge.h`), for any core: an emulator's library
//! names its core with [`export!`], and has the C functions over forge-app's
//! [`Library`](forge_app::library::Library): a game that its caller steps a frame at a time,
//! with the control messages for everything else. The specification is the harness's
//! `guides/frontends.md`.
//!
//! No panic crosses into C: each function catches one and answers with an error. The functions
//! that [`export!`] defines call those of [`ffi`], which take the core.

pub use forge_app;

pub mod ffi;

/// **Gives an emulator's library emuforge's C API,** over its core: an expression of forge-app's
/// `Core` (`testcore::CORE`, or `n64emu::core()`), evaluated when it is first needed.
///
/// ```ignore
/// forge_c::export!(forge_testcore::CORE);
/// ```
#[macro_export]
macro_rules! export {
    ($core:expr) => {
        fn __forge_c_core() -> $crate::forge_app::standalone::Core {
            $core
        }

        /// The version of the interface (`emuforge.h`).
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_interface() -> u32 {
            $crate::ffi::INTERFACE
        }

        /// What the core is, as JSON.
        #[unsafe(no_mangle)]
        pub extern "C" fn emuforge_hello() -> *const ::std::ffi::c_char {
            $crate::ffi::hello(__forge_c_core)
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

        /// The last picture.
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

        /// The last frame's sound.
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

        /// How many frames a second the game has.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_frame_rate(session: *mut $crate::ffi::Session) -> f64 {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::frame_rate(session) }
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

        /// Which players are plugged in.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_plug(session: *mut $crate::ffi::Session, players: u32) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::plug(session, players) }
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

        /// Frees text that a function gave.
        ///
        /// # Safety
        /// As `emuforge.h` says.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn emuforge_free(text: *mut ::std::ffi::c_char) {
            // SAFETY: the caller keeps to emuforge.h.
            unsafe { $crate::ffi::free(text) }
        }

        /// Frees bytes that `emuforge_save` gave.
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
