//! **libretro's interface, as Rust:** the part of `libretro.h` that the adapter and the host use,
//! written from the header (libretro-common, commit `ae22debd425c33fe355ac2e51d9a140d7e8b3fa6`).
//! Its names are the header's without `RETRO_` and `retro_`.
//!
//! The header's licence asks for its notice in every copy of a substantial part of it:
//!
//! ```text
//! Copyright (C) 2010-2024 The RetroArch team
//!
//! Permission is hereby granted, free of charge,
//! to any person obtaining a copy of this software and associated documentation files (the "Software"),
//! to deal in the Software without restriction, including without limitation the rights to
//! use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software,
//! and to permit persons to whom the Software is furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED,
//! INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
//! IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
//! WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
//! ```
#![allow(missing_docs, reason = "the names and their meanings are libretro.h's")]

use std::ffi::{c_char, c_uint, c_void};

pub const API_VERSION: c_uint = 1;

pub const DEVICE_NONE: c_uint = 0;
pub const DEVICE_JOYPAD: c_uint = 1;
pub const DEVICE_MOUSE: c_uint = 2;
pub const DEVICE_LIGHTGUN: c_uint = 4;
pub const DEVICE_ANALOG: c_uint = 5;
pub const DEVICE_POINTER: c_uint = 6;
/// The low bits of a device are its kind; a subclass is above them.
pub const DEVICE_MASK: c_uint = 0xff;

/// The RetroPad's buttons, by their ids.
pub const JOYPAD_B: c_uint = 0;
pub const JOYPAD_Y: c_uint = 1;
pub const JOYPAD_SELECT: c_uint = 2;
pub const JOYPAD_START: c_uint = 3;
pub const JOYPAD_UP: c_uint = 4;
pub const JOYPAD_DOWN: c_uint = 5;
pub const JOYPAD_LEFT: c_uint = 6;
pub const JOYPAD_RIGHT: c_uint = 7;
pub const JOYPAD_A: c_uint = 8;
pub const JOYPAD_X: c_uint = 9;
pub const JOYPAD_L: c_uint = 10;
pub const JOYPAD_R: c_uint = 11;
pub const JOYPAD_L2: c_uint = 12;
pub const JOYPAD_R2: c_uint = 13;
pub const JOYPAD_L3: c_uint = 14;
pub const JOYPAD_R3: c_uint = 15;
/// All of the buttons at once, a bit for each id (GET_INPUT_BITMASKS).
pub const JOYPAD_MASK: c_uint = 256;

pub const ANALOG_LEFT: c_uint = 0;
pub const ANALOG_RIGHT: c_uint = 1;
pub const ANALOG_BUTTON: c_uint = 2;
pub const ANALOG_X: c_uint = 0;
pub const ANALOG_Y: c_uint = 1;

pub const LIGHTGUN_TRIGGER: c_uint = 2;
pub const LIGHTGUN_AUX_A: c_uint = 3;
pub const LIGHTGUN_SCREEN_X: c_uint = 13;
pub const LIGHTGUN_SCREEN_Y: c_uint = 14;
pub const LIGHTGUN_IS_OFFSCREEN: c_uint = 15;

pub const MEMORY_SAVE_RAM: c_uint = 0;
pub const MEMORY_SYSTEM_RAM: c_uint = 2;

pub const ENVIRONMENT_EXPERIMENTAL: c_uint = 0x10000;
pub const ENVIRONMENT_GET_OVERSCAN: c_uint = 2;
pub const ENVIRONMENT_GET_CAN_DUPE: c_uint = 3;
pub const ENVIRONMENT_SET_MESSAGE: c_uint = 6;
pub const ENVIRONMENT_SHUTDOWN: c_uint = 7;
pub const ENVIRONMENT_SET_PERFORMANCE_LEVEL: c_uint = 8;
pub const ENVIRONMENT_GET_SYSTEM_DIRECTORY: c_uint = 9;
pub const ENVIRONMENT_SET_PIXEL_FORMAT: c_uint = 10;
pub const ENVIRONMENT_SET_INPUT_DESCRIPTORS: c_uint = 11;
pub const ENVIRONMENT_SET_HW_RENDER: c_uint = 14;
pub const ENVIRONMENT_GET_VARIABLE: c_uint = 15;
pub const ENVIRONMENT_SET_VARIABLES: c_uint = 16;
pub const ENVIRONMENT_GET_VARIABLE_UPDATE: c_uint = 17;
pub const ENVIRONMENT_SET_SUPPORT_NO_GAME: c_uint = 18;
pub const ENVIRONMENT_GET_LIBRETRO_PATH: c_uint = 19;
pub const ENVIRONMENT_GET_RUMBLE_INTERFACE: c_uint = 23;
pub const ENVIRONMENT_GET_INPUT_DEVICE_CAPABILITIES: c_uint = 24;
pub const ENVIRONMENT_GET_LOG_INTERFACE: c_uint = 27;
pub const ENVIRONMENT_GET_CORE_ASSETS_DIRECTORY: c_uint = 30;
pub const ENVIRONMENT_GET_SAVE_DIRECTORY: c_uint = 31;
pub const ENVIRONMENT_SET_SYSTEM_AV_INFO: c_uint = 32;
pub const ENVIRONMENT_SET_CONTROLLER_INFO: c_uint = 35;
pub const ENVIRONMENT_SET_GEOMETRY: c_uint = 37;
pub const ENVIRONMENT_GET_USERNAME: c_uint = 38;
pub const ENVIRONMENT_GET_LANGUAGE: c_uint = 39;
pub const ENVIRONMENT_SET_SERIALIZATION_QUIRKS: c_uint = 44;
pub const ENVIRONMENT_GET_AUDIO_VIDEO_ENABLE: c_uint = 47 | ENVIRONMENT_EXPERIMENTAL;
pub const ENVIRONMENT_GET_FASTFORWARDING: c_uint = 49 | ENVIRONMENT_EXPERIMENTAL;
pub const ENVIRONMENT_GET_INPUT_BITMASKS: c_uint = 51 | ENVIRONMENT_EXPERIMENTAL;
pub const ENVIRONMENT_GET_CORE_OPTIONS_VERSION: c_uint = 52;
pub const ENVIRONMENT_SET_CORE_OPTIONS: c_uint = 53;
pub const ENVIRONMENT_SET_CORE_OPTIONS_INTL: c_uint = 54;
pub const ENVIRONMENT_SET_CORE_OPTIONS_DISPLAY: c_uint = 55;
pub const ENVIRONMENT_GET_MESSAGE_INTERFACE_VERSION: c_uint = 59;
pub const ENVIRONMENT_SET_MESSAGE_EXT: c_uint = 60;
pub const ENVIRONMENT_GET_INPUT_MAX_USERS: c_uint = 61;
pub const ENVIRONMENT_SET_CONTENT_INFO_OVERRIDE: c_uint = 65;
pub const ENVIRONMENT_GET_GAME_INFO_EXT: c_uint = 66;
pub const ENVIRONMENT_SET_CORE_OPTIONS_V2: c_uint = 67;
pub const ENVIRONMENT_SET_CORE_OPTIONS_V2_INTL: c_uint = 68;
pub const ENVIRONMENT_SET_CORE_OPTIONS_UPDATE_DISPLAY_CALLBACK: c_uint = 69;
pub const ENVIRONMENT_SET_VARIABLE: c_uint = 70;
pub const ENVIRONMENT_SET_NETPACKET_INTERFACE: c_uint = 78;

pub const NETPACKET_RELIABLE: c_uint = 1 << 0;
pub const NETPACKET_BROADCAST: u16 = 0xFFFF;

pub const SERIALIZATION_QUIRK_CORE_VARIABLE_SIZE: u64 = 1 << 2;

pub const PIXEL_FORMAT_0RGB1555: c_uint = 0;
pub const PIXEL_FORMAT_XRGB8888: c_uint = 1;
pub const PIXEL_FORMAT_RGB565: c_uint = 2;

pub const LOG_DEBUG: c_uint = 0;
pub const LOG_INFO: c_uint = 1;
pub const LOG_WARN: c_uint = 2;
pub const LOG_ERROR: c_uint = 3;

pub const RUMBLE_STRONG: c_uint = 0;
pub const RUMBLE_WEAK: c_uint = 1;

pub const NUM_CORE_OPTION_VALUES_MAX: usize = 128;

#[repr(C)]
pub struct SystemInfo {
    pub library_name: *const c_char,
    pub library_version: *const c_char,
    pub valid_extensions: *const c_char,
    pub need_fullpath: bool,
    pub block_extract: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GameGeometry {
    pub base_width: c_uint,
    pub base_height: c_uint,
    pub max_width: c_uint,
    pub max_height: c_uint,
    pub aspect_ratio: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SystemTiming {
    pub fps: f64,
    pub sample_rate: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SystemAvInfo {
    pub geometry: GameGeometry,
    pub timing: SystemTiming,
}

#[repr(C)]
pub struct GameInfo {
    pub path: *const c_char,
    pub data: *const c_void,
    pub size: usize,
    pub meta: *const c_char,
}

#[repr(C)]
pub struct Variable {
    pub key: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CoreOptionValue {
    pub value: *const c_char,
    pub label: *const c_char,
}

/// A core option of version 1 (`retro_core_option_definition`).
#[repr(C)]
pub struct CoreOptionDefinition {
    pub key: *const c_char,
    pub desc: *const c_char,
    pub info: *const c_char,
    pub values: [CoreOptionValue; NUM_CORE_OPTION_VALUES_MAX],
    pub default_value: *const c_char,
}

#[repr(C)]
pub struct CoreOptionsIntl {
    pub us: *const CoreOptionDefinition,
    pub local: *const CoreOptionDefinition,
}

#[repr(C)]
pub struct CoreOptionV2Category {
    pub key: *const c_char,
    pub desc: *const c_char,
    pub info: *const c_char,
}

#[repr(C)]
pub struct CoreOptionV2Definition {
    pub key: *const c_char,
    pub desc: *const c_char,
    pub desc_categorized: *const c_char,
    pub info: *const c_char,
    pub info_categorized: *const c_char,
    pub category_key: *const c_char,
    pub values: [CoreOptionValue; NUM_CORE_OPTION_VALUES_MAX],
    pub default_value: *const c_char,
}

#[repr(C)]
pub struct CoreOptionsV2 {
    pub categories: *const CoreOptionV2Category,
    pub definitions: *const CoreOptionV2Definition,
}

#[repr(C)]
pub struct CoreOptionsV2Intl {
    pub us: *const CoreOptionsV2,
    pub local: *const CoreOptionsV2,
}

#[repr(C)]
pub struct CoreOptionDisplay {
    pub key: *const c_char,
    pub visible: bool,
}

#[repr(C)]
pub struct InputDescriptor {
    pub port: c_uint,
    pub device: c_uint,
    pub index: c_uint,
    pub id: c_uint,
    pub description: *const c_char,
}

#[repr(C)]
pub struct ControllerDescription {
    pub desc: *const c_char,
    pub id: c_uint,
}

#[repr(C)]
pub struct ControllerInfo {
    pub types: *const ControllerDescription,
    pub num_types: c_uint,
}

#[repr(C)]
pub struct Message {
    pub msg: *const c_char,
    pub frames: c_uint,
}

/// The front end's log, which takes a `printf` format and its arguments.
pub type LogPrintf = unsafe extern "C" fn(level: c_uint, fmt: *const c_char, ...);

#[repr(C)]
pub struct LogCallback {
    pub log: Option<LogPrintf>,
}

pub type SetRumbleState = unsafe extern "C" fn(port: c_uint, effect: c_uint, strength: u16) -> bool;

#[repr(C)]
pub struct RumbleInterface {
    pub set_rumble_state: Option<SetRumbleState>,
}

pub type Environment = unsafe extern "C" fn(cmd: c_uint, data: *mut c_void) -> bool;
pub type VideoRefresh =
    unsafe extern "C" fn(data: *const c_void, width: c_uint, height: c_uint, pitch: usize);
pub type AudioSample = unsafe extern "C" fn(left: i16, right: i16);
pub type AudioSampleBatch = unsafe extern "C" fn(data: *const i16, frames: usize) -> usize;
pub type InputPoll = unsafe extern "C" fn();
pub type InputState =
    unsafe extern "C" fn(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16;

pub type NetpacketSend =
    unsafe extern "C" fn(flags: c_uint, buf: *const c_void, len: usize, client_id: u16);
pub type NetpacketPollReceive = unsafe extern "C" fn();

#[repr(C)]
pub struct NetpacketCallback {
    pub start:
        Option<unsafe extern "C" fn(u16, Option<NetpacketSend>, Option<NetpacketPollReceive>)>,
    pub receive: Option<unsafe extern "C" fn(*const c_void, usize, u16)>,
    pub stop: Option<unsafe extern "C" fn()>,
    pub poll: Option<unsafe extern "C" fn()>,
    pub connected: Option<unsafe extern "C" fn(u16) -> bool>,
    pub disconnected: Option<unsafe extern "C" fn(u16)>,
    pub protocol_version: *const c_char,
}
