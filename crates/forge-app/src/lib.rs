//! What the standalone apps of emuforge's emulators share. It knows no console.
//!
//! **What a player can count on is the same in every app**: the keys, the mouse, the messages,
//! the title and where the menu is. It follows xbemu's app. A new emulator for a stepped
//! console gives [`standalone`] a description of itself and its core, and writes no app.
#![deny(unsafe_code)]

pub mod audio;
pub mod awake;
pub mod basics;
pub mod clock;
pub mod control;
pub mod desktop;
pub mod files;
pub mod library;
pub mod libretro;
pub mod logger;
pub mod overlay;
pub mod screen;
pub mod shell;
pub mod slots;
pub mod standalone;
pub use standalone::session;
pub mod video;
