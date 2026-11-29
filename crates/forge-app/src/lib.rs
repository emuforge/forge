//! What the standalone apps of emuforge's emulators share. It knows no console.
//!
//! **What a player can count on is the same in every app**: the keys, the mouse, the messages,
//! the title and where the menu is. It follows xbemu's app. A new app uses this, and does not
//! write its own.
#![deny(unsafe_code)]

pub mod audio;
pub mod basics;
pub mod files;
pub mod logger;
pub mod overlay;
pub mod slots;
pub mod video;
