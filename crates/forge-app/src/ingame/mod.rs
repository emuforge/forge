//! **Mini-frontend in-game overlay** shared by all standalone emuforge cores (desktop, macOS,
//! Windows, Android, iOS) and by `wasmemu-ui.wasm` in the browser.
//!
//! Styled after the emuforge frontend's tactical FORGE-01 pause HUD, it drives any running core
//! purely through [`crate::control::Control`] and implements [`crate::shell::GameMenu`] with both
//! GPU display-list rendering (`draw_gpu` / [`crate::ui_gpu::UiFrame`]) and CPU software fallback.

pub mod draw;
pub mod i18n;
pub mod icons;
mod menu;
pub mod scroll;
pub mod settings;

pub use menu::{HostAction, MenuConfig, MiniMenu, Page, TouchMenuMode};
