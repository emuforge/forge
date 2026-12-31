//! What the standalone apps of emuforge's emulators share. It knows no console.
//!
//! **What a player can count on is the same in every app**: the keys, the mouse, the messages,
//! the title and where the menu is. It follows xbemu's app. A new emulator for a stepped
//! console gives [`standalone`] a description of itself and its core, and writes no app.
#![deny(unsafe_code)]

#[cfg(not(target_family = "wasm"))]
pub mod agent;
#[cfg(target_os = "android")]
pub mod android_perf;
#[cfg(not(target_family = "wasm"))]
pub mod audio;
#[cfg(not(target_family = "wasm"))]
pub mod awake;
#[cfg(not(target_family = "wasm"))]
pub mod basics;
pub mod clock;
pub mod control;
#[cfg(all(unix, not(any(target_os = "android", target_os = "macos", target_os = "ios"))))]
pub(crate) mod dbus;
pub mod desktop;
pub mod files;
#[cfg(any(target_os = "android", target_os = "macos"))]
pub mod gpu_picture;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod home_button;
pub mod hotkeys;
#[cfg(any(not(target_family = "wasm"), feature = "ingame"))]
pub mod ingame;
#[cfg(target_os = "ios")]
pub(crate) mod ios_scene;
pub mod library;
#[cfg(not(target_family = "wasm"))]
pub mod libretro;
pub mod locale;
#[cfg(not(target_family = "wasm"))]
pub mod logger;
#[cfg(not(target_family = "wasm"))]
pub mod mic;
pub mod mirror;
pub mod names;
#[cfg(not(target_family = "wasm"))]
pub mod overlay;
#[cfg(not(any(target_os = "android", target_family = "wasm")))]
mod picker;
pub mod picture;
#[cfg_attr(target_family = "wasm", allow(dead_code))]
mod place;
pub mod screen;
pub mod shell;
#[cfg(not(target_family = "wasm"))]
pub mod slots;
pub mod standalone;
/// The size a streamed game is encoded at, and the bitrate it is sent at.
pub mod stream;
pub use standalone::session;
pub mod texts;
pub mod touch_controls;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_family = "wasm")))]
mod ui_gl;
pub mod ui_gpu;
pub mod ui_inspect;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod ui_metal;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_family = "wasm")))]
pub mod video;
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[path = "video_metal.rs"]
pub mod video;
