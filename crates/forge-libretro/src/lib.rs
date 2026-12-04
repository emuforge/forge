//! **libretro, both ways.** libretro is one adapter on emuforge's interface, the same for every
//! core, and never underneath it ([cores and front
//! ends](https://github.com/emuforge/harness/blob/main/guides/frontends.md#libretro-an-adapter)).
//!
//! - **A core of ours as a libretro core** ([`adapter`]): an emulator's libretro crate names its
//!   core with [`export!`], and its library has libretro's functions over forge-app's
//!   [`Console`](forge_app::standalone::Console). Its `--install-libretro DIR` puts it where a
//!   libretro front end looks, with its `.info` ([`info`]).
//! - **A libretro core played as one of ours** ([`host`]): a front end loads a `*_libretro`
//!   library and its `.info`, and gets a [`Core`](forge_app::standalone::Core) that forge-app
//!   plays like any other. This is for the desktop: Android and iOS do not run code that was
//!   loaded from storage.
//!
//! [`sys`] has libretro's types and numbers, from `libretro.h` (MIT, The RetroArch team).

pub use forge_app;

pub mod adapter;
pub mod host;
pub mod info;
pub mod sys;

/// The RetroPad's buttons by their libretro ids, and where each is on the standard pad. The
/// RetroPad is named by position as the standard pad is: B is at the bottom, A on the right.
pub const RETROPAD: [(std::ffi::c_uint, &str); 16] = [
    (sys::JOYPAD_B, "south"),
    (sys::JOYPAD_Y, "west"),
    (sys::JOYPAD_SELECT, "select"),
    (sys::JOYPAD_START, "start"),
    (sys::JOYPAD_UP, "up"),
    (sys::JOYPAD_DOWN, "down"),
    (sys::JOYPAD_LEFT, "left"),
    (sys::JOYPAD_RIGHT, "right"),
    (sys::JOYPAD_A, "east"),
    (sys::JOYPAD_X, "north"),
    (sys::JOYPAD_L, "l1"),
    (sys::JOYPAD_R, "r1"),
    (sys::JOYPAD_L2, "l2"),
    (sys::JOYPAD_R2, "r2"),
    (sys::JOYPAD_L3, "l3"),
    (sys::JOYPAD_R3, "r3"),
];

/// **Makes an emulator's library a libretro core:** its libretro crate (`apps/<name>-libretro`)
/// is this line and nothing else. It defines libretro's functions over the core, which is an
/// expression of forge-app's `Core` (`nesemu::CORE`, or `n64emu::core()`), evaluated when the
/// front end first asks for something.
///
/// ```ignore
/// forge_libretro::export!(nesemu::CORE);
/// ```
#[macro_export]
macro_rules! export {
    ($core:expr) => {
        fn __forge_libretro_core() -> $crate::forge_app::standalone::Core {
            $core
        }

        /// On Android, forge-app's activity code calls `android_main`, which an app defines. A
        /// library that another program loads has no activity, so this one is never called; but
        /// Android loads a library only when every name in it is found. (A library with both
        /// this and forge-c's API would have two: forge-app should then leave its activity out
        /// of libraries, behind a feature.)
        #[cfg(target_os = "android")]
        #[unsafe(no_mangle)]
        fn android_main(_app: $crate::forge_app::standalone::AndroidApp) {}

        /// libretro's `retro_api_version`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_api_version() -> ::std::ffi::c_uint {
            $crate::sys::API_VERSION
        }

        /// libretro's `retro_set_environment`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_set_environment(callback: Option<$crate::sys::Environment>) {
            $crate::adapter::set_environment(__forge_libretro_core, callback)
        }

        /// libretro's `retro_set_video_refresh`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_set_video_refresh(callback: Option<$crate::sys::VideoRefresh>) {
            $crate::adapter::set_video(callback)
        }

        /// libretro's `retro_set_audio_sample`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_set_audio_sample(callback: Option<$crate::sys::AudioSample>) {
            $crate::adapter::set_audio_sample(callback)
        }

        /// libretro's `retro_set_audio_sample_batch`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_set_audio_sample_batch(
            callback: Option<$crate::sys::AudioSampleBatch>,
        ) {
            $crate::adapter::set_audio(callback)
        }

        /// libretro's `retro_set_input_poll`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_set_input_poll(callback: Option<$crate::sys::InputPoll>) {
            $crate::adapter::set_poll(callback)
        }

        /// libretro's `retro_set_input_state`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_set_input_state(callback: Option<$crate::sys::InputState>) {
            $crate::adapter::set_input(callback)
        }

        /// libretro's `retro_init`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_init() {
            $crate::adapter::init(__forge_libretro_core)
        }

        /// libretro's `retro_deinit`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_deinit() {
            $crate::adapter::deinit()
        }

        /// libretro's `retro_get_system_info`.
        ///
        /// # Safety
        /// `info` is null, or the front end's to write.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn retro_get_system_info(info: *mut $crate::sys::SystemInfo) {
            // SAFETY: as the caller promises.
            unsafe { $crate::adapter::system_info(__forge_libretro_core, info) }
        }

        /// libretro's `retro_get_system_av_info`.
        ///
        /// # Safety
        /// `info` is null, or the front end's to write.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn retro_get_system_av_info(info: *mut $crate::sys::SystemAvInfo) {
            // SAFETY: as the caller promises.
            unsafe { $crate::adapter::av_info(info) }
        }

        /// libretro's `retro_set_controller_port_device`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_set_controller_port_device(
            port: ::std::ffi::c_uint,
            device: ::std::ffi::c_uint,
        ) {
            $crate::adapter::port_device(port, device)
        }

        /// libretro's `retro_reset`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_reset() {
            $crate::adapter::reset()
        }

        /// libretro's `retro_run`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_run() {
            $crate::adapter::run()
        }

        /// libretro's `retro_serialize_size`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_serialize_size() -> usize {
            $crate::adapter::serialize_size()
        }

        /// libretro's `retro_serialize`.
        ///
        /// # Safety
        /// `data` has `size` bytes for the core to write.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn retro_serialize(
            data: *mut ::std::ffi::c_void,
            size: usize,
        ) -> bool {
            // SAFETY: as the caller promises.
            unsafe { $crate::adapter::serialize(data, size) }
        }

        /// libretro's `retro_unserialize`.
        ///
        /// # Safety
        /// `data` has `size` bytes to read.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn retro_unserialize(
            data: *const ::std::ffi::c_void,
            size: usize,
        ) -> bool {
            // SAFETY: as the caller promises.
            unsafe { $crate::adapter::unserialize(data, size) }
        }

        /// libretro's `retro_cheat_reset`: cheats are an extra, and not the core's.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_cheat_reset() {}

        /// libretro's `retro_cheat_set`: cheats are an extra, and not the core's.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_cheat_set(
            _index: ::std::ffi::c_uint,
            _enabled: bool,
            _code: *const ::std::ffi::c_char,
        ) {
        }

        /// libretro's `retro_load_game`.
        ///
        /// # Safety
        /// `game` is null, or libretro's game, whose strings and data last for the call.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn retro_load_game(game: *const $crate::sys::GameInfo) -> bool {
            // SAFETY: as the caller promises.
            unsafe { $crate::adapter::load_game(__forge_libretro_core, game) }
        }

        /// libretro's `retro_load_game_special`: there are no special kinds of game.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_load_game_special(
            _kind: ::std::ffi::c_uint,
            _games: *const $crate::sys::GameInfo,
            _count: usize,
        ) -> bool {
            false
        }

        /// libretro's `retro_unload_game`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_unload_game() {
            $crate::adapter::unload_game()
        }

        /// libretro's `retro_get_region`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_get_region() -> ::std::ffi::c_uint {
            $crate::adapter::region()
        }

        /// libretro's `retro_get_memory_data`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_get_memory_data(id: ::std::ffi::c_uint) -> *mut ::std::ffi::c_void {
            $crate::adapter::memory_data(id)
        }

        /// libretro's `retro_get_memory_size`.
        #[unsafe(no_mangle)]
        pub extern "C" fn retro_get_memory_size(id: ::std::ffi::c_uint) -> usize {
            $crate::adapter::memory_size(id)
        }
    };
}
