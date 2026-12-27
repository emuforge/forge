//! **Shared per-system touch controller layouts, adaptive Overlay/Bezel viewport solver,
//! multi-touch input state, coordinate map persistence, and RGBA renderer.**
//!
//! Used directly by both:
//! - Android in-game runtime (`standalone::android`) to position the game viewport in Bezel mode,
//!   draw live touch controls via `Video::set_overlay`, and feed multi-touch inputs into
//!   `Controls::gamepad_tuned` via [`PadRead`]; and
//! - `frontend`'s mobile Controller Setup menu to preview and drag-reposition controls per system
//!   and per orientation with 100% WYSIWYG parity.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::names::{PadAxis, PadButton, PadRead};

/// Visual presentation mode for on-screen touch controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TouchMode {
    /// Translucent controls painted directly over the full-size game screen (no solid backdrop).
    #[default]
    Overlay,
    /// Solid console-themed controller bezel: bottom deck in portrait, left/right rails in
    /// landscape, adapting the game viewport cleanly to avoid overlapping controls.
    Bezel,
}

impl TouchMode {
    /// Human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Overlay => "Overlay",
            Self::Bezel => "Bezel",
        }
    }

    /// Key written to coordinate map files.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Overlay => "overlay",
            Self::Bezel => "bezel",
        }
    }

    /// Parses `"overlay"` or `"bezel"`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "overlay" => Some(Self::Overlay),
            "bezel" | "solid" | "framed" => Some(Self::Bezel),
            _ => None,
        }
    }
}

/// Screen orientation for per-orientation coordinate maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchOrientation {
    /// Taller than wide (`height >= width`).
    Portrait,
    /// Wider than tall (`width > height`).
    Landscape,
}

impl TouchOrientation {
    /// Human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Portrait => "Portrait",
            Self::Landscape => "Landscape",
        }
    }

    /// Prefix used in coordinate map files.
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Portrait => "portrait",
            Self::Landscape => "landscape",
        }
    }
}

/// Which standard analog stick a virtual touch stick drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StickId {
    /// Standard left stick (`left_x` / `left_y`).
    Left,
    /// Standard right stick (`right_x` / `right_y`).
    Right,
}

/// Visual shape and logical input target of one touch control element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    /// 8-way directional cross emitting `DPadUp`/`Down`/`Left`/`Right`.
    Dpad,
    /// Draggable analog stick emitting `LeftStickX/Y` or `RightStickX/Y`.
    Stick {
        /// Which standard pad stick it drives.
        stick: StickId,
        /// Octagonal gate (N64) vs circular gate.
        octagonal: bool,
    },
    /// Round face button (e.g. A, B, X, Y, C-buttons).
    Circle {
        /// Short label drawn inside the cap.
        label: &'static str,
        /// Standard pad button emitted while pressed.
        button: PadButton,
        /// Optional directional stick axis emitted instead of a digital button (e.g. N64 C-buttons).
        stick_dir: Option<(PadAxis, bool)>,
        /// RGB accent color of the button cap.
        color: [u8; 3],
    },
    /// Small stadium pill (Start, Select, Mode, Back, Pause).
    Pill {
        /// Short label drawn inside the pill.
        label: &'static str,
        /// Standard pad button emitted while pressed.
        button: PadButton,
        /// RGB accent color.
        color: [u8; 3],
    },
    /// Wide curved shoulder bumper or trigger (L, R, L2, R2, Z).
    Shoulder {
        /// Short label drawn inside the bumper.
        label: &'static str,
        /// Standard pad button emitted while pressed.
        button: PadButton,
        /// RGB accent color.
        color: [u8; 3],
    },
    /// An arcade cabinet's joystick, with a ball on top: eight directions, or a stick's way in a game
    /// that reads one. It comes to wherever the thumb goes down, as glass cannot be felt.
    Ball {
        /// The right one of two, which is the four face buttons to a game.
        right: bool,
        /// Whether it looks like a gamepad's stick, as its way counts.
        stick: bool,
    },
    /// A pedal: pressed all the way by a touch, and less when the thumb goes down on it.
    Pedal {
        /// Short label drawn inside.
        label: &'static str,
        /// The trigger that it is.
        button: PadButton,
        /// RGB accent color.
        color: [u8; 3],
    },
    /// Compact in-game pause/menu button.
    Menu,
}

/// Position and scale of one touch control element in normalized safe-area coordinates (`0..=1`).
#[derive(Clone, Debug, PartialEq)]
pub struct ControlPlacement {
    /// Stable identifier within the system layout (e.g. `"dpad"`, `"a"`, `"stick_l"`).
    pub id: String,
    /// Shape and input target.
    pub kind: ControlKind,
    /// Normalized center X within the safe area (`0.0..=1.0`).
    pub x: f32,
    /// Normalized center Y within the safe area (`0.0..=1.0`).
    pub y: f32,
    /// User-adjustable size multiplier (`0.55..=1.75`, default `1.0`).
    pub scale: f32,
}

/// Console-authentic color palette and default screen aspect for Bezel and preview rendering.
#[derive(Clone, Copy, Debug)]
pub struct ConsoleTheme {
    /// Main bezel housing background color.
    pub shell: [u8; 3],
    /// Secondary darker bezel panel / recessed trim.
    pub panel: [u8; 3],
    /// Console trim stripe / highlight accent.
    pub accent: [u8; 3],
    /// Default display aspect ratio (`width / height`) for preview & fallback.
    pub aspect: f32,
}

/// User-customized position and size scale of the game screen inside the safe area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenPlacement {
    /// Normalized center X within the safe area (`0.0..=1.0`).
    pub x: f32,
    /// Normalized center Y within the safe area (`0.0..=1.0`).
    pub y: f32,
    /// Size scale multiplier relative to the default fitted size (`0.25..=1.00`).
    pub scale: f32,
}

/// **One of the controllers that a system has**, with a layout of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchPad {
    /// Its name, which a core says ([`crate::standalone::Console::controller`]) and files have.
    pub id: &'static str,
    /// What a player calls it.
    pub label: &'static str,
}

/// How often a game is asked which controller it reads.
pub const ASK_AGAIN: std::time::Duration = std::time::Duration::from_millis(500);

/// The controllers of a system that has several. A system with one controller has none here.
#[must_use]
pub fn pads(system: &str) -> &'static [TouchPad] {
    match canonical_system(system) {
        "psx" => &[
            TouchPad { id: "digital", label: "Digital Pad" },
            TouchPad { id: "dualshock", label: "DualShock" },
        ],
        "arcade" => &[
            TouchPad { id: "0", label: "No Buttons" },
            TouchPad { id: "1", label: "1 Button" },
            TouchPad { id: "2", label: "2 Buttons" },
            TouchPad { id: "3", label: "3 Buttons" },
            TouchPad { id: "4", label: "4 Buttons" },
            TouchPad { id: "5", label: "5 Buttons" },
            TouchPad { id: "6", label: "6 Buttons" },
            TouchPad { id: "gun", label: "Light Gun" },
            TouchPad { id: "drive", label: "Driving" },
            TouchPad { id: "drive-gun", label: "Driving and Gun" },
            TouchPad { id: "twin", label: "Two Joysticks" },
            TouchPad { id: "aim", label: "Joystick and Aim" },
        ],
        _ => &[],
    }
}

/// The controller that is shown until a game says which it reads.
fn usual_pad(system: &str) -> &'static str {
    match canonical_system(system) {
        // Every game can be played with it.
        "arcade" => "6",
        other => pads(other).first().map_or("", |pad| pad.id),
    }
}

/// Whether a system's games can have a picture that is higher than wide, which leaves the controls
/// less room below it: they have a map of their own then.
fn has_tall(system: &str) -> bool {
    canonical_system(system) == "arcade"
}

/// The controls that only some of a controller's games have: one that says which is asked for them
/// ([`TouchLayout::follow`]).
const OPTIONAL: [&str; 14] = [
    "second",
    "brake",
    "gear_up",
    "gear_down",
    "x1",
    "x2",
    "x3",
    "x4",
    "b1",
    "b2",
    "b3",
    "b4",
    "r1",
    AIM_FIRES,
];

/// What a game with an aiming stick says when pushing it all the way is its first button too: one thumb
/// cannot aim and press. It is no control of its own.
const AIM_FIRES: &str = "fires";

/// A text that stays, for a label that a core gives. There are few of them.
fn kept(text: &str) -> &'static str {
    static ALL: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut all = ALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(known) = all.iter().find(|known| **known == text) {
        return known;
    }
    let text: &'static str = Box::leak(text.to_owned().into_boxed_str());
    all.push(text);
    text
}

/// How much of a screen that is held upright a tall picture may take, from the top. Its controls are
/// below.
const TALL_PICTURE: f32 = 0.69;

/// Where everything is for one controller, in both orientations.
#[derive(Clone, Debug, PartialEq)]
struct PadMap {
    pad: &'static str,
    /// For games with a tall picture.
    tall: bool,
    portrait: Vec<ControlPlacement>,
    landscape: Vec<ControlPlacement>,
    portrait_screen: Option<ScreenPlacement>,
    landscape_screen: Option<ScreenPlacement>,
    portrait_bezel: Option<f32>,
    landscape_bezel: Option<f32>,
}

/// Complete per-system touch controller configuration and coordinate maps.
///
/// A system with several controllers ([`pads`]) has a map for each of them. The fields are those of
/// the one that is shown ([`TouchLayout::pad`]), and the others are kept aside.
#[derive(Clone, Debug, PartialEq)]
pub struct TouchLayout {
    /// Canonical system folder id (`"nes"`, `"snes"`, `"md"`, `"n64"`, `"xbox"`, ...).
    pub system: String,
    /// The controller that is shown, or `""` for a system with only one.
    pad: &'static str,
    /// Whether it is the one that the game reads, and not one that the player chose.
    auto: bool,
    /// Whether the game's picture is higher than wide ([`TouchLayout::fit`]).
    tall: bool,
    /// Whether the game reads a stick's way, and not only its eight directions.
    analog: bool,
    /// What the game says it has of its controller's [`OPTIONAL`] controls: the controller, and after
    /// it each control with what it is called there.
    said: String,
    /// Whether an arcade game has a D-pad in place of the joystick.
    dpad: bool,
    others: Vec<PadMap>,
    /// Hard per-system toggle for on-screen touch controls (`false` disables them completely,
    /// e.g. for Nintendo DS touch gameplay or physical-gamepad-only setups).
    pub enabled: bool,
    /// Active visual mode (`Overlay` or `Bezel`).
    pub mode: TouchMode,
    /// Opacity multiplier in `Overlay` mode (`0.25..=0.95`).
    pub opacity: f32,
    /// Control placements for portrait orientation.
    pub portrait: Vec<ControlPlacement>,
    /// Control placements for landscape orientation.
    pub landscape: Vec<ControlPlacement>,
    /// Optional user-relocated/resized game screen placement in portrait.
    pub portrait_screen: Option<ScreenPlacement>,
    /// Optional user-relocated/resized game screen placement in landscape.
    pub landscape_screen: Option<ScreenPlacement>,
    /// Optional user-resized bottom bezel deck fraction in portrait (`0.12..=0.64`).
    pub portrait_bezel: Option<f32>,
    /// Optional user-resized side bezel rail fraction (per side) in landscape (`0.08..=0.34`).
    pub landscape_bezel: Option<f32>,
}

/// Computed screen geometry for rendering both the game viewport and touch controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportLayout {
    /// Active orientation (`Portrait` or `Landscape`).
    pub orientation: TouchOrientation,
    /// Total window dimensions `(width, height)` in pixels.
    pub window: (u32, u32),
    /// Safe-area rectangle `[x, y, w, h]` in top-left pixels.
    pub safe: [f32; 4],
    /// Optional sub-bounds `[x, y, w, h]` (top-left pixels) passed to `Video::set_picture_bounds`.
    pub game_bounds: Option<[i32; 4]>,
    /// Fitted game screen rectangle `[x, y, w, h]` in top-left pixels.
    pub game_rect: [f32; 4],
    /// Available container rectangle `[x, y, w, h]` in top-left pixels where the screen can move/fit.
    pub screen_container: [f32; 4],
    /// Unscaled (`scale = 1.0`) aspect-fitted screen rectangle `[x, y, w, h]` inside `screen_container`.
    pub screen_base: [f32; 4],
    /// Bezel surface divider coordinates in window pixels:
    /// - Portrait: `[0.0, deck_top_y, w, h - deck_top_y]` (bottom deck rectangle)
    /// - Landscape: `[left_rail_right_x, 0.0, right_rail_left_x, h]`
    pub bezel_split: [f32; 4],
    /// Reference unit in physical pixels for scaling controls consistently across screens.
    pub unit: f32,
}

/// Maps an official emuforge emulator id (`"nesemu"`, `"xbemu"`, ...) or system folder id
/// (`"nes"`, `"xbox"`, ...) to its canonical system folder id.
#[must_use]
pub fn canonical_system(id: &str) -> &'static str {
    match id.trim().to_ascii_lowercase().as_str() {
        "nes" | "nesemu" | "famicom" => "nes",
        "snes" | "snesemu" | "sfc" => "snes",
        "md" | "mdemu" | "genesis" | "megadrive" => "md",
        "n64" | "n64emu" => "n64",
        "gc" | "gamecube" | "gcemu" => "gc",
        "xbox" | "xbemu" => "xbox",
        "gb" | "gbc" | "gbemu" => "gb",
        "gba" | "gbaemu" => "gba",
        "nds" | "ds" | "dsemu" => "nds",
        "sms" | "gg" | "msemu" | "mastersystem" => "sms",
        "sg1000" | "sgemu" => "sg1000",
        "psx" | "ps1" | "ps1emu" | "playstation" => "psx",
        "ps2" | "ps2emu" | "playstation2" => "ps2",
        "dc" | "dcemu" | "dreamcast" => "dc",
        "nx2" | "nx2emu" | "switch2" => "nx2",
        "arcade" | "cabemu" => "arcade",
        "pcengine" | "pce" | "pcemu" | "tg16" => "pcengine",
        "neogeo" | "ng" | "ngemu" => "neogeo",
        "ngp" | "ngpc" | "ngpemu" => "ngp",
        "wonderswan" | "ws" | "wsc" | "wsemu" => "wonderswan",
        "lynx" | "lynxemu" => "lynx",
        "atari2600" | "atari" | "a2600" | "at00emu" => "atari2600",
        "colecovision" | "cv" | "cvemu" => "colecovision",
        "intellivision" | "iv" | "ivemu" => "intellivision",
        "odyssey2" | "od" | "odemu" => "odyssey2",
        "vectrex" | "vex" | "vexemu" => "vectrex",
        _ => "snes",
    }
}

/// Console-authentic bezel palette and default aspect ratio for any system.
#[must_use]
pub fn console_theme(system: &str) -> ConsoleTheme {
    match canonical_system(system) {
        "nes" => ConsoleTheme {
            shell: [34, 36, 40],
            panel: [52, 55, 62],
            accent: [212, 46, 52],
            aspect: 4.0 / 3.0,
        },
        "snes" => ConsoleTheme {
            shell: [46, 44, 56],
            panel: [64, 62, 78],
            accent: [126, 98, 214],
            aspect: 4.0 / 3.0,
        },
        "md" => ConsoleTheme {
            shell: [22, 24, 30],
            panel: [34, 38, 46],
            accent: [56, 132, 232],
            aspect: 4.0 / 3.0,
        },
        "n64" => ConsoleTheme {
            shell: [34, 37, 44],
            panel: [48, 52, 62],
            accent: [46, 128, 230],
            aspect: 4.0 / 3.0,
        },
        "gc" => ConsoleTheme {
            shell: [42, 36, 82],
            panel: [60, 52, 112],
            accent: [112, 92, 214],
            aspect: 4.0 / 3.0,
        },
        "psx" => ConsoleTheme {
            shell: [48, 49, 55],
            panel: [66, 68, 76],
            accent: [84, 132, 214],
            aspect: 4.0 / 3.0,
        },
        "ps2" => ConsoleTheme {
            shell: [18, 22, 32],
            panel: [30, 36, 52],
            accent: [46, 114, 232],
            aspect: 4.0 / 3.0,
        },
        "dc" => ConsoleTheme {
            shell: [22, 26, 36],
            panel: [36, 42, 56],
            accent: [249, 115, 22],
            aspect: 4.0 / 3.0,
        },
        "nx2" => ConsoleTheme {
            shell: [22, 26, 34],
            panel: [34, 40, 54],
            accent: [34, 211, 238],
            aspect: 16.0 / 9.0,
        },
        "arcade" => ConsoleTheme {
            shell: [24, 22, 30],
            panel: [40, 36, 48],
            accent: [236, 172, 40],
            aspect: 4.0 / 3.0,
        },
        "xbox" => ConsoleTheme {
            shell: [18, 24, 22],
            panel: [28, 38, 34],
            accent: [72, 186, 62],
            aspect: 4.0 / 3.0,
        },
        "gb" => ConsoleTheme {
            shell: [58, 60, 56],
            panel: [76, 78, 72],
            accent: [168, 42, 92],
            aspect: 10.0 / 9.0,
        },
        "gba" => ConsoleTheme {
            shell: [44, 42, 76],
            panel: [60, 58, 98],
            accent: [118, 114, 214],
            aspect: 3.0 / 2.0,
        },
        "nds" => ConsoleTheme {
            shell: [30, 34, 42],
            panel: [44, 50, 62],
            accent: [76, 146, 224],
            aspect: 2.0 / 3.0,
        },
        "sms" => ConsoleTheme {
            shell: [24, 26, 30],
            panel: [38, 40, 46],
            accent: [214, 58, 52],
            aspect: 4.0 / 3.0,
        },
        "sg1000" => ConsoleTheme {
            shell: [26, 34, 42],
            panel: [40, 50, 62],
            accent: [56, 172, 188],
            aspect: 4.0 / 3.0,
        },
        "pcengine" => ConsoleTheme {
            shell: [46, 48, 52],
            panel: [64, 66, 72],
            accent: [224, 92, 48],
            aspect: 4.0 / 3.0,
        },
        "neogeo" => ConsoleTheme {
            shell: [22, 22, 26],
            panel: [36, 36, 42],
            accent: [218, 168, 44],
            aspect: 4.0 / 3.0,
        },
        "ngp" => ConsoleTheme {
            shell: [34, 38, 46],
            panel: [50, 56, 66],
            accent: [64, 152, 224],
            aspect: 20.0 / 19.0,
        },
        "wonderswan" => ConsoleTheme {
            shell: [34, 42, 54],
            panel: [48, 60, 76],
            accent: [84, 164, 214],
            aspect: 14.0 / 9.0,
        },
        "lynx" => ConsoleTheme {
            shell: [32, 34, 38],
            panel: [46, 48, 54],
            accent: [216, 114, 42],
            aspect: 160.0 / 102.0,
        },
        "atari2600" => ConsoleTheme {
            shell: [36, 30, 26],
            panel: [54, 44, 36],
            accent: [220, 110, 38],
            aspect: 4.0 / 3.0,
        },
        "colecovision" => ConsoleTheme {
            shell: [28, 30, 36],
            panel: [42, 46, 54],
            accent: [214, 150, 44],
            aspect: 4.0 / 3.0,
        },
        "intellivision" => ConsoleTheme {
            shell: [38, 32, 28],
            panel: [56, 48, 42],
            accent: [198, 156, 66],
            aspect: 4.0 / 3.0,
        },
        "odyssey2" => ConsoleTheme {
            shell: [34, 36, 42],
            panel: [50, 52, 60],
            accent: [194, 72, 64],
            aspect: 4.0 / 3.0,
        },
        "vectrex" => ConsoleTheme {
            shell: [24, 28, 34],
            panel: [36, 42, 52],
            accent: [96, 206, 232],
            aspect: 3.0 / 4.0,
        },
        _ => ConsoleTheme {
            shell: [34, 38, 48],
            panel: [48, 54, 68],
            accent: [86, 144, 236],
            aspect: 4.0 / 3.0,
        },
    }
}

/// Default bezel deck/rail fraction for `system` and `orientation`.
///
/// Tall dual-screen systems like Nintendo DS use a compact bottom deck in portrait so the stacked
/// screens prioritize horizontal width and fill the phone cleanly.
#[must_use]
pub fn default_bezel_ratio(system: &str, orientation: TouchOrientation) -> f32 {
    match orientation {
        TouchOrientation::Portrait => match canonical_system(system) {
            "nds" => 0.27,
            _ => 0.45,
        },
        TouchOrientation::Landscape => 0.215,
    }
}

/// Computes the adaptive screen & bezel geometry for any window size, safe-area insets,
/// emulator aspect ratio, and touch layout (honoring user screen relocation & bezel sizing).
#[must_use]
pub fn compute_viewport_for(
    window: (u32, u32),
    insets: [f32; 4],
    game_aspect: f32,
    layout: &TouchLayout,
) -> ViewportLayout {
    let orientation =
        if window.1 >= window.0 { TouchOrientation::Portrait } else { TouchOrientation::Landscape };
    compute_viewport_inner(
        window,
        insets,
        game_aspect,
        layout.mode,
        if layout.tall { TALL_PICTURE } else { 1.0 },
        layout.screen(orientation),
        layout.bezel_ratio(orientation).unwrap_or_else(|| layout.usual_bezel(orientation)),
    )
}

/// Computes the adaptive screen & bezel geometry using default screen & bezel proportions.
#[must_use]
pub fn compute_viewport(
    window: (u32, u32),
    insets: [f32; 4],
    game_aspect: f32,
    mode: TouchMode,
) -> ViewportLayout {
    let orientation =
        if window.1 >= window.0 { TouchOrientation::Portrait } else { TouchOrientation::Landscape };
    let bezel = default_bezel_ratio("", orientation);
    compute_viewport_inner(window, insets, game_aspect, mode, 1.0, None, bezel)
}

fn compute_viewport_inner(
    window: (u32, u32),
    insets: [f32; 4],
    game_aspect: f32,
    mode: TouchMode,
    // The share of an upright screen that the picture may take, with translucent controls.
    picture: f32,
    screen_override: Option<ScreenPlacement>,
    bezel: f32,
) -> ViewportLayout {
    let w = window.0.max(1) as f32;
    let h = window.1.max(1) as f32;
    let orientation =
        if window.1 >= window.0 { TouchOrientation::Portrait } else { TouchOrientation::Landscape };
    let aspect = if game_aspect.is_finite() && game_aspect > 0.2 && game_aspect < 5.0 {
        game_aspect
    } else {
        4.0 / 3.0
    };
    let [il, it, ir, ib] = insets;
    let sx = il.clamp(0.0, w * 0.25);
    let sy = it.clamp(0.0, h * 0.25);
    let sw = (w - sx - ir.clamp(0.0, w * 0.25)).max(64.0);
    let sh = (h - sy - ib.clamp(0.0, h * 0.25)).max(64.0);
    let safe = [sx, sy, sw, sh];
    let short_side = sw.min(sh);
    let unit = (short_side / 400.0).clamp(0.45, 4.0);

    let fit_in = |bx: f32, by: f32, bw: f32, bh: f32| -> [f32; 4] {
        let (gw, gh) = if bw / bh > aspect { (bh * aspect, bh) } else { (bw, bw / aspect) };
        [bx + (bw - gw) * 0.5, by + (bh - gh) * 0.5, gw, gh]
    };

    let apply_screen = |base: [f32; 4], container: [f32; 4], sc: ScreenPlacement| -> [f32; 4] {
        let scale = sc.scale.clamp(0.25, 1.0);
        let gw = (base[2] * scale).max(32.0).min(container[2]);
        let gh = (base[3] * scale).max(32.0).min(container[3]);
        let cx = sx + sc.x.clamp(0.0, 1.0) * sw;
        let cy = sy + sc.y.clamp(0.0, 1.0) * sh;
        let min_x = container[0];
        let max_x = (container[0] + container[2] - gw).max(min_x);
        let min_y = container[1];
        let max_y = (container[1] + container[3] - gh).max(min_y);
        [(cx - gw * 0.5).clamp(min_x, max_x), (cy - gh * 0.5).clamp(min_y, max_y), gw, gh]
    };

    let to_bounds = |r: [f32; 4]| -> [i32; 4] {
        [
            r[0].round() as i32,
            r[1].round() as i32,
            r[2].round().max(1.0) as i32,
            r[3].round().max(1.0) as i32,
        ]
    };

    match mode {
        TouchMode::Overlay => {
            let room = match orientation {
                TouchOrientation::Portrait => sh * picture,
                TouchOrientation::Landscape => sh,
            };
            let base = fit_in(sx, sy, sw, room);
            let (game_rect, game_bounds) = match screen_override {
                Some(sc) => {
                    let r = apply_screen(base, safe, sc);
                    (r, Some(to_bounds(r)))
                }
                None => match orientation {
                    TouchOrientation::Portrait => {
                        // Place the game screen high up near the top of the safe area (matching
                        // Bezel mode) so touch controls sit comfortably below instead of over it.
                        let pad = (6.0 * unit).round();
                        let top_y = (sy + pad).min((sy + sh - base[3]).max(sy));
                        let r = [base[0], top_y, base[2], base[3]];
                        (r, Some(to_bounds(r)))
                    }
                    TouchOrientation::Landscape => (fit_in(0.0, 0.0, w, h), None),
                },
            };
            ViewportLayout {
                orientation,
                window,
                safe,
                game_bounds,
                game_rect,
                screen_container: safe,
                screen_base: base,
                bezel_split: [0.0; 4],
                unit,
            }
        }
        TouchMode::Bezel => match orientation {
            TouchOrientation::Portrait => {
                let pad = (6.0 * unit).round();
                let deck_frac = bezel.clamp(0.12, 0.64);
                let deck_y = (sy + sh * (1.0 - deck_frac)).clamp(sy + 72.0, sy + sh - 48.0);
                let avail_h = (deck_y - sy - pad * 2.0).max(48.0);
                let avail_w = (sw - pad * 2.0).max(48.0);
                let container = [sx + pad, sy + pad, avail_w, avail_h];
                let fitted = fit_in(container[0], container[1], container[2], container[3]);
                let default_rect = [
                    fitted[0],
                    container[1] + ((container[3] - fitted[3]) * 0.45),
                    fitted[2],
                    fitted[3],
                ];
                let game_rect = match screen_override {
                    Some(sc) => apply_screen(fitted, container, sc),
                    None => default_rect,
                };
                ViewportLayout {
                    orientation,
                    window,
                    safe,
                    game_bounds: Some(to_bounds(game_rect)),
                    game_rect,
                    screen_container: container,
                    screen_base: fitted,
                    bezel_split: [0.0, deck_y, w, (h - deck_y).max(0.0)],
                    unit,
                }
            }
            TouchOrientation::Landscape => {
                let pad_y = (4.0 * unit).round();
                let rail_frac = bezel.clamp(0.08, 0.34);
                let rail_w = (sw * rail_frac).clamp(24.0, sw * 0.38);
                let left_edge = sx + rail_w;
                let right_edge = (sx + sw - rail_w).max(left_edge + 64.0);
                let container = [
                    left_edge + 4.0 * unit,
                    sy + pad_y,
                    (right_edge - left_edge - 8.0 * unit).max(48.0),
                    (sh - pad_y * 2.0).max(48.0),
                ];
                let fitted = fit_in(container[0], container[1], container[2], container[3]);
                let game_rect = match screen_override {
                    Some(sc) => apply_screen(fitted, container, sc),
                    None => fitted,
                };
                ViewportLayout {
                    orientation,
                    window,
                    safe,
                    game_bounds: Some(to_bounds(game_rect)),
                    game_rect,
                    screen_container: container,
                    screen_base: fitted,
                    bezel_split: [left_edge, 0.0, right_edge, h],
                    unit,
                }
            }
        },
    }
}

/// The PlayStation's four symbols, which are drawn and are no letters.
const TRIANGLE: &str = "\u{25b3}";
const SQUARE: &str = "\u{25a1}";
const CIRCLE: &str = "\u{25cb}";
const CROSS: &str = "\u{2715}";

fn c_dpad(x: f32, y: f32) -> ControlPlacement {
    ControlPlacement { id: "dpad".into(), kind: ControlKind::Dpad, x, y, scale: 1.0 }
}

fn c_stick(id: &str, stick: StickId, octagonal: bool, x: f32, y: f32) -> ControlPlacement {
    ControlPlacement {
        id: id.into(),
        kind: ControlKind::Stick { stick, octagonal },
        x,
        y,
        scale: 1.0,
    }
}

fn c_btn(
    id: &str,
    label: &'static str,
    button: PadButton,
    color: [u8; 3],
    x: f32,
    y: f32,
    scale: f32,
) -> ControlPlacement {
    ControlPlacement {
        id: id.into(),
        kind: ControlKind::Circle { label, button, stick_dir: None, color },
        x,
        y,
        scale,
    }
}

#[allow(clippy::too_many_arguments)]
fn c_stick_btn(
    id: &str,
    label: &'static str,
    axis: PadAxis,
    pos: bool,
    color: [u8; 3],
    x: f32,
    y: f32,
    scale: f32,
) -> ControlPlacement {
    ControlPlacement {
        id: id.into(),
        kind: ControlKind::Circle {
            label,
            button: PadButton::Unknown,
            stick_dir: Some((axis, pos)),
            color,
        },
        x,
        y,
        scale,
    }
}

fn c_pill(
    id: &str,
    label: &'static str,
    button: PadButton,
    color: [u8; 3],
    x: f32,
    y: f32,
) -> ControlPlacement {
    ControlPlacement {
        id: id.into(),
        kind: ControlKind::Pill { label, button, color },
        x,
        y,
        scale: 1.0,
    }
}

fn c_sh(
    id: &str,
    label: &'static str,
    button: PadButton,
    color: [u8; 3],
    x: f32,
    y: f32,
) -> ControlPlacement {
    ControlPlacement {
        id: id.into(),
        kind: ControlKind::Shoulder { label, button, color },
        x,
        y,
        scale: 1.0,
    }
}

fn c_menu(x: f32, y: f32) -> ControlPlacement {
    ControlPlacement { id: "menu".into(), kind: ControlKind::Menu, x, y, scale: 1.0 }
}

/// The name of what an arcade game is steered with.
const STEERS: &str = "stick";
/// The joystick that it is.
const BALL: ControlKind = ControlKind::Ball { right: false, stick: false };

/// An arcade game's controls by the controller that it has.
fn arcade(pad: &str, tall: bool) -> (Vec<ControlPlacement>, Vec<ControlPlacement>) {
    const GREY: [u8; 3] = [92, 90, 102];
    const RED: [u8; 3] = [206, 52, 52];
    const DARK: [u8; 3] = [70, 72, 84];
    let place = |id: &str, kind, x: f32, y: f32, scale: f32| ControlPlacement {
        id: id.into(),
        kind,
        x,
        y,
        scale,
    };
    let button =
        |id, label, button, color, (x, y, scale)| c_btn(id, label, button, color, x, y, scale);
    let wide = |id, label, button, (x, y, scale)| {
        place(id, ControlKind::Shoulder { label, button, color: DARK }, x, y, scale)
    };
    let pedal = |id, label, button, color, (x, y, scale)| {
        place(id, ControlKind::Pedal { label, button, color }, x, y, scale)
    };
    type At = (f32, f32, f32);
    // Each place is on an upright screen, on one with a tall picture, and on one that lies.
    let on = |upright: At, low: At, lying: At| [if tall { low } else { upright }, lying];
    let mut sides = [Vec::new(), Vec::new()];
    let mut put = |at: [At; 2], make: &dyn Fn(At) -> ControlPlacement| {
        for (side, at) in sides.iter_mut().zip(at) {
            side.push(make(at));
        }
    };
    let steers = on((0.22, 0.79, 1.15), (0.21, 0.865, 1.0), (0.11, 0.63, 1.1));
    let (fire, second) = (PadButton::South, PadButton::East);
    let (gas, brake) = (PadButton::RightTrigger2, PadButton::LeftTrigger2);
    const GREEN: [u8; 3] = [46, 150, 78];
    match pad {
        "gun" => {
            put(on((0.80, 0.77, 1.5), (0.82, 0.86, 1.35), (0.915, 0.62, 1.45)), &|at| {
                button("fire", "FIRE", fire, RED, at)
            });
            put(on((0.60, 0.84, 1.05), (0.62, 0.91, 1.0), (0.80, 0.76, 1.0)), &|at| {
                button("second", "2", second, [226, 170, 40], at)
            });
            put(on((0.60, 0.72, 1.0), (0.62, 0.80, 1.0), (0.80, 0.42, 1.0)), &|at| {
                wide("reload", "RELOAD", PadButton::West, at)
            });
            put(steers, &|(x, y, scale)| place(STEERS, BALL, x, y, scale));
        }
        "drive" => {
            put(on((0.87, 0.80, 1.15), (0.87, 0.855, 0.85), (0.935, 0.66, 1.1)), &|at| {
                pedal("gas", "GAS", gas, GREEN, at)
            });
            put(on((0.69, 0.82, 0.95), (0.70, 0.86, 0.80), (0.835, 0.70, 0.95)), &|at| {
                pedal("brake", "BRAKE", brake, RED, at)
            });
            put(on((0.485, 0.72, 0.8), (0.485, 0.80, 0.75), (0.935, 0.39, 0.8)), &|at| {
                button("gear_up", "UP", PadButton::RightTrigger, GREY, at)
            });
            put(on((0.485, 0.82, 0.8), (0.485, 0.885, 0.75), (0.835, 0.43, 0.8)), &|at| {
                button("gear_down", "DN", PadButton::LeftTrigger, GREY, at)
            });
            for (n, (id, pad)) in [
                ("x1", PadButton::West),
                ("x2", PadButton::North),
                ("x3", PadButton::East),
                ("x4", PadButton::LeftTrigger2),
            ]
            .into_iter()
            .enumerate()
            {
                let x = [0.625, 0.875, 0.125, 0.375][n];
                let lying = [(0.80, 0.22), (0.93, 0.22), (0.065, 0.24), (0.185, 0.24)][n];
                put(on((x, 0.94, 1.0), (x, 0.966, 0.8), (lying.0, lying.1, 0.8)), &|at| {
                    wide(id, ["X", "Y", "B", "L2"][n], pad, at)
                });
            }
            put(on((0.22, 0.78, 1.1), (0.21, 0.86, 0.95), (0.11, 0.63, 1.1)), &|(x, y, scale)| {
                place(STEERS, BALL, x, y, scale)
            });
        }
        "drive-gun" => {
            let aim = ControlKind::Stick { stick: StickId::Right, octagonal: false };
            put(on((0.89, 0.885, 0.9), (0.90, 0.925, 0.68), (0.94, 0.76, 0.95)), &|at| {
                pedal("gas", "GAS", gas, GREEN, at)
            });
            put(on((0.72, 0.885, 0.9), (0.77, 0.925, 0.68), (0.845, 0.78, 0.85)), &|at| {
                pedal("brake", "BRAKE", brake, RED, at)
            });
            put(on((0.50, 0.78, 1.2), (0.52, 0.86, 1.1), (0.765, 0.55, 1.0)), &|at| {
                button("fire", "FIRE", PadButton::RightTrigger, RED, at)
            });
            put(on((0.82, 0.70, 0.8), (0.84, 0.79, 0.55), (0.90, 0.35, 0.75)), &|(x, y, scale)| {
                place("aim", aim, x, y, scale)
            });
            put(on((0.20, 0.80, 1.0), (0.21, 0.865, 1.0), (0.11, 0.63, 1.1)), &|(x, y, scale)| {
                place(STEERS, BALL, x, y, scale)
            });
        }
        "twin" => {
            let right = ControlKind::Ball { right: true, stick: false };
            put(steers, &|(x, y, scale)| place(STEERS, BALL, x, y, scale));
            put(steers, &|(x, y, scale)| place("stick_r", right, 1.0 - x, y, scale));
        }
        "aim" => {
            let aim = ControlKind::Stick { stick: StickId::Right, octagonal: false };
            const CAPS: [(&str, &str, PadButton, [u8; 3]); 4] = [
                ("b1", "1", PadButton::South, RED),
                ("b2", "2", PadButton::East, [226, 170, 40]),
                ("b3", "3", PadButton::West, [52, 156, 80]),
                ("b4", "4", PadButton::North, [54, 116, 214]),
            ];
            for (n, (id, label, pad, color)) in CAPS.into_iter().enumerate() {
                let x = [0.60, 0.735, 0.87, 0.465][n];
                let lying = [(0.80, 0.40), (0.865, 0.31), (0.935, 0.27), (0.775, 0.60)][n];
                put(on((x, 0.71, 0.82), (x, 0.79, 0.72), (lying.0, lying.1, 0.8)), &|at| {
                    button(id, label, pad, color, at)
                });
            }
            put(on((0.50, 0.94, 0.9), (0.50, 0.965, 0.8), (0.79, 0.90, 0.85)), &|at| {
                wide("r1", "R1", PadButton::RightTrigger, at)
            });
            put(on((0.77, 0.86, 1.05), (0.78, 0.90, 0.75), (0.905, 0.68, 1.05)), &|(
                x,
                y,
                scale,
            )| {
                place("aim", aim, x, y, scale)
            });
            put(steers, &|(x, y, scale)| place(STEERS, BALL, x, y, scale));
        }
        buttons => return panel(buttons.parse().unwrap_or(6), tall),
    }
    let [mut portrait, mut landscape] = sides;
    let coin = |x, y| c_pill("coin", "COIN", PadButton::Select, GREY, x, y);
    let start = |x, y| c_pill("start", "START", PadButton::Start, GREY, x, y);
    let pills = if tall { 0.724 } else { 0.60 };
    portrait.extend([coin(0.14, pills), c_menu(0.50, pills), start(0.86, pills)]);
    landscape.extend([coin(0.06, 0.08), c_menu(0.142, 0.08), start(0.94, 0.08)]);
    (portrait, landscape)
}

/// An arcade cabinet's panel with this many buttons: the joystick for the left thumb, and the buttons
/// for the right one, in an arc, two rows of two, or two rows of three as a fighting game has them.
/// With a tall picture, an upright screen has only a strip below it.
fn panel(buttons: u8, tall: bool) -> (Vec<ControlPlacement>, Vec<ControlPlacement>) {
    const GREY: [u8; 3] = [92, 90, 102];
    const CAPS: [(&str, &str, PadButton, [u8; 3]); 6] = [
        ("b1", "1", PadButton::South, [206, 52, 52]),
        ("b2", "2", PadButton::East, [226, 170, 40]),
        ("b3", "3", PadButton::West, [52, 156, 80]),
        ("b4", "4", PadButton::North, [54, 116, 214]),
        ("b5", "5", PadButton::LeftTrigger, [222, 222, 228]),
        ("b6", "6", PadButton::RightTrigger, [140, 84, 204]),
    ];
    type Places = &'static [(f32, f32)];
    // How large the buttons are, and where: on an upright screen, on one with a tall picture, and on
    // one that lies.
    let (sizes, upright, low, lying): ([f32; 3], Places, Places, Places) = match buttons {
        0 => ([1.0; 3], &[], &[], &[]),
        1 => ([1.4, 1.25, 1.35], &[(0.79, 0.775)], &[(0.79, 0.865)], &[(0.89, 0.64)]),
        2 => (
            [1.2, 1.1, 1.15],
            &[(0.68, 0.80), (0.87, 0.745)],
            &[(0.69, 0.885), (0.87, 0.835)],
            &[(0.845, 0.72), (0.942, 0.58)],
        ),
        3 => (
            [1.08, 1.0, 1.02],
            &[(0.60, 0.83), (0.75, 0.77), (0.90, 0.73)],
            &[(0.595, 0.905), (0.745, 0.86), (0.895, 0.825)],
            &[(0.80, 0.76), (0.875, 0.65), (0.95, 0.54)],
        ),
        4 => (
            [1.08, 0.98, 1.05],
            &[(0.665, 0.865), (0.865, 0.835), (0.645, 0.755), (0.845, 0.725)],
            &[(0.665, 0.935), (0.865, 0.92), (0.645, 0.825), (0.845, 0.81)],
            &[(0.845, 0.80), (0.938, 0.72), (0.84, 0.59), (0.935, 0.51)],
        ),
        _ => (
            [0.97, 0.92, 0.95],
            &[
                (0.56, 0.765),
                (0.725, 0.735),
                (0.89, 0.715),
                (0.58, 0.875),
                (0.745, 0.845),
                (0.91, 0.825),
            ],
            &[
                (0.56, 0.835),
                (0.725, 0.82),
                (0.89, 0.81),
                (0.58, 0.94),
                (0.745, 0.925),
                (0.91, 0.915),
            ],
            &[
                (0.772, 0.55),
                (0.859, 0.48),
                (0.946, 0.42),
                (0.782, 0.78),
                (0.869, 0.71),
                (0.955, 0.65),
            ],
        ),
    };
    let caps = |places: Places, size: f32| {
        let caps = CAPS.iter().zip(places).take(buttons.into());
        caps.map(|(&(id, label, button, color), &(x, y))| {
            c_btn(id, label, button, color, x, y, size)
        })
        .collect::<Vec<_>>()
    };
    let stick = |x: f32, y: f32, scale: f32| ControlPlacement {
        id: STEERS.into(),
        kind: BALL,
        x,
        y,
        scale,
    };
    let coin = |x, y| c_pill("coin", "COIN", PadButton::Select, GREY, x, y);
    let start = |x, y| c_pill("start", "START", PadButton::Start, GREY, x, y);
    let (mut portrait, pills, steers) = if tall {
        (caps(low, sizes[1]), 0.724, stick(0.21, 0.865, 1.0))
    } else {
        (caps(upright, sizes[0]), 0.60, stick(0.22, 0.79, 1.15))
    };
    portrait.extend([steers, coin(0.14, pills), c_menu(0.50, pills), start(0.86, pills)]);
    let mut landscape = caps(lying, sizes[2]);
    landscape.extend([
        stick(0.11, 0.63, 1.1),
        coin(0.06, 0.08),
        c_menu(0.142, 0.08),
        start(0.94, 0.08),
    ]);
    (portrait, landscape)
}

/// The PlayStation's two controllers. On the Digital Pad the thumbs are on the directions and the
/// four buttons. On the DualShock the left thumb is on the stick, which its games are played with,
/// and the directions and the right stick are below, where a thumb reaches them.
fn playstation(dualshock: bool) -> (Vec<ControlPlacement>, Vec<ControlPlacement>) {
    const GREY: [u8; 3] = [92, 94, 104];
    const DARK: [u8; 3] = [58, 60, 70];
    let shoulders = |y: f32, outer: f32, inner: f32| {
        [
            c_sh("l1", "L1", PadButton::LeftTrigger, GREY, outer, y),
            c_sh("l2", "L2", PadButton::LeftTrigger2, GREY, inner, y),
            c_sh("r2", "R2", PadButton::RightTrigger2, GREY, 1.0 - inner, y),
            c_sh("r1", "R1", PadButton::RightTrigger, GREY, 1.0 - outer, y),
        ]
    };
    let shapes = |x: f32, y: f32, dx: f32, dy: f32, scale: f32| {
        [
            c_btn("triangle", TRIANGLE, PadButton::North, DARK, x, y - dy, scale),
            c_btn("square", SQUARE, PadButton::West, DARK, x - dx, y, scale),
            c_btn("circle", CIRCLE, PadButton::East, DARK, x + dx, y, scale),
            c_btn("cross", CROSS, PadButton::South, DARK, x, y + dy, scale),
        ]
    };
    let sized = |mut control: ControlPlacement, scale: f32| {
        control.scale = scale;
        control
    };
    let select = |x, y| c_pill("select", "SELECT", PadButton::Select, GREY, x, y);
    let start = |x, y| c_pill("start", "START", PadButton::Start, GREY, x, y);
    let mut portrait: Vec<_> = shoulders(0.585, 0.115, 0.32).into();
    let mut landscape = shoulders(0.09, 0.055, 0.163).map(|control| sized(control, 0.89)).to_vec();
    portrait.push(c_menu(0.50, 0.585));
    landscape.push(c_menu(0.105, 0.225));
    if !dualshock {
        portrait.extend(shapes(0.79, 0.755, 0.125, 0.062, 0.97));
        portrait.extend([c_dpad(0.21, 0.755), select(0.40, 0.925), start(0.60, 0.925)]);
        landscape.extend(shapes(0.895, 0.555, 0.056, 0.13, 0.95));
        landscape.extend([c_dpad(0.105, 0.555), select(0.105, 0.89), start(0.895, 0.89)]);
        return (portrait, landscape);
    }
    // The real one's button turns the sticks on in a game that does not do so by itself. It is the
    // core's own (`Emulator::buttons`), which no gamepad has.
    let analog = |x, y| c_pill("analog", "ANALOG", PadButton::Unknown, DARK, x, y);
    let press = |id, label, button, x, y| sized(c_btn(id, label, button, GREY, x, y, 1.0), 0.68);
    let (left, right) = (PadButton::LeftThumb, PadButton::RightThumb);
    portrait.extend(shapes(0.79, 0.712, 0.125, 0.059, 0.93));
    portrait.extend([
        c_stick("stick_l", StickId::Left, false, 0.21, 0.715),
        sized(c_dpad(0.21, 0.89), 0.78),
        sized(c_stick("stick_r", StickId::Right, false, 0.79, 0.89), 0.85),
        press("l3", "L3", left, 0.375, 0.79),
        press("r3", "R3", right, 0.625, 0.79),
        select(0.50, 0.80),
        start(0.50, 0.855),
        analog(0.50, 0.91),
    ]);
    landscape.extend(shapes(0.895, 0.43, 0.054, 0.12, 0.90));
    landscape.extend([
        c_stick("stick_l", StickId::Left, false, 0.105, 0.46),
        sized(c_dpad(0.105, 0.79), 0.72),
        sized(c_stick("stick_r", StickId::Right, false, 0.895, 0.79), 0.78),
        press("l3", "L3", left, 0.185, 0.64),
        press("r3", "R3", right, 0.815, 0.64),
        select(0.05, 0.955),
        analog(0.15, 0.955),
        start(0.95, 0.955),
    ]);
    (portrait, landscape)
}

/// The Xbox controller. Its thumbs have what the DualShock's have, so it is laid out as that is: the
/// left stick and the four buttons first, and the directions and the right stick below them.
/// GameCube controller layout: octagonal main stick + C-stick, D-pad, L/R analog triggers + Z
/// shoulder, A/B/X/Y face cluster, and centered Start pill in indigo tones.
fn gamecube() -> (Vec<ControlPlacement>, Vec<ControlPlacement>) {
    const GREY: [u8; 3] = [132, 136, 148];
    const INDIGO: [u8; 3] = [94, 72, 192];
    const TEAL: [u8; 3] = [36, 178, 134];
    const CRIMSON: [u8; 3] = [214, 54, 62];
    let sized = |mut control: ControlPlacement, scale: f32| {
        control.scale = scale;
        control
    };
    let face = |x: f32, y: f32, dx: f32, dy: f32, scale: f32| {
        [
            c_btn("y", "Y", PadButton::North, GREY, x, y - dy, scale),
            c_btn("b", "B", PadButton::West, CRIMSON, x - dx, y, scale),
            c_btn("x", "X", PadButton::East, GREY, x + dx, y, scale),
            c_btn("a", "A", PadButton::South, TEAL, x, y + dy, scale * 1.06),
        ]
    };
    let start = |x, y| c_pill("start", "START", PadButton::Start, GREY, x, y);

    let mut portrait = vec![
        c_sh("l", "L", PadButton::LeftTrigger2, GREY, 0.125, 0.585),
        c_menu(0.50, 0.585),
        c_sh("z", "Z", PadButton::RightTrigger, INDIGO, 0.68, 0.585),
        c_sh("r", "R", PadButton::RightTrigger2, GREY, 0.885, 0.585),
    ];
    portrait.extend(face(0.79, 0.712, 0.125, 0.059, 0.90));
    portrait.extend([
        c_stick("stick_l", StickId::Left, true, 0.21, 0.715),
        sized(c_dpad(0.21, 0.89), 0.78),
        sized(c_stick("stick_r", StickId::Right, true, 0.79, 0.89), 0.82),
        start(0.50, 0.89),
    ]);

    let mut landscape = vec![
        sized(c_sh("l", "L", PadButton::LeftTrigger2, GREY, 0.08, 0.09), 0.89),
        c_menu(0.105, 0.225),
        sized(c_sh("z", "Z", PadButton::RightTrigger, INDIGO, 0.837, 0.09), 0.89),
        sized(c_sh("r", "R", PadButton::RightTrigger2, GREY, 0.945, 0.09), 0.89),
    ];
    landscape.extend(face(0.895, 0.43, 0.054, 0.12, 0.88));
    landscape.extend([
        c_stick("stick_l", StickId::Left, true, 0.105, 0.46),
        sized(c_dpad(0.105, 0.79), 0.72),
        sized(c_stick("stick_r", StickId::Right, true, 0.895, 0.79), 0.76),
        start(0.92, 0.955),
    ]);
    (portrait, landscape)
}

fn xbox() -> (Vec<ControlPlacement>, Vec<ControlPlacement>) {
    const GREY: [u8; 3] = [76, 86, 82];
    let sized = |mut control: ControlPlacement, scale: f32| {
        control.scale = scale;
        control
    };
    let shoulders = |y: f32, outer: f32, inner: f32| {
        [
            c_sh("lt", "LT", PadButton::LeftTrigger2, GREY, outer, y),
            c_sh("white", "WHT", PadButton::LeftTrigger, [190, 196, 204], inner, y),
            c_sh("black", "BLK", PadButton::RightTrigger, [48, 52, 58], 1.0 - inner, y),
            c_sh("rt", "RT", PadButton::RightTrigger2, GREY, 1.0 - outer, y),
        ]
    };
    let face = |x: f32, y: f32, dx: f32, dy: f32, scale: f32| {
        [
            c_btn("y", "Y", PadButton::North, [228, 184, 44], x, y - dy, scale),
            c_btn("x", "X", PadButton::West, [48, 118, 226], x - dx, y, scale),
            c_btn("b", "B", PadButton::East, [216, 54, 54], x + dx, y, scale),
            c_btn("a", "A", PadButton::South, [56, 178, 72], x, y + dy, scale),
        ]
    };
    let press = |id, label, button, x, y| sized(c_btn(id, label, button, GREY, x, y, 1.0), 0.68);
    let (left, right) = (PadButton::LeftThumb, PadButton::RightThumb);
    let back = |x, y| c_pill("back", "BACK", PadButton::Select, GREY, x, y);
    let start = |x, y| c_pill("start", "START", PadButton::Start, GREY, x, y);
    let mut portrait: Vec<_> = shoulders(0.585, 0.115, 0.32).into();
    portrait.extend(face(0.79, 0.712, 0.125, 0.059, 0.93));
    portrait.extend([
        c_menu(0.50, 0.585),
        c_stick("stick_l", StickId::Left, false, 0.21, 0.715),
        sized(c_dpad(0.21, 0.89), 0.78),
        sized(c_stick("stick_r", StickId::Right, false, 0.79, 0.89), 0.85),
        press("l3", "L3", left, 0.375, 0.79),
        press("r3", "R3", right, 0.625, 0.79),
        back(0.50, 0.855),
        start(0.50, 0.91),
    ]);
    let mut landscape = shoulders(0.09, 0.055, 0.163).map(|control| sized(control, 0.89)).to_vec();
    landscape.extend(face(0.895, 0.43, 0.054, 0.12, 0.90));
    landscape.extend([
        c_menu(0.105, 0.225),
        c_stick("stick_l", StickId::Left, false, 0.105, 0.46),
        sized(c_dpad(0.105, 0.79), 0.72),
        sized(c_stick("stick_r", StickId::Right, false, 0.895, 0.79), 0.78),
        press("l3", "L3", left, 0.185, 0.64),
        press("r3", "R3", right, 0.815, 0.64),
        back(0.05, 0.955),
        start(0.95, 0.955),
    ]);
    (portrait, landscape)
}

/// PlayStation 2 DualShock 2 layout: full dual-stick + D-pad + L1/L2/L3/R1/R2/R3 + face diamond
/// + Select/Start in obsidian charcoal tones matching `ps2emu`'s DualShock 2 controller diagram.
fn playstation2() -> (Vec<ControlPlacement>, Vec<ControlPlacement>) {
    const SLATE: [u8; 3] = [68, 74, 90];
    const CAP: [u8; 3] = [42, 46, 58];
    let shoulders = |y: f32, outer: f32, inner: f32| {
        [
            c_sh("l1", "L1", PadButton::LeftTrigger, SLATE, outer, y),
            c_sh("l2", "L2", PadButton::LeftTrigger2, SLATE, inner, y),
            c_sh("r2", "R2", PadButton::RightTrigger2, SLATE, 1.0 - inner, y),
            c_sh("r1", "R1", PadButton::RightTrigger, SLATE, 1.0 - outer, y),
        ]
    };
    let shapes = |x: f32, y: f32, dx: f32, dy: f32, scale: f32| {
        [
            c_btn("triangle", TRIANGLE, PadButton::North, CAP, x, y - dy, scale),
            c_btn("square", SQUARE, PadButton::West, CAP, x - dx, y, scale),
            c_btn("circle", CIRCLE, PadButton::East, CAP, x + dx, y, scale),
            c_btn("cross", CROSS, PadButton::South, CAP, x, y + dy, scale),
        ]
    };
    let sized = |mut control: ControlPlacement, scale: f32| {
        control.scale = scale;
        control
    };
    let press = |id, label, button, x, y| sized(c_btn(id, label, button, SLATE, x, y, 1.0), 0.68);
    let select = |x, y| c_pill("select", "SELECT", PadButton::Select, SLATE, x, y);
    let start = |x, y| c_pill("start", "START", PadButton::Start, SLATE, x, y);
    let (left, right) = (PadButton::LeftThumb, PadButton::RightThumb);

    let mut portrait: Vec<_> = shoulders(0.585, 0.115, 0.32).into();
    portrait.push(c_menu(0.50, 0.585));
    portrait.extend(shapes(0.79, 0.712, 0.125, 0.059, 0.93));
    portrait.extend([
        c_stick("stick_l", StickId::Left, false, 0.21, 0.715),
        sized(c_dpad(0.21, 0.89), 0.78),
        sized(c_stick("stick_r", StickId::Right, false, 0.79, 0.89), 0.85),
        press("l3", "L3", left, 0.375, 0.79),
        press("r3", "R3", right, 0.625, 0.79),
        select(0.50, 0.835),
        start(0.50, 0.90),
    ]);

    let mut landscape = shoulders(0.09, 0.055, 0.163).map(|control| sized(control, 0.89)).to_vec();
    landscape.push(c_menu(0.105, 0.225));
    landscape.extend(shapes(0.895, 0.43, 0.054, 0.12, 0.90));
    landscape.extend([
        c_stick("stick_l", StickId::Left, false, 0.105, 0.46),
        sized(c_dpad(0.105, 0.79), 0.72),
        sized(c_stick("stick_r", StickId::Right, false, 0.895, 0.79), 0.78),
        press("l3", "L3", left, 0.185, 0.64),
        press("r3", "R3", right, 0.815, 0.64),
        select(0.08, 0.955),
        start(0.92, 0.955),
    ]);
    (portrait, landscape)
}

/// Dreamcast controller layout: left analog thumbstick + D-pad + analog L/R triggers (L2/R2) +
/// A(South)/B(East)/X(West)/Y(North) diamond + Start in cool slate with Dreamcast orange accents.
fn dreamcast() -> (Vec<ControlPlacement>, Vec<ControlPlacement>) {
    const TRIGGER: [u8; 3] = [88, 96, 114];
    const START_ORANGE: [u8; 3] = [232, 108, 36];
    let face = |x: f32, y: f32, dx: f32, dy: f32, scale: f32| {
        [
            c_btn("y", "Y", PadButton::North, [48, 168, 88], x, y - dy, scale),
            c_btn("x", "X", PadButton::West, [222, 174, 42], x - dx, y, scale),
            c_btn("b", "B", PadButton::East, [46, 120, 224], x + dx, y, scale),
            c_btn("a", "A", PadButton::South, [214, 62, 54], x, y + dy, scale),
        ]
    };
    let sized = |mut control: ControlPlacement, scale: f32| {
        control.scale = scale;
        control
    };
    let l_trig = |x, y| c_sh("l", "L", PadButton::LeftTrigger2, TRIGGER, x, y);
    let r_trig = |x, y| c_sh("r", "R", PadButton::RightTrigger2, TRIGGER, x, y);
    let start = |x, y| c_pill("start", "START", PadButton::Start, START_ORANGE, x, y);

    let mut portrait = vec![l_trig(0.15, 0.585), c_menu(0.50, 0.585), r_trig(0.85, 0.585)];
    portrait.extend(face(0.79, 0.74, 0.125, 0.062, 0.96));
    portrait.extend([
        c_stick("stick_l", StickId::Left, false, 0.21, 0.72),
        sized(c_dpad(0.21, 0.89), 0.80),
        start(0.50, 0.89),
    ]);

    let mut landscape = vec![
        l_trig(0.095, 0.12),
        r_trig(0.905, 0.12),
        c_menu(0.105, 0.255),
        c_stick("stick_l", StickId::Left, false, 0.105, 0.48),
        sized(c_dpad(0.105, 0.80), 0.74),
        start(0.905, 0.89),
    ];
    landscape.extend(face(0.895, 0.50, 0.056, 0.13, 0.94));
    (portrait, landscape)
}

/// Switch 2 Pro-style layout: dual sticks, D-pad, L/ZL/R/ZR shoulders, L3/R3 stick clicks,
/// A(East)/B(South)/X(North)/Y(West) face diamond, and -/+ center pills in matte charcoal with
/// cyan and coral-red accents.
fn nx2() -> (Vec<ControlPlacement>, Vec<ControlPlacement>) {
    const SLATE: [u8; 3] = [66, 74, 90];
    const CAP: [u8; 3] = [44, 50, 64];
    const CYAN: [u8; 3] = [28, 144, 172];
    const CORAL: [u8; 3] = [204, 56, 82];
    let shoulders = |y: f32, outer: f32, inner: f32| {
        [
            c_sh("l", "L", PadButton::LeftTrigger, CYAN, outer, y),
            c_sh("zl", "ZL", PadButton::LeftTrigger2, SLATE, inner, y),
            c_sh("zr", "ZR", PadButton::RightTrigger2, SLATE, 1.0 - inner, y),
            c_sh("r", "R", PadButton::RightTrigger, CORAL, 1.0 - outer, y),
        ]
    };
    let face = |x: f32, y: f32, dx: f32, dy: f32, scale: f32| {
        [
            c_btn("x", "X", PadButton::North, CAP, x, y - dy, scale),
            c_btn("y", "Y", PadButton::West, CAP, x - dx, y, scale),
            c_btn("a", "A", PadButton::East, CAP, x + dx, y, scale),
            c_btn("b", "B", PadButton::South, CAP, x, y + dy, scale),
        ]
    };
    let sized = |mut control: ControlPlacement, scale: f32| {
        control.scale = scale;
        control
    };
    let press = |id, label, button, x, y| sized(c_btn(id, label, button, SLATE, x, y, 1.0), 0.68);
    let minus = |x, y| c_pill("minus", "-", PadButton::Select, SLATE, x, y);
    let plus = |x, y| c_pill("plus", "+", PadButton::Start, SLATE, x, y);
    let (left, right) = (PadButton::LeftThumb, PadButton::RightThumb);

    let mut portrait: Vec<_> = shoulders(0.585, 0.115, 0.32).into();
    portrait.push(c_menu(0.50, 0.585));
    portrait.extend(face(0.79, 0.712, 0.125, 0.059, 0.93));
    portrait.extend([
        c_stick("stick_l", StickId::Left, false, 0.21, 0.715),
        sized(c_dpad(0.21, 0.89), 0.78),
        sized(c_stick("stick_r", StickId::Right, false, 0.79, 0.89), 0.85),
        press("l3", "L3", left, 0.375, 0.79),
        press("r3", "R3", right, 0.625, 0.79),
        minus(0.50, 0.835),
        plus(0.50, 0.90),
    ]);

    let mut landscape = shoulders(0.09, 0.055, 0.163).map(|control| sized(control, 0.89)).to_vec();
    // Place Menu inside the left side rail so it stays clear of a 16:9 widescreen picture on
    // 20:9 phones in landscape overlay mode.
    landscape.push(c_menu(0.036, 0.225));
    landscape.extend(face(0.895, 0.43, 0.054, 0.12, 0.90));
    landscape.extend([
        c_stick("stick_l", StickId::Left, false, 0.105, 0.46),
        sized(c_dpad(0.105, 0.79), 0.72),
        sized(c_stick("stick_r", StickId::Right, false, 0.895, 0.79), 0.78),
        press("l3", "L3", left, 0.185, 0.64),
        press("r3", "R3", right, 0.815, 0.64),
        minus(0.08, 0.955),
        plus(0.92, 0.955),
    ]);
    (portrait, landscape)
}

impl PadMap {
    /// The one that a layout shows.
    fn of(layout: &TouchLayout) -> Self {
        Self {
            pad: layout.pad,
            tall: layout.tall,
            portrait: layout.portrait.clone(),
            landscape: layout.landscape.clone(),
            portrait_screen: layout.portrait_screen,
            landscape_screen: layout.landscape_screen,
            portrait_bezel: layout.portrait_bezel,
            landscape_bezel: layout.landscape_bezel,
        }
    }

    /// What its lines in a file begin with, where there are several.
    fn name(&self) -> String {
        format!("{}{}.", self.pad, if self.tall { "-tall" } else { "" })
    }

    /// Its lines in a file, each with `name` before it.
    fn write(&self, out: &mut String, name: &str) {
        let sides = [
            (TouchOrientation::Portrait, &self.portrait, self.portrait_screen, self.portrait_bezel),
            (
                TouchOrientation::Landscape,
                &self.landscape,
                self.landscape_screen,
                self.landscape_bezel,
            ),
        ];
        for (side, controls, screen, bezel) in sides {
            let at = format!("{name}{}", side.prefix());
            if let Some(ScreenPlacement { x, y, scale }) = screen {
                let _ = writeln!(out, "{at}.screen = {x:.4}, {y:.4}, {scale:.2}");
            }
            if let Some(ratio) = bezel {
                let _ = writeln!(out, "{at}.bezel = {ratio:.4}");
            }
            for ControlPlacement { id, x, y, scale, .. } in controls {
                let _ = writeln!(out, "{at}.{id} = {x:.4}, {y:.4}, {scale:.2}");
            }
        }
    }

    /// Curated real-controller default layout of a system's controller.
    fn default_for(system: &'static str, pad: &'static str, tall: bool) -> Self {
        let (portrait, landscape) = match system {
            "psx" => playstation(pad == "dualshock"),
            "ps2" => playstation2(),
            "dc" => dreamcast(),
            "nx2" => nx2(),
            "arcade" => arcade(pad, tall),
            "nes" => (
                vec![
                    c_dpad(0.22, 0.74),
                    c_btn("b", "B", PadButton::South, [206, 46, 52], 0.67, 0.76, 1.05),
                    c_btn("a", "A", PadButton::East, [206, 46, 52], 0.86, 0.72, 1.05),
                    c_pill("select", "SEL", PadButton::Select, [88, 92, 102], 0.39, 0.91),
                    c_pill("start", "START", PadButton::Start, [88, 92, 102], 0.61, 0.91),
                    c_menu(0.50, 0.60),
                ],
                vec![
                    c_dpad(0.11, 0.58),
                    c_btn("b", "B", PadButton::South, [206, 46, 52], 0.83, 0.63, 1.05),
                    c_btn("a", "A", PadButton::East, [206, 46, 52], 0.93, 0.53, 1.05),
                    c_pill("select", "SEL", PadButton::Select, [88, 92, 102], 0.08, 0.87),
                    c_pill("start", "START", PadButton::Start, [88, 92, 102], 0.92, 0.87),
                    c_menu(0.08, 0.14),
                ],
            ),
            "snes" => (
                vec![
                    c_sh("l", "L", PadButton::LeftTrigger, [118, 114, 134], 0.16, 0.59),
                    c_sh("r", "R", PadButton::RightTrigger, [118, 114, 134], 0.84, 0.59),
                    c_dpad(0.21, 0.76),
                    c_btn("y", "Y", PadButton::West, [154, 136, 224], 0.64, 0.75, 0.95),
                    c_btn("x", "X", PadButton::North, [154, 136, 224], 0.77, 0.67, 0.95),
                    c_btn("b", "B", PadButton::South, [112, 82, 198], 0.77, 0.83, 0.95),
                    c_btn("a", "A", PadButton::East, [112, 82, 198], 0.90, 0.75, 0.95),
                    c_pill("select", "SEL", PadButton::Select, [94, 92, 112], 0.39, 0.93),
                    c_pill("start", "START", PadButton::Start, [94, 92, 112], 0.61, 0.93),
                    c_menu(0.50, 0.59),
                ],
                vec![
                    c_sh("l", "L", PadButton::LeftTrigger, [118, 114, 134], 0.10, 0.18),
                    c_sh("r", "R", PadButton::RightTrigger, [118, 114, 134], 0.90, 0.18),
                    c_dpad(0.105, 0.58),
                    c_btn("y", "Y", PadButton::West, [154, 136, 224], 0.835, 0.58, 0.92),
                    c_btn("x", "X", PadButton::North, [154, 136, 224], 0.895, 0.44, 0.92),
                    c_btn("b", "B", PadButton::South, [112, 82, 198], 0.895, 0.72, 0.92),
                    c_btn("a", "A", PadButton::East, [112, 82, 198], 0.955, 0.58, 0.92),
                    c_pill("select", "SEL", PadButton::Select, [94, 92, 112], 0.10, 0.88),
                    c_pill("start", "START", PadButton::Start, [94, 92, 112], 0.90, 0.88),
                    c_menu(0.10, 0.335),
                ],
            ),
            "md" => (
                vec![
                    c_dpad(0.20, 0.76),
                    // 6-button Mega Drive / Genesis curved arcade arc
                    c_btn("x", "X", PadButton::LeftTrigger, [74, 82, 98], 0.59, 0.68, 0.80),
                    c_btn("y", "Y", PadButton::North, [74, 82, 98], 0.74, 0.64, 0.80),
                    c_btn("z", "Z", PadButton::RightTrigger, [74, 82, 98], 0.89, 0.62, 0.80),
                    c_btn("a", "A", PadButton::West, [58, 128, 224], 0.58, 0.82, 0.96),
                    c_btn("b", "B", PadButton::South, [58, 128, 224], 0.74, 0.78, 0.96),
                    c_btn("c", "C", PadButton::East, [58, 128, 224], 0.90, 0.75, 0.96),
                    c_pill("mode", "MODE", PadButton::Select, [82, 86, 98], 0.38, 0.93),
                    c_pill("start", "START", PadButton::Start, [82, 86, 98], 0.62, 0.93),
                    c_menu(0.50, 0.59),
                ],
                vec![
                    c_dpad(0.105, 0.58),
                    c_btn("x", "X", PadButton::LeftTrigger, [74, 82, 98], 0.83, 0.43, 0.74),
                    c_btn("y", "Y", PadButton::North, [74, 82, 98], 0.895, 0.37, 0.74),
                    c_btn("z", "Z", PadButton::RightTrigger, [74, 82, 98], 0.955, 0.33, 0.74),
                    c_btn("a", "A", PadButton::West, [58, 128, 224], 0.827, 0.65, 0.88),
                    c_btn("b", "B", PadButton::South, [58, 128, 224], 0.892, 0.59, 0.88),
                    c_btn("c", "C", PadButton::East, [58, 128, 224], 0.957, 0.53, 0.88),
                    c_pill("mode", "MODE", PadButton::Select, [82, 86, 98], 0.10, 0.88),
                    c_pill("start", "START", PadButton::Start, [82, 86, 98], 0.90, 0.88),
                    c_menu(0.08, 0.14),
                ],
            ),
            "n64" => (
                vec![
                    c_sh("l", "L", PadButton::LeftTrigger, [110, 114, 126], 0.14, 0.58),
                    c_sh("z", "Z", PadButton::LeftTrigger2, [96, 102, 118], 0.36, 0.58),
                    c_sh("r", "R", PadButton::RightTrigger, [110, 114, 126], 0.86, 0.58),
                    c_stick("stick_l", StickId::Left, true, 0.21, 0.74),
                    c_dpad(0.21, 0.90),
                    // N64 yellow C-buttons diamond
                    c_stick_btn(
                        "c_up",
                        "C^",
                        PadAxis::RightStickY,
                        true,
                        [226, 184, 42],
                        0.80,
                        0.67,
                        0.72,
                    ),
                    c_stick_btn(
                        "c_left",
                        "C<",
                        PadAxis::RightStickX,
                        false,
                        [226, 184, 42],
                        0.71,
                        0.72,
                        0.72,
                    ),
                    c_stick_btn(
                        "c_right",
                        "C>",
                        PadAxis::RightStickX,
                        true,
                        [226, 184, 42],
                        0.89,
                        0.72,
                        0.72,
                    ),
                    c_stick_btn(
                        "c_down",
                        "Cv",
                        PadAxis::RightStickY,
                        false,
                        [226, 184, 42],
                        0.80,
                        0.77,
                        0.72,
                    ),
                    // N64 green B & blue A
                    c_btn("b", "B", PadButton::West, [48, 168, 88], 0.65, 0.85, 0.95),
                    c_btn("a", "A", PadButton::South, [46, 120, 224], 0.79, 0.89, 1.00),
                    c_pill("start", "START", PadButton::Start, [214, 52, 56], 0.49, 0.91),
                    c_menu(0.56, 0.58),
                ],
                vec![
                    c_sh("l", "L", PadButton::LeftTrigger, [110, 114, 126], 0.08, 0.10),
                    c_sh("z", "Z", PadButton::LeftTrigger2, [96, 102, 118], 0.08, 0.225),
                    c_sh("r", "R", PadButton::RightTrigger, [110, 114, 126], 0.92, 0.10),
                    c_stick("stick_l", StickId::Left, true, 0.105, 0.59),
                    c_dpad(0.105, 0.86),
                    c_stick_btn(
                        "c_up",
                        "C^",
                        PadAxis::RightStickY,
                        true,
                        [226, 184, 42],
                        0.90,
                        0.30,
                        0.68,
                    ),
                    c_stick_btn(
                        "c_left",
                        "C<",
                        PadAxis::RightStickX,
                        false,
                        [226, 184, 42],
                        0.85,
                        0.40,
                        0.68,
                    ),
                    c_stick_btn(
                        "c_right",
                        "C>",
                        PadAxis::RightStickX,
                        true,
                        [226, 184, 42],
                        0.95,
                        0.40,
                        0.68,
                    ),
                    c_stick_btn(
                        "c_down",
                        "Cv",
                        PadAxis::RightStickY,
                        false,
                        [226, 184, 42],
                        0.90,
                        0.50,
                        0.68,
                    ),
                    c_btn("b", "B", PadButton::West, [48, 168, 88], 0.835, 0.68, 0.90),
                    c_btn("a", "A", PadButton::South, [46, 120, 224], 0.92, 0.76, 0.96),
                    c_pill("start", "START", PadButton::Start, [214, 52, 56], 0.88, 0.92),
                    c_menu(0.08, 0.365),
                ],
            ),
            "gc" => gamecube(),
            "xbox" => xbox(),
            "gb" | "ngp" | "pcengine" => {
                let (b_lbl, a_lbl, col) = match system {
                    "gb" => ("B", "A", [168, 42, 92]),
                    "pcengine" => ("II", "I", [224, 92, 48]),
                    _ => ("B", "A", [64, 152, 224]),
                };
                let start_lbl = if system == "pcengine" { "RUN" } else { "START" };
                (
                    vec![
                        c_dpad(0.22, 0.74),
                        c_btn("b", b_lbl, PadButton::South, col, 0.67, 0.77, 1.05),
                        c_btn("a", a_lbl, PadButton::East, col, 0.86, 0.71, 1.05),
                        c_pill("select", "SEL", PadButton::Select, [96, 98, 106], 0.39, 0.91),
                        c_pill("start", start_lbl, PadButton::Start, [96, 98, 106], 0.61, 0.91),
                        c_menu(0.50, 0.63),
                    ],
                    vec![
                        c_dpad(0.11, 0.58),
                        c_btn("b", b_lbl, PadButton::South, col, 0.83, 0.64, 1.05),
                        c_btn("a", a_lbl, PadButton::East, col, 0.93, 0.52, 1.05),
                        c_pill("select", "SEL", PadButton::Select, [96, 98, 106], 0.09, 0.87),
                        c_pill("start", start_lbl, PadButton::Start, [96, 98, 106], 0.91, 0.87),
                        c_menu(0.08, 0.14),
                    ],
                )
            }
            "gba" => (
                vec![
                    c_sh("l", "L", PadButton::LeftTrigger, [118, 114, 178], 0.16, 0.59),
                    c_sh("r", "R", PadButton::RightTrigger, [118, 114, 178], 0.84, 0.59),
                    c_dpad(0.22, 0.76),
                    c_btn("b", "B", PadButton::South, [132, 128, 214], 0.67, 0.78, 1.05),
                    c_btn("a", "A", PadButton::East, [132, 128, 214], 0.86, 0.72, 1.05),
                    c_pill("select", "SEL", PadButton::Select, [98, 96, 134], 0.39, 0.92),
                    c_pill("start", "START", PadButton::Start, [98, 96, 134], 0.61, 0.92),
                    c_menu(0.50, 0.59),
                ],
                vec![
                    c_sh("l", "L", PadButton::LeftTrigger, [118, 114, 178], 0.10, 0.18),
                    c_sh("r", "R", PadButton::RightTrigger, [118, 114, 178], 0.90, 0.18),
                    c_dpad(0.11, 0.58),
                    c_btn("b", "B", PadButton::South, [132, 128, 214], 0.83, 0.64, 1.02),
                    c_btn("a", "A", PadButton::East, [132, 128, 214], 0.93, 0.52, 1.02),
                    c_pill("select", "SEL", PadButton::Select, [98, 96, 134], 0.09, 0.88),
                    c_pill("start", "START", PadButton::Start, [98, 96, 134], 0.91, 0.88),
                    c_menu(0.10, 0.335),
                ],
            ),
            "nds" => (
                // Compact bottom deck (~27% height) so the dual vertical DS screens fill the
                // phone horizontally instead of leaving wide side margins.
                vec![
                    ControlPlacement {
                        id: "l".into(),
                        kind: ControlKind::Shoulder {
                            label: "L",
                            button: PadButton::LeftTrigger,
                            color: [104, 112, 128],
                        },
                        x: 0.14,
                        y: 0.765,
                        scale: 0.85,
                    },
                    ControlPlacement {
                        id: "r".into(),
                        kind: ControlKind::Shoulder {
                            label: "R",
                            button: PadButton::RightTrigger,
                            color: [104, 112, 128],
                        },
                        x: 0.86,
                        y: 0.765,
                        scale: 0.85,
                    },
                    ControlPlacement {
                        id: "dpad".into(),
                        kind: ControlKind::Dpad,
                        x: 0.19,
                        y: 0.875,
                        scale: 0.82,
                    },
                    c_btn("y", "Y", PadButton::West, [84, 146, 224], 0.705, 0.875, 0.76),
                    c_btn("x", "X", PadButton::North, [84, 146, 224], 0.81, 0.822, 0.76),
                    c_btn("b", "B", PadButton::South, [84, 146, 224], 0.81, 0.928, 0.76),
                    c_btn("a", "A", PadButton::East, [84, 146, 224], 0.915, 0.875, 0.76),
                    ControlPlacement {
                        id: "select".into(),
                        kind: ControlKind::Pill {
                            label: "SEL",
                            button: PadButton::Select,
                            color: [90, 96, 110],
                        },
                        x: 0.41,
                        y: 0.955,
                        scale: 0.82,
                    },
                    ControlPlacement {
                        id: "start".into(),
                        kind: ControlKind::Pill {
                            label: "START",
                            button: PadButton::Start,
                            color: [90, 96, 110],
                        },
                        x: 0.59,
                        y: 0.955,
                        scale: 0.82,
                    },
                    ControlPlacement {
                        id: "menu".into(),
                        kind: ControlKind::Menu,
                        x: 0.50,
                        y: 0.765,
                        scale: 0.88,
                    },
                ],
                vec![
                    c_sh("l", "L", PadButton::LeftTrigger, [104, 112, 128], 0.10, 0.18),
                    c_sh("r", "R", PadButton::RightTrigger, [104, 112, 128], 0.90, 0.18),
                    c_dpad(0.105, 0.58),
                    c_btn("y", "Y", PadButton::West, [84, 146, 224], 0.835, 0.58, 0.90),
                    c_btn("x", "X", PadButton::North, [84, 146, 224], 0.895, 0.44, 0.90),
                    c_btn("b", "B", PadButton::South, [84, 146, 224], 0.895, 0.72, 0.90),
                    c_btn("a", "A", PadButton::East, [84, 146, 224], 0.955, 0.58, 0.90),
                    c_pill("select", "SEL", PadButton::Select, [90, 96, 110], 0.10, 0.88),
                    c_pill("start", "START", PadButton::Start, [90, 96, 110], 0.90, 0.88),
                    c_menu(0.50, 0.08),
                ],
            ),
            "neogeo" => (
                vec![
                    c_dpad(0.20, 0.76),
                    // Iconic SNK 4-button Neo Geo rainbow arc
                    c_btn("a", "A", PadButton::South, [218, 52, 56], 0.56, 0.82, 0.92),
                    c_btn("b", "B", PadButton::East, [228, 186, 44], 0.68, 0.75, 0.92),
                    c_btn("c", "C", PadButton::West, [56, 178, 86], 0.80, 0.70, 0.92),
                    c_btn("d", "D", PadButton::North, [54, 124, 228], 0.92, 0.67, 0.92),
                    c_pill("select", "COIN", PadButton::Select, [96, 92, 82], 0.39, 0.92),
                    c_pill("start", "START", PadButton::Start, [96, 92, 82], 0.61, 0.92),
                    c_menu(0.50, 0.59),
                ],
                vec![
                    c_dpad(0.105, 0.58),
                    c_btn("a", "A", PadButton::South, [218, 52, 56], 0.82, 0.68, 0.88),
                    c_btn("b", "B", PadButton::East, [228, 186, 44], 0.87, 0.54, 0.88),
                    c_btn("c", "C", PadButton::West, [56, 178, 86], 0.92, 0.42, 0.88),
                    c_btn("d", "D", PadButton::North, [54, 124, 228], 0.96, 0.30, 0.88),
                    c_pill("select", "COIN", PadButton::Select, [96, 92, 82], 0.09, 0.88),
                    c_pill("start", "START", PadButton::Start, [96, 92, 82], 0.91, 0.88),
                    c_menu(0.08, 0.14),
                ],
            ),
            "sms" | "sg1000" | "lynx" | "atari2600" | "colecovision" | "odyssey2" => {
                let (b1, b2, col) = match system {
                    "sms" => ("1", "2", [214, 58, 52]),
                    "sg1000" => ("1", "2", [56, 172, 188]),
                    "lynx" => ("B", "A", [216, 114, 42]),
                    "atari2600" => ("FIRE", "B", [220, 110, 38]),
                    "colecovision" => ("L", "R", [214, 150, 44]),
                    _ => ("ACT", "B", [194, 72, 64]),
                };
                (
                    vec![
                        c_dpad(0.22, 0.74),
                        c_btn("b1", b1, PadButton::South, col, 0.67, 0.76, 1.05),
                        c_btn("b2", b2, PadButton::East, col, 0.86, 0.72, 1.05),
                        c_pill("select", "SEL", PadButton::Select, [90, 94, 104], 0.39, 0.91),
                        c_pill("start", "START", PadButton::Start, [90, 94, 104], 0.61, 0.91),
                        c_menu(0.50, 0.60),
                    ],
                    vec![
                        c_dpad(0.11, 0.58),
                        c_btn("b1", b1, PadButton::South, col, 0.83, 0.63, 1.05),
                        c_btn("b2", b2, PadButton::East, col, 0.93, 0.53, 1.05),
                        c_pill("select", "SEL", PadButton::Select, [90, 94, 104], 0.09, 0.87),
                        c_pill("start", "START", PadButton::Start, [90, 94, 104], 0.91, 0.87),
                        c_menu(0.08, 0.14),
                    ],
                )
            }
            "vectrex" => (
                vec![
                    c_stick("stick_l", StickId::Left, false, 0.21, 0.75),
                    c_btn("b1", "1", PadButton::West, [96, 198, 224], 0.57, 0.77, 0.88),
                    c_btn("b2", "2", PadButton::South, [96, 198, 224], 0.69, 0.77, 0.88),
                    c_btn("b3", "3", PadButton::East, [96, 198, 224], 0.81, 0.77, 0.88),
                    c_btn("b4", "4", PadButton::North, [96, 198, 224], 0.93, 0.77, 0.88),
                    c_pill("start", "START", PadButton::Start, [84, 92, 104], 0.50, 0.92),
                    c_menu(0.50, 0.59),
                ],
                vec![
                    c_stick("stick_l", StickId::Left, false, 0.105, 0.58),
                    c_btn("b1", "1", PadButton::West, [96, 198, 224], 0.83, 0.44, 0.86),
                    c_btn("b2", "2", PadButton::South, [96, 198, 224], 0.93, 0.44, 0.86),
                    c_btn("b3", "3", PadButton::East, [96, 198, 224], 0.83, 0.66, 0.86),
                    c_btn("b4", "4", PadButton::North, [96, 198, 224], 0.93, 0.66, 0.86),
                    c_pill("start", "START", PadButton::Start, [84, 92, 104], 0.90, 0.88),
                    c_menu(0.08, 0.14),
                ],
            ),
            // WonderSwan, Intellivision, and any fallback console
            _ => (
                vec![
                    c_dpad(0.21, 0.76),
                    c_btn("y", "Y", PadButton::West, [84, 164, 214], 0.64, 0.75, 0.94),
                    c_btn("x", "X", PadButton::North, [84, 164, 214], 0.77, 0.67, 0.94),
                    c_btn("b", "B", PadButton::South, [84, 164, 214], 0.77, 0.83, 0.94),
                    c_btn("a", "A", PadButton::East, [84, 164, 214], 0.90, 0.75, 0.94),
                    c_pill("select", "SEL", PadButton::Select, [88, 96, 108], 0.39, 0.92),
                    c_pill("start", "START", PadButton::Start, [88, 96, 108], 0.61, 0.92),
                    c_menu(0.50, 0.59),
                ],
                vec![
                    c_dpad(0.105, 0.58),
                    c_btn("y", "Y", PadButton::West, [84, 164, 214], 0.835, 0.58, 0.90),
                    c_btn("x", "X", PadButton::North, [84, 164, 214], 0.895, 0.44, 0.90),
                    c_btn("b", "B", PadButton::South, [84, 164, 214], 0.895, 0.72, 0.90),
                    c_btn("a", "A", PadButton::East, [84, 164, 214], 0.955, 0.58, 0.90),
                    c_pill("select", "SEL", PadButton::Select, [88, 96, 108], 0.10, 0.88),
                    c_pill("start", "START", PadButton::Start, [88, 96, 108], 0.90, 0.88),
                    c_menu(0.08, 0.14),
                ],
            ),
        };
        Self {
            pad,
            tall,
            portrait,
            landscape,
            portrait_screen: None,
            landscape_screen: None,
            portrait_bezel: None,
            landscape_bezel: None,
        }
    }
}

impl TouchLayout {
    /// The default layout of a system, with its first controller.
    #[must_use]
    pub fn default_for(system: &str) -> Self {
        let system = canonical_system(system);
        let shapes: &[bool] = if has_tall(system) { &[false, true] } else { &[false] };
        let all = pads(system).iter().map(|pad| pad.id);
        let others = shapes.iter().flat_map(|&tall| all.clone().map(move |pad| (pad, tall)));
        let usual = usual_pad(system);
        let others = others.filter(|&(pad, tall)| pad != usual || tall);
        let first = PadMap::default_for(system, usual, false);
        Self {
            system: system.to_owned(),
            pad: first.pad,
            auto: true,
            tall: false,
            analog: false,
            said: String::new(),
            dpad: false,
            others: others.map(|(pad, tall)| PadMap::default_for(system, pad, tall)).collect(),
            enabled: true,
            mode: TouchMode::Overlay,
            opacity: 0.64,
            portrait: first.portrait,
            landscape: first.landscape,
            portrait_screen: None,
            landscape_screen: None,
            portrait_bezel: None,
            landscape_bezel: None,
        }
    }

    /// The controller that is shown, or nothing for a system with only one.
    #[must_use]
    pub fn pad(&self) -> Option<TouchPad> {
        pads(&self.system).iter().find(|pad| pad.id == self.pad).copied()
    }

    /// The controller that the player chose, or nothing when the game decides.
    #[must_use]
    pub fn chosen(&self) -> Option<TouchPad> {
        if self.auto { None } else { self.pad() }
    }

    /// What the player's choice is called: a controller, or Auto with the one that is shown.
    #[must_use]
    pub fn choice_label(&self) -> String {
        match (self.pad(), self.auto) {
            (Some(pad), true) => format!("Auto ({})", pad.label),
            (Some(pad), false) => pad.label.to_owned(),
            (None, _) => String::new(),
        }
    }

    /// The player's next choice: Auto, and then each controller.
    pub fn choose_next(&mut self) {
        let all = pads(&self.system);
        let next = match self.chosen() {
            None => all.first(),
            Some(pad) => all.iter().skip_while(|one| **one != pad).nth(1),
        };
        self.choose(next.map(|pad| pad.id));
    }

    /// Shows this controller from now on, or the one that the game reads.
    pub fn choose(&mut self, pad: Option<&str>) {
        self.auto = !pad.is_some_and(|pad| self.show(pad, self.tall));
    }

    /// **Shows the controller that the game reads**, unless the player chose one. `true` when that
    /// is another one than before: what is pressed and drawn is not its.
    ///
    /// After the name, `-analog` says that the game reads a stick's way. After a `;` come those of the
    /// controls that only some games have, with what they are called: `drive;brake;x1=turbo`.
    pub fn follow(&mut self, game: Option<&str>) -> bool {
        let Some(game) = game else { return false };
        let name = game.split(';').next().unwrap_or(game);
        let pad = name.strip_suffix("-analog").unwrap_or(name);
        let before = (self.pad, std::mem::take(&mut self.said));
        self.analog = pad.len() != name.len() || matches!(pad, "gun" | "drive" | "drive-gun");
        game.clone_into(&mut self.said);
        if self.auto {
            self.show(pad, self.tall);
        }
        let has = |said: &str| said.split_once(';').map(|(_, has)| has.to_owned());
        (self.pad, has(&self.said)) != (before.0, has(&before.1))
    }

    /// What the game calls one of the controls, or nothing when it does not have it.
    fn called(&self, id: &str) -> Option<&str> {
        let mut parts = self.said.split(';');
        let of_this = parts.next().is_some_and(|name| name == self.pad);
        if !of_this || !self.said.contains(';') || !OPTIONAL.contains(&id) {
            return Some("");
        }
        parts.find_map(|part| {
            let (name, label) = part.split_once('=').unwrap_or((part, ""));
            (name == id).then_some(label)
        })
    }

    /// The controls as they are in this game: those that it has, with its own words on them.
    fn dressed(&self, orientation: TouchOrientation) -> Vec<ControlPlacement> {
        let here = self.controls(orientation).iter().filter_map(|control| {
            let label = self.called(&control.id)?;
            let mut control = control.clone();
            match &mut control.kind {
                ControlKind::Ball { right: false, stick } => *stick = self.analog,
                ControlKind::Circle { label: is, .. }
                | ControlKind::Shoulder { label: is, .. }
                | ControlKind::Pedal { label: is, .. }
                    if !label.is_empty() =>
                {
                    *is = kept(&label.to_uppercase());
                }
                _ => {}
            }
            Some(control)
        });
        here.collect()
    }

    /// Whether a touch on the picture is a shot at that place.
    fn aims(&self) -> bool {
        matches!(self.pad, "gun" | "drive-gun")
    }

    /// Shows the controls for a game's picture of this shape. `true` when those are others.
    pub fn fit(&mut self, shape: f32) -> bool {
        let tall = has_tall(&self.system) && shape < 1.0;
        tall != self.tall && self.show(self.pad, tall)
    }

    /// The shape of a game's picture where none runs.
    #[must_use]
    pub fn shape(&self) -> f32 {
        if self.tall { 3.0 / 4.0 } else { console_theme(&self.system).aspect }
    }

    /// Which shape of picture the controls are for, for a system whose games have both.
    #[must_use]
    pub fn shape_label(&self) -> Option<&'static str> {
        has_tall(&self.system).then_some(if self.tall { "Vertical" } else { "Wide" })
    }

    /// Goes to the controls for the other shape of picture.
    pub fn turn_shape(&mut self) {
        self.fit(if self.tall { 4.0 / 3.0 } else { 3.0 / 4.0 });
    }

    /// What an arcade game is steered with here.
    #[must_use]
    pub fn steers_label(&self) -> Option<&'static str> {
        has_tall(&self.system).then_some(if self.dpad { "D-Pad" } else { "Joystick" })
    }

    /// Goes from the joystick to the D-pad, or back.
    pub fn turn_steering(&mut self) {
        self.dpad = !self.dpad;
        let kind = if self.dpad { ControlKind::Dpad } else { BALL };
        let others = self.others.iter_mut().flat_map(|map| [&mut map.portrait, &mut map.landscape]);
        for controls in others.chain([&mut self.portrait, &mut self.landscape]) {
            controls.iter_mut().filter(|c| c.id == STEERS).for_each(|c| c.kind = kind);
        }
    }

    /// The share of the screen that the bezel takes when the player did not size it.
    #[must_use]
    pub fn usual_bezel(&self, orientation: TouchOrientation) -> f32 {
        match orientation {
            TouchOrientation::Portrait if self.tall => 1.0 - TALL_PICTURE,
            // Three buttons side by side need more room.
            TouchOrientation::Landscape if has_tall(&self.system) => match self.pad {
                "5" | "6" => 0.26,
                "3" | "drive" | "gun" | "drive-gun" | "aim" => 0.235,
                _ => 0.215,
            },
            _ => default_bezel_ratio(&self.system, orientation),
        }
    }

    /// Puts a controller's map into the fields, and the one that was there aside.
    fn show(&mut self, pad: &str, tall: bool) -> bool {
        if (self.pad, self.tall) == (pad, tall) {
            return !pad.is_empty();
        }
        let Some(at) = self.others.iter().position(|m| (m.pad, m.tall) == (pad, tall)) else {
            return false;
        };
        let map = self.others.remove(at);
        let shown = self.put(map);
        self.others.push(shown);
        self.others.sort_by_key(|map| (map.tall, map.pad));
        true
    }

    /// Takes a map into the fields, and gives the one that was there.
    fn put(&mut self, map: PadMap) -> PadMap {
        PadMap {
            pad: std::mem::replace(&mut self.pad, map.pad),
            tall: std::mem::replace(&mut self.tall, map.tall),
            portrait: std::mem::replace(&mut self.portrait, map.portrait),
            landscape: std::mem::replace(&mut self.landscape, map.landscape),
            portrait_screen: std::mem::replace(&mut self.portrait_screen, map.portrait_screen),
            landscape_screen: std::mem::replace(&mut self.landscape_screen, map.landscape_screen),
            portrait_bezel: std::mem::replace(&mut self.portrait_bezel, map.portrait_bezel),
            landscape_bezel: std::mem::replace(&mut self.landscape_bezel, map.landscape_bezel),
        }
    }

    /// Coordinate map file path inside `<data_dir>/touch/<system>.txt`.
    #[must_use]
    pub fn path(data_dir: &Path, system: &str) -> PathBuf {
        data_dir.join("touch").join(format!("{}.txt", canonical_system(system)))
    }

    /// Active control list for `orientation`.
    #[must_use]
    pub fn controls(&self, orientation: TouchOrientation) -> &[ControlPlacement] {
        match orientation {
            TouchOrientation::Portrait => &self.portrait,
            TouchOrientation::Landscape => &self.landscape,
        }
    }

    /// Mutable active control list for `orientation`.
    pub fn controls_mut(&mut self, orientation: TouchOrientation) -> &mut Vec<ControlPlacement> {
        match orientation {
            TouchOrientation::Portrait => &mut self.portrait,
            TouchOrientation::Landscape => &mut self.landscape,
        }
    }

    /// Optional custom screen placement for `orientation`.
    #[must_use]
    pub fn screen(&self, orientation: TouchOrientation) -> Option<ScreenPlacement> {
        match orientation {
            TouchOrientation::Portrait => self.portrait_screen,
            TouchOrientation::Landscape => self.landscape_screen,
        }
    }

    /// Sets custom screen placement for `orientation`.
    pub fn set_screen(&mut self, orientation: TouchOrientation, screen: Option<ScreenPlacement>) {
        match orientation {
            TouchOrientation::Portrait => self.portrait_screen = screen,
            TouchOrientation::Landscape => self.landscape_screen = screen,
        }
    }

    /// Optional custom bezel surface size fraction for `orientation`.
    #[must_use]
    pub fn bezel_ratio(&self, orientation: TouchOrientation) -> Option<f32> {
        match orientation {
            TouchOrientation::Portrait => self.portrait_bezel,
            TouchOrientation::Landscape => self.landscape_bezel,
        }
    }

    /// Sets custom bezel surface size fraction for `orientation`.
    pub fn set_bezel_ratio(&mut self, orientation: TouchOrientation, ratio: Option<f32>) {
        let clamped = ratio.map(|r| match orientation {
            TouchOrientation::Portrait => r.clamp(0.12, 0.64),
            TouchOrientation::Landscape => r.clamp(0.08, 0.34),
        });
        match orientation {
            TouchOrientation::Portrait => self.portrait_bezel = clamped,
            TouchOrientation::Landscape => self.landscape_bezel = clamped,
        }
    }

    /// Resets placements, screen position, and bezel size for `orientation` back to default.
    pub fn reset_orientation(&mut self, orientation: TouchOrientation) {
        let mut def = PadMap::default_for(canonical_system(&self.system), self.pad, self.tall);
        if self.dpad {
            let all = def.portrait.iter_mut().chain(&mut def.landscape);
            all.filter(|c| c.id == STEERS).for_each(|c| c.kind = ControlKind::Dpad);
        }
        match orientation {
            TouchOrientation::Portrait => {
                self.portrait = def.portrait;
                self.portrait_screen = None;
                self.portrait_bezel = None;
            }
            TouchOrientation::Landscape => {
                self.landscape = def.landscape;
                self.landscape_screen = None;
                self.landscape_bezel = None;
            }
        }
    }

    /// Reads `<data_dir>/touch/<system>.txt` overlaid onto the system default.
    #[must_use]
    pub fn read(data_dir: &Path, system: &str) -> Self {
        match crate::texts::read(&Self::path(data_dir, system)) {
            Some(raw) => Self::parse(system, &raw),
            None => Self::default_for(system),
        }
    }

    /// Parses a touch coordinate map string overlaid onto the system default.
    #[must_use]
    pub fn parse(system: &str, raw: &str) -> Self {
        let mut layout = Self::default_for(system);
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "enabled" => {
                    layout.enabled =
                        !matches!(v.to_ascii_lowercase().as_str(), "false" | "0" | "off" | "no");
                }
                "mode" => {
                    if let Some(m) = TouchMode::parse(v) {
                        layout.mode = m;
                    }
                }
                "opacity" => {
                    if let Ok(op) = v.parse::<f32>()
                        && op.is_finite()
                    {
                        layout.opacity = op.clamp(0.25, 0.95);
                    }
                }
                "controller" => layout.choose((v != "auto").then_some(v)),
                "steering" => {
                    if has_tall(system) && (v == "dpad") != layout.dpad {
                        layout.turn_steering();
                    }
                }
                // A controller's own lines have its name first. Those of a system with only one
                // have none, and neither do old files, whose controls are others.
                _ => match k.split_once('.') {
                    Some(("portrait", id)) if layout.pad.is_empty() => {
                        layout.line(TouchOrientation::Portrait, id, v);
                    }
                    Some(("landscape", id)) if layout.pad.is_empty() => {
                        layout.line(TouchOrientation::Landscape, id, v);
                    }
                    Some((name, rest)) if !layout.pad.is_empty() => {
                        let (pad, tall) = match name.strip_suffix("-tall") {
                            Some(pad) => (pad, true),
                            None => (name, false),
                        };
                        let (shown, was_tall) = (layout.pad, layout.tall);
                        if layout.show(pad, tall) {
                            match rest.split_once('.') {
                                Some(("portrait", id)) => {
                                    layout.line(TouchOrientation::Portrait, id, v);
                                }
                                Some(("landscape", id)) => {
                                    layout.line(TouchOrientation::Landscape, id, v);
                                }
                                _ => {}
                            }
                            layout.show(shown, was_tall);
                        }
                    }
                    _ => {}
                },
            }
        }
        layout
    }

    /// One line of the shown controller's map: where something is, or how large.
    fn line(&mut self, orient: TouchOrientation, id: &str, value: &str) {
        let parts: Vec<f32> =
            value.split(',').filter_map(|p| p.trim().parse::<f32>().ok()).collect();
        if !parts.iter().all(|n| n.is_finite()) {
            return;
        }
        match (id, parts.as_slice()) {
            ("screen", &[x, y, ref rest @ ..]) => {
                let scale = rest.first().copied().unwrap_or(1.0).clamp(0.25, 1.0);
                let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
                self.set_screen(orient, Some(ScreenPlacement { x, y, scale }));
            }
            ("bezel", &[ratio, ..]) => self.set_bezel_ratio(orient, Some(ratio)),
            (_, &[x, y, ref rest @ ..]) => {
                if let Some(ctrl) = self.controls_mut(orient).iter_mut().find(|c| c.id == id) {
                    ctrl.x = x.clamp(0.03, 0.97);
                    ctrl.y = y.clamp(0.03, 0.97);
                    if let Some(scale) = rest.first() {
                        ctrl.scale = scale.clamp(0.55, 1.75);
                    }
                }
            }
            _ => {}
        }
    }

    /// Formats the coordinate map into its portable text representation.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# emuforge touch controller coordinate map ({})", self.system);
        let _ = writeln!(out, "enabled = {}", if self.enabled { "true" } else { "false" });
        let _ = writeln!(out, "mode = {}", self.mode.as_str());
        let _ = writeln!(out, "opacity = {:.2}", self.opacity.clamp(0.25, 0.95));
        let shown = PadMap::of(self);
        if self.pad.is_empty() {
            shown.write(&mut out, "");
            return out;
        }
        let _ = writeln!(out, "controller = {}", if self.auto { "auto" } else { self.pad });
        if has_tall(&self.system) {
            let _ = writeln!(out, "steering = {}", if self.dpad { "dpad" } else { "joystick" });
        }
        // Those that are as they come are not written: there are many, and they can get better.
        let system = canonical_system(&self.system);
        for map in std::iter::once(&shown).chain(&self.others) {
            let mut usual = PadMap::default_for(system, map.pad, map.tall);
            for (is, map) in (usual.portrait.iter_mut().zip(&map.portrait))
                .chain(usual.landscape.iter_mut().zip(&map.landscape))
            {
                is.kind = map.kind;
            }
            if *map != usual {
                map.write(&mut out, &map.name());
            }
        }
        out
    }

    /// Saves the coordinate map cleanly to `<data_dir>/touch/<system>.txt`.
    ///
    /// # Errors
    /// Returns an I/O error if the directory or file cannot be written.
    pub fn write(&self, data_dir: &Path) -> std::io::Result<()> {
        let path = Self::path(data_dir, &self.system);
        crate::texts::write(&path, &self.to_text())
    }

    /// Pixel center `(cx, cy)` and half-extents `(rx, ry)` of `ctrl` inside `vp`.
    #[must_use]
    pub fn control_bounds(ctrl: &ControlPlacement, vp: &ViewportLayout) -> (f32, f32, f32, f32) {
        let cx = vp.safe[0] + ctrl.x * vp.safe[2];
        let cy = vp.safe[1] + ctrl.y * vp.safe[3];
        let s = vp.unit * ctrl.scale;
        let (rx, ry) = match ctrl.kind {
            ControlKind::Dpad => (52.0 * s, 52.0 * s),
            ControlKind::Stick { .. } | ControlKind::Ball { .. } => (48.0 * s, 48.0 * s),
            ControlKind::Pedal { .. } => (30.0 * s, 46.0 * s),
            ControlKind::Circle { .. } => (27.0 * s, 27.0 * s),
            ControlKind::Pill { .. } => (30.0 * s, 14.0 * s),
            ControlKind::Shoulder { .. } => (38.0 * s, 17.0 * s),
            ControlKind::Menu => (19.0 * s, 15.0 * s),
        };
        (cx, cy, rx, ry)
    }

    /// Finds the topmost control hit at window pixel `pos` (with generous touch slop).
    #[must_use]
    pub fn hit_test(&self, pos: (f32, f32), vp: &ViewportLayout, slop: f32) -> Option<usize> {
        let controls = self.controls(vp.orientation);
        let here = controls.iter().enumerate().rev().filter(|(_, c)| self.called(&c.id).is_some());
        here.into_iter().find_map(|(idx, ctrl)| {
            let (cx, cy, rx, ry) = Self::control_bounds(ctrl, vp);
            let dx = (pos.0 - cx).abs();
            let dy = (pos.1 - cy).abs();
            let hit = match ctrl.kind {
                ControlKind::Circle { .. }
                | ControlKind::Stick { .. }
                | ControlKind::Ball { .. } => {
                    let r = rx.max(ry) + slop;
                    dx * dx + dy * dy <= r * r
                }
                _ => dx <= rx + slop && dy <= ry + slop,
            };
            hit.then_some(idx)
        })
    }
}

impl TouchLayout {
    /// The joystick, where a thumb goes down in its part of the screen: its half of it, and on an
    /// upright screen below the picture. Where a touch on the picture is a shot, only beside it.
    fn joystick_at(&self, pos: (f32, f32), vp: &ViewportLayout) -> Option<usize> {
        let (x, y) = pos;
        let [left, top, width, height] = vp.safe;
        let (part, above) = match vp.orientation {
            TouchOrientation::Portrait => {
                (0.5, (vp.game_rect[1] + vp.game_rect[3]).max(top + height * 0.55))
            }
            TouchOrientation::Landscape => (0.42, top + height * 0.16),
        };
        if y < above || (self.aims() && on_picture(pos, vp).is_some()) {
            return None;
        }
        let across = (x - left) / width;
        self.controls(vp.orientation).iter().position(|c| match c.kind {
            ControlKind::Ball { right: false, .. } => across <= part,
            ControlKind::Ball { right: true, .. } => across >= 1.0 - part,
            _ => false,
        })
    }
}

/// Where on the game's picture that is, from 0 to 1 across and down.
fn on_picture((x, y): (f32, f32), vp: &ViewportLayout) -> Option<(f32, f32)> {
    let [left, top, width, height] = vp.game_rect;
    let (x, y) = ((x - left) / width, (y - top) / height);
    ((0.0..1.0).contains(&x) && (0.0..1.0).contains(&y)).then_some((x, y))
}

/// A finger on the picture, for a game that has a pointer: a light gun's shot, or a stylus.
#[derive(Clone, Copy, Debug)]
struct Tap {
    finger: i32,
    at: (f32, f32),
    /// How many frames the game saw it.
    frames: u32,
    held: bool,
    /// The frames before it is pressed: a gun has to point there before it fires.
    waits: u32,
    /// Whether it presses at all. A finger only moves a paddle.
    presses: bool,
}

/// Where the joystick came to, and how it is held there.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Joystick {
    middle: (f32, f32),
    /// Right and up are above 0, at most 1.
    way: [f32; 2],
}

/// Live multi-touch virtual gamepad state driven by simultaneous Android fingers.
#[derive(Clone, Debug, Default)]
pub struct TouchPadState {
    /// Active pointers keyed by Android pointer ID -> `(control_id, current_pos)`.
    fingers: HashMap<i32, (String, (f32, f32))>,
    /// Currently held digital pad buttons.
    buttons: HashSet<PadButton>,
    /// The held controls that are a button of the core's own, which no gamepad has, by its name.
    own: HashSet<String>,
    /// Currently pressed control IDs (for live press glow rendering).
    pressed_ids: HashSet<String>,
    /// The left and the right joystick, while a thumb holds them.
    joysticks: [Option<Joystick>; 2],
    /// How far each pedal is pressed, by its trigger, and where the thumb went down.
    pedals: HashMap<String, (f32, PadButton, f32)>,
    tap: Option<Tap>,
    /// Live stick deflections `(x, y)` in `-1.0..=1.0` (up and right positive).
    sticks: [[f32; 2]; 2],
    /// Whether the state visually changed since the last render.
    dirty: bool,
}

impl TouchPadState {
    /// Clears all active fingers and inputs (e.g. when pausing or losing focus).
    pub fn clear(&mut self) {
        if !self.fingers.is_empty() || !self.pressed_ids.is_empty() {
            self.fingers.clear();
            self.buttons.clear();
            self.own.clear();
            self.joysticks = [None; 2];
            self.pedals.clear();
            self.pressed_ids.clear();
            self.sticks = [[0.0; 2]; 2];
            self.dirty = true;
        }
    }

    /// **What a finger on the picture is to the game in this frame**: where it is, from 0 to 1 across
    /// and down, and whether it presses. It is to be asked once for each frame: a short tap is seen
    /// for a few of them.
    pub fn tapped(&mut self) -> Option<((f32, f32), bool)> {
        const SHORTEST: u32 = 4;
        let tap = self.tap.as_mut()?;
        tap.frames += 1;
        let (at, frames) = (tap.at, tap.frames);
        let pressed = tap.presses && frames > tap.waits;
        if !tap.held && frames >= tap.waits + SHORTEST {
            self.tap = None;
        }
        Some((at, pressed))
    }

    /// Whether a button of the core's own is held, by its name.
    #[must_use]
    pub fn holds(&self, button: &str) -> bool {
        self.own.contains(button)
    }

    /// Whether the visual overlay should be redrawn without clearing the flag.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Whether the visual overlay should be redrawn.
    #[must_use]
    pub fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    /// 4-bit mask of active D-pad cardinal directions (Up, Down, Left, Right).
    #[must_use]
    pub fn dpad_bits(&self) -> u8 {
        u8::from(self.buttons.contains(&PadButton::DPadUp))
            | (u8::from(self.buttons.contains(&PadButton::DPadDown)) << 1)
            | (u8::from(self.buttons.contains(&PadButton::DPadLeft)) << 2)
            | (u8::from(self.buttons.contains(&PadButton::DPadRight)) << 3)
    }

    /// Marks the overlay dirty (e.g. after resize or rotation).
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Registers a new finger down; returns `true` if the in-game Menu button was tapped.
    pub fn pointer_down(
        &mut self,
        pointer_id: i32,
        pos: (f32, f32),
        layout: &TouchLayout,
        vp: &ViewportLayout,
    ) -> bool {
        if let Some(tap) = self.tap.as_mut().filter(|tap| tap.finger == pointer_id) {
            tap.held = false;
        }
        let slop = 10.0 * vp.unit;
        let hit = layout.hit_test(pos, vp, slop).or_else(|| layout.joystick_at(pos, vp));
        let Some(idx) = hit else {
            if let Some(at) = on_picture(pos, vp)
                && self.tap.is_none_or(|tap| !tap.held)
            {
                let presses = layout.aims() || !has_tall(&layout.system);
                let waits = if layout.aims() { 2 } else { 0 };
                let finger = pointer_id;
                self.tap = Some(Tap { finger, at, frames: 0, held: true, waits, presses });
            }
            return false;
        };
        let ctrl = &layout.controls(vp.orientation)[idx];
        if matches!(ctrl.kind, ControlKind::Menu) {
            return true;
        }
        match ctrl.kind {
            ControlKind::Ball { right, .. } => {
                if self.fingers.values().any(|(id, _)| *id == ctrl.id) {
                    return false;
                }
                let held = Joystick { middle: pos, way: [0.0; 2] };
                self.joysticks[usize::from(right)] = Some(held);
            }
            ControlKind::Pedal { button, .. } => {
                self.pedals.insert(ctrl.id.clone(), (pos.1, button, 1.0));
            }
            _ => {}
        }
        self.fingers.insert(pointer_id, (ctrl.id.clone(), pos));
        self.recompute(layout, vp);
        false
    }

    /// Updates a moving finger (supports 8-way D-pad sliding, smooth analog stick drag, and
    /// thumb-rolling across adjacent face buttons).
    pub fn pointer_move(
        &mut self,
        pointer_id: i32,
        pos: (f32, f32),
        layout: &TouchLayout,
        vp: &ViewportLayout,
    ) {
        if let Some(tap) = &mut self.tap
            && tap.finger == pointer_id
            && tap.held
        {
            if let Some(at) = on_picture(pos, vp) {
                tap.at = at;
            }
            return;
        }
        let Some((id, _)) = self.fingers.get(&pointer_id).cloned() else {
            return;
        };
        let controls = layout.controls(vp.orientation);
        let keeps = |kind| {
            matches!(
                kind,
                ControlKind::Dpad
                    | ControlKind::Stick { .. }
                    | ControlKind::Ball { .. }
                    | ControlKind::Pedal { .. }
            )
        };
        let is_locked = controls.iter().any(|c| c.id == id && keeps(c.kind));
        if is_locked {
            self.fingers.insert(pointer_id, (id, pos));
        } else if let Some(idx) = layout.hit_test(pos, vp, 8.0 * vp.unit) {
            let next = &controls[idx];
            if !matches!(next.kind, ControlKind::Menu) && !keeps(next.kind) {
                self.fingers.insert(pointer_id, (next.id.clone(), pos));
            }
        } else {
            self.fingers.insert(pointer_id, (id, pos));
        }
        self.recompute(layout, vp);
    }

    /// Releases a lifted finger.
    pub fn pointer_up(&mut self, pointer_id: i32, layout: &TouchLayout, vp: &ViewportLayout) {
        if let Some(tap) = &mut self.tap
            && tap.finger == pointer_id
        {
            tap.held = false;
        }
        if self.fingers.remove(&pointer_id).is_some() {
            self.recompute(layout, vp);
        }
    }

    fn recompute(&mut self, layout: &TouchLayout, vp: &ViewportLayout) {
        let prev_ids = self.pressed_ids.clone();
        let prev_sticks = self.sticks;
        let prev_dpad = self.dpad_bits();
        let prev_joysticks = self.joysticks;
        let mut joysticks = std::mem::take(&mut self.joysticks);
        let prev_pedals: Vec<_> = self.pedals.values().map(|pedal| pedal.2).collect();
        let fingers = &self.fingers;
        self.pedals.retain(|id, _| fingers.values().any(|(held, _)| held == id));
        self.buttons.clear();
        self.own.clear();
        self.pressed_ids.clear();
        self.sticks = [[0.0; 2]; 2];

        let controls = layout.controls(vp.orientation);
        for (id, pos) in self.fingers.values() {
            let Some(ctrl) = controls.iter().find(|c| c.id == *id) else { continue };
            let (cx, cy, rx, ry) = TouchLayout::control_bounds(ctrl, vp);
            match ctrl.kind {
                ControlKind::Dpad => {
                    self.pressed_ids.insert(ctrl.id.clone());
                    let dx = pos.0 - cx;
                    let dy = pos.1 - cy;
                    let dead = rx * 0.18;
                    if dx.hypot(dy) >= dead {
                        let angle = dy.atan2(dx).to_degrees();
                        // 8-way sectors (67.5-degree overlap per cardinal for effortless diagonals).
                        if (-67.5..=67.5).contains(&angle) {
                            self.buttons.insert(PadButton::DPadRight);
                        }
                        if angle >= 112.5 || angle <= -112.5 {
                            self.buttons.insert(PadButton::DPadLeft);
                        }
                        if (22.5..=157.5).contains(&angle) {
                            self.buttons.insert(PadButton::DPadDown);
                        }
                        if (-157.5..=-22.5).contains(&angle) {
                            self.buttons.insert(PadButton::DPadUp);
                        }
                    }
                }
                ControlKind::Pedal { button, .. } => {
                    self.pressed_ids.insert(ctrl.id.clone());
                    let pedal = self.pedals.entry(ctrl.id.clone()).or_insert((pos.1, button, 1.0));
                    pedal.2 = (1.0 - (pos.1 - pedal.0) / (ry * 1.5)).clamp(0.1, 1.0);
                    // A trigger is a button too from the middle on.
                    if pedal.2 >= 0.5 {
                        self.buttons.insert(button);
                    }
                }
                ControlKind::Ball { right, .. } => {
                    self.pressed_ids.insert(ctrl.id.clone());
                    let side = usize::from(right);
                    let held =
                        joysticks[side].get_or_insert(Joystick { middle: (cx, cy), way: [0.0; 2] });
                    let r = rx.max(1.0);
                    let (mut dx, mut dy) = (pos.0 - held.middle.0, pos.1 - held.middle.1);
                    let far = dx.hypot(dy);
                    // It stays where the thumb went down, however far that goes.
                    if far > r {
                        (dx, dy) = (dx * r / far, dy * r / far);
                    }
                    held.way = [dx / r, -dy / r];
                    self.joysticks[side] = Some(*held);
                    if layout.analog && !right {
                        self.sticks[0] = held.way;
                    } else if far >= r * 0.24 {
                        // The corners are narrower than the four sides: many games read only those.
                        let angle = dy.atan2(dx).to_degrees();
                        let near = |side: f32| {
                            let off = (angle - side).abs();
                            off.min(360.0 - off) <= 60.0
                        };
                        let ways = if right {
                            [PadButton::East, PadButton::South, PadButton::West, PadButton::North]
                        } else {
                            [
                                PadButton::DPadRight,
                                PadButton::DPadDown,
                                PadButton::DPadLeft,
                                PadButton::DPadUp,
                            ]
                        };
                        for (side, button) in [0.0, 90.0, 180.0, -90.0].into_iter().zip(ways) {
                            if near(side) {
                                self.buttons.insert(button);
                            }
                        }
                    }
                }
                ControlKind::Stick { stick, .. } => {
                    self.pressed_ids.insert(ctrl.id.clone());
                    let r = rx.max(ry).max(1.0);
                    let mut nx = (pos.0 - cx) / r;
                    let mut ny = -(pos.1 - cy) / r; // up is positive in PadRead
                    let mag = nx.hypot(ny);
                    if mag > 1.0 {
                        nx /= mag;
                        ny /= mag;
                    }
                    let slot = usize::from(stick == StickId::Right);
                    self.sticks[slot] = [nx, ny];
                    if layout.pad == "aim" && mag >= 0.85 && layout.called(AIM_FIRES).is_some() {
                        self.buttons.insert(PadButton::South);
                    }
                }
                ControlKind::Circle { button, stick_dir, .. } => {
                    let r = rx.max(ry) + 14.0 * vp.unit;
                    if (pos.0 - cx).hypot(pos.1 - cy) <= r {
                        self.pressed_ids.insert(ctrl.id.clone());
                        if let Some((axis, positive)) = stick_dir {
                            let v = if positive { 1.0 } else { -1.0 };
                            match axis {
                                PadAxis::LeftStickX => self.sticks[0][0] = v,
                                PadAxis::LeftStickY => self.sticks[0][1] = v,
                                PadAxis::RightStickX => self.sticks[1][0] = v,
                                PadAxis::RightStickY => self.sticks[1][1] = v,
                                #[allow(unreachable_patterns, reason = "a browser has no others")]
                                _ => {}
                            }
                        } else if button != PadButton::Unknown {
                            self.buttons.insert(button);
                        }
                    }
                }
                ControlKind::Pill { button, .. } | ControlKind::Shoulder { button, .. } => {
                    if (pos.0 - cx).abs() <= rx + 12.0 * vp.unit
                        && (pos.1 - cy).abs() <= ry + 12.0 * vp.unit
                    {
                        self.pressed_ids.insert(ctrl.id.clone());
                        if button != PadButton::Unknown {
                            self.buttons.insert(button);
                        } else {
                            self.own.insert(ctrl.id.clone());
                        }
                    }
                }
                ControlKind::Menu => {}
            }
        }
        if self.pressed_ids != prev_ids
            || self.sticks != prev_sticks
            || self.dpad_bits() != prev_dpad
            || self.joysticks != prev_joysticks
            || !self.pedals.values().map(|pedal| pedal.2).eq(prev_pedals)
        {
            self.dirty = true;
        }
    }
}

impl PadRead for TouchPadState {
    fn is_pressed(&self, button: PadButton) -> bool {
        self.buttons.contains(&button)
    }

    fn value(&self, axis: PadAxis) -> f32 {
        match axis {
            PadAxis::LeftStickX => self.sticks[0][0],
            PadAxis::LeftStickY => self.sticks[0][1],
            PadAxis::RightStickX => self.sticks[1][0],
            PadAxis::RightStickY => self.sticks[1][1],
            #[allow(unreachable_patterns, reason = "a browser has no others")]
            _ => 0.0,
        }
    }

    fn pressure(&self, button: PadButton) -> f32 {
        if let Some((.., far)) = self.pedals.values().find(|pedal| pedal.1 == button) {
            return *far;
        }
        if self.buttons.contains(&button) { 1.0 } else { 0.0 }
    }
}

// ---------------------------------------------------------------------------
// Unified Software RGBA Renderer (shared between Android in-game overlay and
// frontend Settings WYSIWYG touch editor!)
// ---------------------------------------------------------------------------

/// Exact division by 255 for `v` in `0..=65025` (avoids hardware divide in inner pixel loops).
#[inline(always)]
fn div255(v: u32) -> u8 {
    ((v + 1 + (v >> 8)) >> 8) as u8
}

struct Painter<'a> {
    rgba: &'a mut [u8],
    w: i32,
    clip: (i32, i32, i32, i32),
}

impl<'a> Painter<'a> {
    fn new(rgba: &'a mut [u8], w: i32, h: i32) -> Self {
        Self { rgba, w, clip: (0, 0, w, h) }
    }

    fn with_clip(rgba: &'a mut [u8], w: i32, h: i32, clip: (i32, i32, i32, i32)) -> Self {
        let cx0 = clip.0.clamp(0, w);
        let cy0 = clip.1.clamp(0, h);
        let cx1 = clip.2.clamp(cx0, w);
        let cy1 = clip.3.clamp(cy0, h);
        Self { rgba, w, clip: (cx0, cy0, cx1, cy1) }
    }

    #[inline(always)]
    fn blend_px_unchecked(&mut self, x: i32, y: i32, col: [u8; 4]) {
        let sa = u32::from(col[3]);
        if sa == 0 {
            return;
        }
        let i = ((y * self.w + x) * 4) as usize;
        if sa == 255 {
            self.rgba[i..i + 4].copy_from_slice(&col);
            return;
        }
        let da = u32::from(self.rgba[i + 3]);
        if da == 0 {
            self.rgba[i..i + 4].copy_from_slice(&col);
            return;
        }
        let inv = 255 - sa;
        if da == 255 {
            self.rgba[i] = div255(u32::from(col[0]) * sa + u32::from(self.rgba[i]) * inv);
            self.rgba[i + 1] = div255(u32::from(col[1]) * sa + u32::from(self.rgba[i + 1]) * inv);
            self.rgba[i + 2] = div255(u32::from(col[2]) * sa + u32::from(self.rgba[i + 2]) * inv);
            return;
        }
        let under = u32::from(div255(da * inv));
        let out_a = sa + under;
        if out_a == 0 {
            return;
        }
        self.rgba[i] =
            ((u32::from(col[0]) * sa + u32::from(self.rgba[i]) * under) / out_a).min(255) as u8;
        self.rgba[i + 1] =
            ((u32::from(col[1]) * sa + u32::from(self.rgba[i + 1]) * under) / out_a).min(255) as u8;
        self.rgba[i + 2] =
            ((u32::from(col[2]) * sa + u32::from(self.rgba[i + 2]) * under) / out_a).min(255) as u8;
        self.rgba[i + 3] = out_a.min(255) as u8;
    }

    #[inline(always)]
    fn blend_span(&mut self, y: i32, x0: i32, x1: i32, col: [u8; 4]) {
        if x0 >= x1 || col[3] == 0 {
            return;
        }
        let row = (y * self.w * 4) as usize;
        if col[3] == 255 {
            let a = row + (x0 * 4) as usize;
            let b = row + (x1 * 4) as usize;
            self.rgba[a..b].as_chunks_mut::<4>().0.fill(col);
            return;
        }
        let sa = u32::from(col[3]);
        let inv = 255 - sa;
        let sr = u32::from(col[0]) * sa;
        let sg = u32::from(col[1]) * sa;
        let sb = u32::from(col[2]) * sa;
        let a = row + (x0 * 4) as usize;
        let b = row + (x1 * 4) as usize;
        for px in self.rgba[a..b].as_chunks_mut::<4>().0 {
            let da = u32::from(px[3]);
            if da == 0 {
                *px = col;
            } else if da == 255 {
                px[0] = div255(sr + u32::from(px[0]) * inv);
                px[1] = div255(sg + u32::from(px[1]) * inv);
                px[2] = div255(sb + u32::from(px[2]) * inv);
            } else {
                let under = u32::from(div255(da * inv));
                let out_a = (sa + under).max(1);
                px[0] = ((sr + u32::from(px[0]) * under) / out_a).min(255) as u8;
                px[1] = ((sg + u32::from(px[1]) * under) / out_a).min(255) as u8;
                px[2] = ((sb + u32::from(px[2]) * under) / out_a).min(255) as u8;
                px[3] = out_a.min(255) as u8;
            }
        }
    }

    fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: [u8; 4]) {
        if col[3] == 0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip;
        let x0 = x0.max(cx0);
        let y0 = y0.max(cy0);
        let x1 = x1.min(cx1);
        let y1 = y1.min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for y in y0..y1 {
            self.blend_span(y, x0, x1, col);
        }
    }

    fn clear_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        let (cx0, cy0, cx1, cy1) = self.clip;
        let x0 = x0.max(cx0);
        let y0 = y0.max(cy0);
        let x1 = x1.min(cx1);
        let y1 = y1.min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for y in y0..y1 {
            let row = (y * self.w * 4) as usize;
            let a = row + (x0 * 4) as usize;
            let b = row + (x1 * 4) as usize;
            self.rgba[a..b].fill(0);
        }
    }

    fn rounded_rect(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, rad: f32, col: [u8; 4]) {
        if col[3] == 0 || rx <= 0.0 || ry <= 0.0 {
            return;
        }
        let rad = rad.min(rx).min(ry).max(1.0);
        let (cx0, cy0, cx1, cy1) = self.clip;
        let x0 = ((cx - rx - 1.0).floor() as i32).max(cx0);
        let x1 = ((cx + rx + 1.0).ceil() as i32).min(cx1);
        let y0 = ((cy - ry - 1.0).floor() as i32).max(cy0);
        let y1 = ((cy + ry + 1.0).ceil() as i32).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ix = (rx - rad).max(0.0);
        let iy = (ry - rad).max(0.0);
        let r_inner = (rad - 0.3).max(0.0);
        let r_outer = rad + 0.7;
        let r_outer_sq = r_outer * r_outer;
        let r_inner_sq = r_inner * r_inner;
        for y in y0..y1 {
            let dy = ((y as f32 + 0.5 - cy).abs() - iy).max(0.0);
            if dy >= r_outer {
                continue;
            }
            // Compute exact horizontal span that is 100% covered (no corner sqrt needed).
            let span_half = if dy <= 0.0 {
                (rx - 0.3).max(0.0)
            } else if dy < r_inner {
                ix + (r_inner_sq - dy * dy).sqrt()
            } else {
                0.0
            };
            let full_x0 = ((cx - span_half).ceil() as i32).clamp(x0, x1);
            let full_x1 = ((cx + span_half).floor() as i32).clamp(full_x0, x1);
            if full_x0 < full_x1 {
                self.blend_span(y, full_x0, full_x1, col);
            }
            let dy_sq = dy * dy;
            // Left anti-aliased fringe
            for x in x0..full_x0 {
                let dx = ((x as f32 + 0.5 - cx).abs() - ix).max(0.0);
                let d_sq = dx * dx + dy_sq;
                if d_sq < r_outer_sq {
                    let dist = d_sq.sqrt() - rad;
                    let cov = (0.7 - dist).clamp(0.0, 1.0);
                    let a = (f32::from(col[3]) * cov + 0.5) as u8;
                    self.blend_px_unchecked(x, y, [col[0], col[1], col[2], a]);
                }
            }
            // Right anti-aliased fringe
            for x in full_x1..x1 {
                let dx = ((x as f32 + 0.5 - cx).abs() - ix).max(0.0);
                let d_sq = dx * dx + dy_sq;
                if d_sq < r_outer_sq {
                    let dist = d_sq.sqrt() - rad;
                    let cov = (0.7 - dist).clamp(0.0, 1.0);
                    let a = (f32::from(col[3]) * cov + 0.5) as u8;
                    self.blend_px_unchecked(x, y, [col[0], col[1], col[2], a]);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rounded_outline(
        &mut self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        rad: f32,
        thick: f32,
        col: [u8; 4],
    ) {
        if col[3] == 0 || rx <= 0.0 || ry <= 0.0 || thick <= 0.0 {
            return;
        }
        let rad = rad.min(rx).min(ry).max(1.0);
        let half = thick * 0.5;
        let reach = half + 0.7;
        let (cx0, cy0, cx1, cy1) = self.clip;
        let x0 = ((cx - rx - reach - 0.5).floor() as i32).max(cx0);
        let x1 = ((cx + rx + reach + 0.5).ceil() as i32).min(cx1);
        let y0 = ((cy - ry - reach - 0.5).floor() as i32).max(cy0);
        let y1 = ((cy + ry + reach + 0.5).ceil() as i32).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ix = (rx - rad).max(0.0);
        let iy = (ry - rad).max(0.0);
        // Inner hollow region where distance from border is guaranteed > reach.
        let hole_r = (rad - reach - 0.5).max(0.0);
        let hole_r_sq = hole_r * hole_r;
        let outer_r = rad + reach;
        let outer_r_sq = outer_r * outer_r;
        for y in y0..y1 {
            let dy = ((y as f32 + 0.5 - cy).abs() - iy).max(0.0);
            if dy >= outer_r {
                continue;
            }
            let dy_sq = dy * dy;
            // Skip hollow interior span on rows inside the shape.
            let (skip_x0, skip_x1) = if dy < hole_r {
                let hw = ix + (hole_r_sq - dy_sq).sqrt();
                let sx0 = ((cx - hw).ceil() as i32).clamp(x0, x1);
                let sx1 = ((cx + hw).floor() as i32).clamp(sx0, x1);
                (sx0, sx1)
            } else {
                (x1, x1)
            };
            let eval_range = |xs: i32, xe: i32, p: &mut Self| {
                for x in xs..xe {
                    let dx = ((x as f32 + 0.5 - cx).abs() - ix).max(0.0);
                    let d_sq = dx * dx + dy_sq;
                    if d_sq >= outer_r_sq {
                        continue;
                    }
                    let d = (d_sq.sqrt() - rad).abs();
                    if d < reach {
                        let cov = (reach - d).clamp(0.0, 1.0);
                        let a = (f32::from(col[3]) * cov + 0.5) as u8;
                        p.blend_px_unchecked(x, y, [col[0], col[1], col[2], a]);
                    }
                }
            };
            eval_range(x0, skip_x0, self);
            if skip_x1 < x1 {
                eval_range(skip_x1, x1, self);
            }
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, col: [u8; 4]) {
        self.rounded_rect(cx, cy, r, r, r, col);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, thick: f32, col: [u8; 4]) {
        self.rounded_outline(cx, cy, r, r, r, thick, col);
    }

    /// A line with round ends.
    fn line(&mut self, from: (f32, f32), to: (f32, f32), thick: f32, col: [u8; 4]) {
        let half = thick * 0.5;
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = (dx * dx + dy * dy).max(1e-6);
        let low = (from.0.min(to.0) - half - 1.0, from.1.min(to.1) - half - 1.0);
        let high = (from.0.max(to.0) + half + 1.0, from.1.max(to.1) + half + 1.0);
        let (x0, y0, x1, y1) = self.clip;
        for y in (low.1.floor() as i32).max(y0)..(high.1.ceil() as i32).min(y1) {
            for x in (low.0.floor() as i32).max(x0)..(high.0.ceil() as i32).min(x1) {
                let at = (x as f32 + 0.5 - from.0, y as f32 + 0.5 - from.1);
                let along = ((at.0 * dx + at.1 * dy) / length).clamp(0.0, 1.0);
                let off = (at.0 - along * dx).hypot(at.1 - along * dy);
                let cover = (half + 0.5 - off).clamp(0.0, 1.0);
                if cover > 0.0 {
                    let alpha = (f32::from(col[3]) * cover).round() as u8;
                    self.blend_px_unchecked(x, y, [col[0], col[1], col[2], alpha]);
                }
            }
        }
    }

    /// One of the PlayStation's symbols in its colour, `size` from its middle to its edge. `false`
    /// when the text is none of them.
    fn draw_symbol(&mut self, (x, y): (f32, f32), text: &str, size: f32, alpha: u8) -> bool {
        let thick = (size * 0.24).max(1.2);
        let colour = |rgb: [u8; 3]| [rgb[0], rgb[1], rgb[2], alpha];
        match text {
            TRIANGLE => {
                let (top, low) = ((x, y - size), y + size * 0.72);
                let (left, right) = ((x - size * 1.02, low), (x + size * 1.02, low));
                for (from, to) in [(top, left), (top, right), (left, right)] {
                    self.line(from, to, thick, colour([84, 208, 168]));
                }
            }
            SQUARE => {
                let (l, t, r, b) =
                    (x - size * 0.86, y - size * 0.86, x + size * 0.86, y + size * 0.86);
                for (from, to) in
                    [((l, t), (r, t)), ((r, t), (r, b)), ((r, b), (l, b)), ((l, b), (l, t))]
                {
                    self.line(from, to, thick, colour([236, 146, 198]));
                }
            }
            CIRCLE => self.ring(x, y, size + thick * 0.5, thick, colour([240, 98, 92])),
            CROSS => {
                let s = size * 0.84;
                self.line((x - s, y - s), (x + s, y + s), thick, colour([132, 170, 244]));
                self.line((x - s, y + s), (x + s, y - s), thick, colour([132, 170, 244]));
            }
            _ => return false,
        }
        true
    }

    fn draw_label(&mut self, cx: f32, cy: f32, text: &str, scale: f32, col: [u8; 4]) {
        let px = scale.max(1.0).round() as i32;
        let chars: Vec<char> = text.chars().collect();
        let glyph_w = 5 * px;
        let gap = px;
        let total_w = chars.len() as i32 * glyph_w + (chars.len().saturating_sub(1) as i32) * gap;
        let total_h = 7 * px;
        let mut x = (cx - total_w as f32 * 0.5).round() as i32;
        let y0 = (cy - total_h as f32 * 0.5).round() as i32;
        for ch in chars {
            let rows = glyph_5x7(ch);
            for (ry, &bits) in rows.iter().enumerate() {
                for rx in 0..5 {
                    if (bits >> (4 - rx)) & 1 != 0 {
                        self.fill_rect(
                            x + rx * px,
                            y0 + ry as i32 * px,
                            x + (rx + 1) * px,
                            y0 + (ry as i32 + 1) * px,
                            col,
                        );
                    }
                }
            }
            x += glyph_w + gap;
        }
    }
}

fn render_backdrop(
    p: &mut Painter<'_>,
    layout: &TouchLayout,
    vp: &ViewportLayout,
    theme: ConsoleTheme,
    editing: bool,
    selected: Option<&str>,
    clear_cutout: bool,
) {
    let (w, h) = vp.window;
    let u = vp.unit;
    if layout.mode == TouchMode::Bezel {
        let shell = [theme.shell[0], theme.shell[1], theme.shell[2], 255];
        let panel = [theme.panel[0], theme.panel[1], theme.panel[2], 255];
        let accent = [theme.accent[0], theme.accent[1], theme.accent[2], 210];
        let [gx, gy, gw, gh] = vp.game_rect;
        let gx0 = gx.round() as i32;
        let gy0 = gy.round() as i32;
        let gx1 = (gx + gw).round() as i32;
        let gy1 = (gy + gh).round() as i32;
        let frame = (3.0 * u).max(2.0) as i32;

        if clear_cutout {
            p.fill_rect(0, 0, w as i32, h as i32, shell);
        } else {
            // When compositing over an already-drawn editor preview, fill the 4 bands around the
            // game cutout so the simulated game screen inside `(gx0, gy0)..(gx1, gy1)` stays intact.
            p.fill_rect(0, 0, w as i32, gy0, shell);
            p.fill_rect(0, gy1, w as i32, h as i32, shell);
            p.fill_rect(0, gy0, gx0, gy1, shell);
            p.fill_rect(gx1, gy0, w as i32, gy1, shell);
        }

        let bezel_selected = selected == Some("bezel");
        let trim_col = if bezel_selected { [92, 178, 255, 255] } else { accent };
        match vp.orientation {
            TouchOrientation::Portrait => {
                let deck_y = (vp.bezel_split[1].round() as i32).clamp(0, h as i32);
                p.fill_rect(0, deck_y, w as i32, h as i32, panel);
                let bar = (3.0 * u).max(2.0) as i32;
                p.fill_rect(0, deck_y, w as i32, (deck_y + bar).min(h as i32), trim_col);
                if editing {
                    let pill_col =
                        if bezel_selected { [92, 178, 255, 255] } else { [210, 220, 236, 175] };
                    p.rounded_rect(
                        w as f32 * 0.5,
                        deck_y as f32 + (7.0 * u),
                        24.0 * u,
                        3.0 * u,
                        3.0 * u,
                        pill_col,
                    );
                }
            }
            TouchOrientation::Landscape => {
                let left_edge = (vp.bezel_split[0].round() as i32).clamp(0, w as i32);
                let right_edge = (vp.bezel_split[2].round() as i32).clamp(0, w as i32);
                p.fill_rect(0, 0, left_edge, h as i32, panel);
                p.fill_rect(right_edge, 0, w as i32, h as i32, panel);
                let bar = (3.0 * u).max(2.0) as i32;
                p.fill_rect((left_edge - bar).max(0), 0, left_edge, h as i32, trim_col);
                p.fill_rect(right_edge, 0, (right_edge + bar).min(w as i32), h as i32, trim_col);
                if editing {
                    let pill_col =
                        if bezel_selected { [92, 178, 255, 255] } else { [210, 220, 236, 175] };
                    p.rounded_rect(
                        left_edge as f32 - (7.0 * u),
                        h as f32 * 0.5,
                        3.0 * u,
                        24.0 * u,
                        3.0 * u,
                        pill_col,
                    );
                    p.rounded_rect(
                        right_edge as f32 + (7.0 * u),
                        h as f32 * 0.5,
                        3.0 * u,
                        24.0 * u,
                        3.0 * u,
                        pill_col,
                    );
                }
            }
        }
        // Subtle bezel screen frame around the game viewport cutout.
        let frame_col =
            if selected == Some("screen") { [92, 178, 255, 255] } else { [12, 14, 18, 255] };
        if clear_cutout {
            p.fill_rect(gx0 - frame, gy0 - frame, gx1 + frame, gy1 + frame, frame_col);
            p.clear_rect(gx0, gy0, gx1, gy1);
        } else {
            p.fill_rect(gx0 - frame, gy0 - frame, gx1 + frame, gy0, frame_col);
            p.fill_rect(gx0 - frame, gy1, gx1 + frame, gy1 + frame, frame_col);
            p.fill_rect(gx0 - frame, gy0, gx0, gy1, frame_col);
            p.fill_rect(gx1, gy0, gx1 + frame, gy1, frame_col);
        }
    } else if selected == Some("screen") {
        let [gx, gy, gw, gh] = vp.game_rect;
        p.rounded_outline(
            gx + gw * 0.5,
            gy + gh * 0.5,
            gw * 0.5,
            gh * 0.5,
            4.0 * u,
            (2.8 * u).max(2.0),
            [92, 178, 255, 255],
        );
    }
}

/// Where a joystick came to, for the one that this control is.
fn held_at(ctrl: &ControlPlacement, joysticks: &[Option<Joystick>; 2]) -> Option<Joystick> {
    match ctrl.kind {
        ControlKind::Ball { right, .. } => joysticks[usize::from(right)],
        _ => None,
    }
}

/// The pixels that a control is drawn in. `middle` is where the joystick came to, while it is held.
fn control_pixel_rect(
    ctrl: &ControlPlacement,
    vp: &ViewportLayout,
    selected: bool,
    middle: Option<(f32, f32)>,
) -> (i32, i32, i32, i32) {
    let (cx, cy, rx, ry) = TouchLayout::control_bounds(ctrl, vp);
    let (cx, cy) = middle.unwrap_or((cx, cy));
    let s = vp.unit * ctrl.scale;
    let extra = match ctrl.kind {
        ControlKind::Dpad => rx * 0.06 + (2.0 * s).max(2.0),
        ControlKind::Stick { .. } | ControlKind::Ball { .. } => (3.0 * s).max(3.0),
        _ => (2.5 * s).max(2.0),
    } + if selected { 8.0 * vp.unit + 4.0 } else { 3.0 };
    let (w, h) = (vp.window.0 as i32, vp.window.1 as i32);
    (
        ((cx - rx - extra).floor() as i32).clamp(0, w),
        ((cy - ry - extra).floor() as i32).clamp(0, h),
        ((cx + rx + extra).ceil() as i32).clamp(0, w),
        ((cy + ry + extra).ceil() as i32).clamp(0, h),
    )
}

/// How large a label's dots can be, at most `most`, for it to fit into twice `half`.
fn fitting(label: &str, half: f32, most: f32) -> f32 {
    let dots = (label.chars().count() * 6).max(1) as f32;
    (half * 1.8 / dots).min(most).floor().max(1.0)
}

#[allow(clippy::too_many_arguments)]
fn render_control(
    p: &mut Painter<'_>,
    ctrl: &ControlPlacement,
    vp: &ViewportLayout,
    theme: ConsoleTheme,
    alpha_mul: f32,
    state: Option<&TouchPadState>,
    selected: Option<&str>,
) {
    let u = vp.unit;
    let a = |base: u8| -> u8 { (f32::from(base) * alpha_mul).round().clamp(0.0, 255.0) as u8 };
    let (mut cx, mut cy, rx, ry) = TouchLayout::control_bounds(ctrl, vp);
    let joystick = state.and_then(|state| held_at(ctrl, &state.joysticks));
    if let Some(held) = joystick {
        (cx, cy) = held.middle;
    }
    let pressed = state.is_some_and(|st| st.pressed_ids.contains(&ctrl.id));
    let is_selected = selected.is_some_and(|sel| sel == ctrl.id);
    let s = u * ctrl.scale;

    match ctrl.kind {
        ControlKind::Dpad => {
            p.circle(cx, cy, rx * 1.04, [14, 16, 22, a(115)]);
            p.ring(cx, cy, rx * 1.04, (1.8 * s).max(1.0), [255, 255, 255, a(52)]);
            let arm_half = rx * 0.33;
            let base_col = if pressed { [74, 82, 98, a(240)] } else { [46, 50, 60, a(225)] };
            p.rounded_rect(cx, cy, rx * 0.92, arm_half, 6.0 * s, base_col);
            p.rounded_rect(cx, cy, arm_half, ry * 0.92, 6.0 * s, base_col);
            let hi = [theme.accent[0], theme.accent[1], theme.accent[2], a(235)];
            if state.is_some_and(|st| st.buttons.contains(&PadButton::DPadUp)) {
                p.rounded_rect(cx, cy - ry * 0.56, arm_half * 0.78, ry * 0.30, 4.0 * s, hi);
            }
            if state.is_some_and(|st| st.buttons.contains(&PadButton::DPadDown)) {
                p.rounded_rect(cx, cy + ry * 0.56, arm_half * 0.78, ry * 0.30, 4.0 * s, hi);
            }
            if state.is_some_and(|st| st.buttons.contains(&PadButton::DPadLeft)) {
                p.rounded_rect(cx - rx * 0.56, cy, rx * 0.30, arm_half * 0.78, 4.0 * s, hi);
            }
            if state.is_some_and(|st| st.buttons.contains(&PadButton::DPadRight)) {
                p.rounded_rect(cx + rx * 0.56, cy, rx * 0.30, arm_half * 0.78, 4.0 * s, hi);
            }
            p.circle(cx, cy, arm_half * 0.55, [28, 32, 38, a(210)]);
        }
        ControlKind::Stick { stick, octagonal } => {
            let r = rx.max(ry);
            p.circle(cx, cy, r, [16, 18, 26, a(125)]);
            p.ring(
                cx,
                cy,
                r,
                (2.2 * s).max(1.2),
                if octagonal { [180, 188, 204, a(130)] } else { [255, 255, 255, a(78)] },
            );
            let slot = usize::from(stick == StickId::Right);
            let defl = state.map_or([0.0, 0.0], |st| st.sticks[slot]);
            let kx = cx + defl[0] * r * 0.48;
            let ky = cy - defl[1] * r * 0.48;
            let cap_col = if pressed {
                [theme.accent[0], theme.accent[1], theme.accent[2], a(240)]
            } else {
                [78, 84, 98, a(230)]
            };
            p.circle(kx, ky, r * 0.46, cap_col);
            p.ring(kx, ky, r * 0.46, (1.8 * s).max(1.0), [255, 255, 255, a(110)]);
            p.circle(kx, ky, r * 0.28, [38, 42, 52, a(150)]);
        }
        ControlKind::Pedal { label, color, .. } => {
            let far = state.and_then(|state| state.pedals.get(&ctrl.id)).map_or(0.0, |p| p.2);
            p.rounded_rect(cx, cy, rx, ry, 9.0 * s, [34, 36, 44, a(225)]);
            if far > 0.0 {
                let high = (ry - 3.0 * s) * far;
                let low = cy + ry - 3.0 * s;
                let fill = [color[0], color[1], color[2], a(240)];
                p.rounded_rect(cx, low - high, rx - 3.0 * s, high, 7.0 * s, fill);
            }
            for rib in [-0.62, -0.36, 0.36, 0.62] {
                let light = [255, 255, 255, a(40)];
                p.rounded_rect(cx, cy + ry * rib, rx * 0.62, 1.6 * s, 1.5 * s, light);
            }
            let edge = [color[0], color[1], color[2], a(230)];
            p.rounded_outline(cx, cy, rx, ry, 9.0 * s, (2.2 * s).max(1.2), edge);
            p.draw_label(cx, cy, label, fitting(label, rx, 1.9 * s), [248, 250, 255, a(245)]);
        }
        ControlKind::Ball { stick: true, .. } => {
            let r = rx.max(ry);
            p.circle(cx, cy, r, [16, 18, 26, a(125)]);
            p.ring(cx, cy, r, (2.2 * s).max(1.2), [255, 255, 255, a(78)]);
            let [right, up] = joystick.map_or([0.0; 2], |held| held.way);
            let (kx, ky) = (cx + right * r * 0.6, cy - up * r * 0.6);
            let cap = if pressed {
                [theme.accent[0], theme.accent[1], theme.accent[2], a(240)]
            } else {
                [78, 84, 98, a(230)]
            };
            p.circle(kx, ky, r * 0.46, cap);
            p.ring(kx, ky, r * 0.46, (1.8 * s).max(1.0), [255, 255, 255, a(110)]);
            p.circle(kx, ky, r * 0.28, [38, 42, 52, a(150)]);
        }
        ControlKind::Ball { .. } => {
            let r = rx.max(ry);
            p.circle(cx, cy, r, [16, 18, 26, a(125)]);
            p.ring(cx, cy, r, (2.2 * s).max(1.2), [255, 255, 255, a(78)]);
            let [right, up] = joystick.map_or([0.0; 2], |held| held.way);
            let ball = r * 0.44;
            let (bx, by) = (cx + right * (r - ball * 0.7), cy - up * (r - ball * 0.7));
            p.line((cx, cy), (bx, by), r * 0.2, [120, 126, 140, a(235)]);
            let red = if pressed { [236, 74, 68, a(250)] } else { [204, 48, 46, a(235)] };
            p.circle(bx, by, ball, red);
            p.ring(bx, by, ball, (1.6 * s).max(1.0), [60, 8, 10, a(150)]);
            p.circle(bx - ball * 0.3, by - ball * 0.34, ball * 0.22, [255, 226, 220, a(150)]);
        }
        ControlKind::Circle { label, color, .. } => {
            let r = rx.max(ry);
            let fill = if pressed {
                [
                    color[0].saturating_add(42),
                    color[1].saturating_add(42),
                    color[2].saturating_add(42),
                    a(248),
                ]
            } else {
                [color[0], color[1], color[2], a(215)]
            };
            p.circle(cx, cy, r, fill);
            p.ring(
                cx,
                cy,
                r,
                (2.0 * s).max(1.0),
                [255, 255, 255, a(if pressed { 210 } else { 95 })],
            );
            let luma = 0.299 * f32::from(color[0])
                + 0.587 * f32::from(color[1])
                + 0.114 * f32::from(color[2]);
            let ink = if luma > 165.0 { [20, 22, 28, a(245)] } else { [250, 252, 255, a(245)] };
            let gscale = if label.len() > 2 {
                fitting(label, r * 0.86, 1.9 * s)
            } else if label.len() == 2 {
                1.85 * s
            } else {
                2.35 * s
            };
            if !p.draw_symbol((cx, cy), label, r * 0.46, ink[3]) {
                p.draw_label(cx, cy, label, gscale, ink);
            }
        }
        ControlKind::Pill { label, color, .. } => {
            let fill = if pressed {
                [
                    color[0].saturating_add(46),
                    color[1].saturating_add(46),
                    color[2].saturating_add(46),
                    a(245),
                ]
            } else {
                [color[0], color[1], color[2], a(210)]
            };
            p.rounded_rect(cx, cy, rx, ry, ry, fill);
            p.rounded_outline(cx, cy, rx, ry, ry, (1.6 * s).max(1.0), [255, 255, 255, a(85)]);
            let size = if label.len() > 5 { 1.12 } else { 1.35 };
            p.draw_label(cx, cy, label, size * s, [248, 250, 255, a(240)]);
        }
        ControlKind::Shoulder { label, color, .. } => {
            let fill = if pressed {
                [
                    color[0].saturating_add(46),
                    color[1].saturating_add(46),
                    color[2].saturating_add(46),
                    a(245),
                ]
            } else {
                [color[0], color[1], color[2], a(210)]
            };
            p.rounded_rect(cx, cy, rx, ry, 10.0 * s, fill);
            p.rounded_outline(cx, cy, rx, ry, 10.0 * s, (1.8 * s).max(1.0), [255, 255, 255, a(95)]);
            let ink = [248, 250, 255, a(245)];
            let size = fitting(label, rx, 1.7 * s);
            match label.split_once(' ') {
                Some((first, second)) if size < 1.3 * s => {
                    let longer = if first.len() > second.len() { first } else { second };
                    let size = fitting(longer, rx, (ry / 8.0).min(1.5 * s));
                    p.draw_label(cx, cy - 4.2 * size, first, size, ink);
                    p.draw_label(cx, cy + 4.2 * size, second, size, ink);
                }
                _ => p.draw_label(cx, cy, label, size, ink),
            }
        }
        ControlKind::Menu => {
            p.rounded_rect(cx, cy, rx, ry, 8.0 * s, [32, 36, 46, a(200)]);
            p.rounded_outline(cx, cy, rx, ry, 8.0 * s, (1.5 * s).max(1.0), [255, 255, 255, a(90)]);
            let bw = rx * 0.52;
            let bh = (1.5 * s).max(1.0);
            let ink = [240, 244, 252, a(235)];
            for dy in [-5.0 * s, 0.0, 5.0 * s] {
                p.rounded_rect(cx, cy + dy, bw, bh, bh, ink);
            }
        }
    }

    if is_selected {
        let pad = 5.0 * u;
        p.rounded_outline(
            cx,
            cy,
            rx + pad,
            ry + pad,
            (rx + pad).min(ry + pad),
            (2.6 * u).max(2.0),
            [92, 178, 255, 255],
        );
    }
}

/// Renders the complete touch controller (solid console Bezel or translucent Overlay) into `rgba`,
/// clearing `rgba` to transparent first.
///
/// - `state`: optional live [`TouchPadState`] for pressed glow and thumbstick deflection.
/// - `selected`: optional control ID highlighted with an editing selection ring (for the layout editor).
pub fn render_rgba(
    rgba: &mut [u8],
    layout: &TouchLayout,
    vp: &ViewportLayout,
    state: Option<&TouchPadState>,
    selected: Option<&str>,
) {
    let (w, h) = vp.window;
    if w == 0 || h == 0 || rgba.len() < (w as usize * h as usize * 4) {
        return;
    }
    rgba[..w as usize * h as usize * 4].fill(0);
    let mut p = Painter::new(rgba, w as i32, h as i32);
    let theme = console_theme(&layout.system);
    render_backdrop(&mut p, layout, vp, theme, state.is_none(), selected, true);
    let alpha_mul = match layout.mode {
        TouchMode::Overlay => layout.opacity.clamp(0.25, 0.95),
        TouchMode::Bezel => 0.96,
    };
    for ctrl in &layout.dressed(vp.orientation) {
        render_control(&mut p, ctrl, vp, theme, alpha_mul, state, selected);
    }
}

/// Composites the touch controller directly onto an already-drawn RGBA canvas without clearing it
/// (avoids a full-screen temporary buffer and 2.6M-pixel software alpha blit in fullscreen editors).
pub fn render_rgba_over(
    rgba: &mut [u8],
    layout: &TouchLayout,
    vp: &ViewportLayout,
    state: Option<&TouchPadState>,
    selected: Option<&str>,
) {
    let (w, h) = vp.window;
    if w == 0 || h == 0 || rgba.len() < (w as usize * h as usize * 4) {
        return;
    }
    let mut p = Painter::new(rgba, w as i32, h as i32);
    let theme = console_theme(&layout.system);
    render_backdrop(&mut p, layout, vp, theme, state.is_none(), selected, false);
    let alpha_mul = match layout.mode {
        TouchMode::Overlay => layout.opacity.clamp(0.25, 0.95),
        TouchMode::Bezel => 0.96,
    };
    for ctrl in &layout.dressed(vp.orientation) {
        render_control(&mut p, ctrl, vp, theme, alpha_mul, state, selected);
    }
}

/// One dirty rectangular sub-region produced by [`TouchOverlayRenderer::update`].
#[derive(Debug)]
pub struct DirtyRegion {
    /// Left pixel coordinate in the overlay texture.
    pub x: i32,
    /// Top pixel coordinate in the overlay texture.
    pub y: i32,
    /// Region width in pixels.
    pub width: u32,
    /// Region height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel data (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

/// Output of [`TouchOverlayRenderer::update`].
pub enum OverlayUpdate<'a> {
    /// No visible pixel changed; skip GPU texture upload completely.
    None,
    /// Full overlay surface must be uploaded (first frame, rotation, resize, or layout change).
    Full(&'a [u8], (u32, u32)),
    /// Only these small control bounding boxes changed; upload each with `glTexSubImage2D`.
    Regions(Vec<DirtyRegion>),
}

/// Cached incremental renderer for in-game Android touch controls.
///
/// Caches the static bezel backdrop once per layout/viewport change and re-rasterizes only the
/// tiny bounding boxes of controls whose pressed state, D-pad direction, or quantized stick
/// position actually changed, reducing per-touch CPU/GPU work by ~50-150x.
#[derive(Default)]
pub struct TouchOverlayRenderer {
    backdrop: Vec<u8>,
    surface: Vec<u8>,
    last_vp: Option<ViewportLayout>,
    last_mode: Option<TouchMode>,
    last_system: String,
    last_pad: &'static str,
    last_tall: bool,
    last_joysticks: [Option<Joystick>; 2],
    last_said: String,
    last_opacity_q: u16,
    last_pressed: HashSet<String>,
    last_dpad_bits: u8,
    last_sticks_q: [[i16; 2]; 2],
}

impl TouchOverlayRenderer {
    /// Invalidates all caches so the next [`Self::update`] performs a clean full upload.
    pub fn invalidate(&mut self) {
        self.last_vp = None;
    }

    /// Computes either a full overlay upload (on layout/viewport change) or tight dirty-rect
    /// sub-region updates for only the controls whose visual state changed.
    pub fn update(
        &mut self,
        layout: &TouchLayout,
        vp: &ViewportLayout,
        state: &TouchPadState,
    ) -> OverlayUpdate<'_> {
        let (w, h) = vp.window;
        if w == 0 || h == 0 {
            return OverlayUpdate::None;
        }
        let opacity_q = (layout.opacity * 1000.0).round() as u16;
        let full_needed = self.last_vp != Some(*vp)
            || self.last_mode != Some(layout.mode)
            || self.last_system != layout.system
            || (self.last_pad, self.last_tall) != (layout.pad, layout.tall)
            || self.last_said != layout.said
            || self.last_opacity_q != opacity_q;

        // Quantize stick deflection to ~1px steps so sub-pixel finger jitter never triggers uploads.
        let quantize_stick = |v: f32| (v.clamp(-1.0, 1.0) * 64.0).round() as i16;
        let sticks_q = [
            [quantize_stick(state.sticks[0][0]), quantize_stick(state.sticks[0][1])],
            [quantize_stick(state.sticks[1][0]), quantize_stick(state.sticks[1][1])],
        ];
        let dpad_bits = state.dpad_bits();
        let theme = console_theme(&layout.system);
        let alpha_mul = match layout.mode {
            TouchMode::Overlay => layout.opacity.clamp(0.25, 0.95),
            TouchMode::Bezel => 0.96,
        };
        let len = w as usize * h as usize * 4;

        if full_needed {
            if self.surface.len() != len {
                self.surface.resize(len, 0);
            }
            if layout.mode == TouchMode::Bezel {
                if self.backdrop.len() != len {
                    self.backdrop.resize(len, 0);
                }
                self.backdrop.fill(0);
                let mut bp = Painter::new(&mut self.backdrop, w as i32, h as i32);
                render_backdrop(&mut bp, layout, vp, theme, false, None, true);
                self.surface.copy_from_slice(&self.backdrop);
            } else {
                self.backdrop.clear();
                self.surface.fill(0);
            }
            let mut p = Painter::new(&mut self.surface, w as i32, h as i32);
            for ctrl in &layout.dressed(vp.orientation) {
                render_control(&mut p, ctrl, vp, theme, alpha_mul, Some(state), None);
            }
            self.last_vp = Some(*vp);
            self.last_mode = Some(layout.mode);
            self.last_system.clone_from(&layout.system);
            (self.last_pad, self.last_tall) = (layout.pad, layout.tall);
            self.last_said.clone_from(&layout.said);
            self.last_joysticks = state.joysticks;
            self.last_opacity_q = opacity_q;
            self.last_pressed.clone_from(&state.pressed_ids);
            self.last_dpad_bits = dpad_bits;
            self.last_sticks_q = sticks_q;
            return OverlayUpdate::Full(&self.surface, (w, h));
        }

        // Identify only the controls whose visual appearance changed since the last frame.
        let controls = &layout.dressed(vp.orientation);
        let at = |ctrl: &ControlPlacement, joysticks: &[Option<Joystick>; 2]| {
            held_at(ctrl, joysticks).map(|held| held.middle)
        };
        let mut dirty_rects: Vec<(i32, i32, i32, i32)> = Vec::new();
        for ctrl in controls {
            let was_pressed = self.last_pressed.contains(&ctrl.id);
            let now_pressed = state.pressed_ids.contains(&ctrl.id);
            let changed = was_pressed != now_pressed
                || match ctrl.kind {
                    ControlKind::Dpad => dpad_bits != self.last_dpad_bits,
                    ControlKind::Ball { .. } => {
                        held_at(ctrl, &state.joysticks) != held_at(ctrl, &self.last_joysticks)
                    }
                    ControlKind::Pedal { .. } => state.pressed_ids.contains(&ctrl.id),
                    ControlKind::Stick { stick, .. } => {
                        let slot = usize::from(stick == StickId::Right);
                        sticks_q[slot] != self.last_sticks_q[slot]
                    }
                    _ => false,
                };
            if changed {
                // The joystick is drawn anew where it is, and where it was is cleared.
                let now = control_pixel_rect(ctrl, vp, false, at(ctrl, &state.joysticks));
                let before = control_pixel_rect(ctrl, vp, false, at(ctrl, &self.last_joysticks));
                for r in [now, before].into_iter().take(1 + usize::from(before != now)) {
                    if r.2 > r.0 && r.3 > r.1 {
                        dirty_rects.push(r);
                    }
                }
            }
        }
        if dirty_rects.is_empty() {
            return OverlayUpdate::None;
        }

        // Merge any overlapping dirty rectangles so shared pixels are only rasterized & uploaded once.
        let mut merged: Vec<(i32, i32, i32, i32)> = Vec::new();
        for r in dirty_rects {
            if let Some(prev) =
                merged.iter_mut().find(|m| r.0 <= m.2 && r.2 >= m.0 && r.1 <= m.3 && r.3 >= m.1)
            {
                prev.0 = prev.0.min(r.0);
                prev.1 = prev.1.min(r.1);
                prev.2 = prev.2.max(r.2);
                prev.3 = prev.3.max(r.3);
            } else {
                merged.push(r);
            }
        }

        let stride = w as usize * 4;
        let mut out = Vec::with_capacity(merged.len());
        for (x0, y0, x1, y1) in merged {
            let rw = (x1 - x0) as u32;
            let rh = (y1 - y0) as u32;
            // 1. Restore ONLY the dirty sub-rectangle from cached static backdrop (or transparent).
            for y in y0..y1 {
                let row = y as usize * stride;
                let a = row + x0 as usize * 4;
                let b = row + x1 as usize * 4;
                if self.backdrop.len() == len {
                    self.surface[a..b].copy_from_slice(&self.backdrop[a..b]);
                } else {
                    self.surface[a..b].fill(0);
                }
            }
            // 2. Re-draw ONLY controls intersecting this dirty rectangle, clipped tightly to it.
            let mut p = Painter::with_clip(&mut self.surface, w as i32, h as i32, (x0, y0, x1, y1));
            for ctrl in controls {
                let cr = control_pixel_rect(ctrl, vp, false, at(ctrl, &state.joysticks));
                if cr.0 < x1 && cr.2 > x0 && cr.1 < y1 && cr.3 > y0 {
                    render_control(&mut p, ctrl, vp, theme, alpha_mul, Some(state), None);
                }
            }
            // 3. Pack tight contiguous RGBA sub-buffer for `glTexSubImage2D`.
            let row_bytes = rw as usize * 4;
            let mut packed = vec![0u8; row_bytes * rh as usize];
            for (dy, y) in (y0..y1).enumerate() {
                let src = y as usize * stride + x0 as usize * 4;
                let dst = dy * row_bytes;
                packed[dst..dst + row_bytes].copy_from_slice(&self.surface[src..src + row_bytes]);
            }
            out.push(DirtyRegion { x: x0, y: y0, width: rw, height: rh, rgba: packed });
        }

        self.last_pressed.clone_from(&state.pressed_ids);
        self.last_dpad_bits = dpad_bits;
        self.last_sticks_q = sticks_q;
        self.last_joysticks = state.joysticks;
        OverlayUpdate::Regions(out)
    }
}

/// Minimal crisp 5x7 bitmap font for touch button labels (no external font dependency).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '^' => [0b00100, 0b01010, 0b10001, 0b00000, 0b00000, 0b00000, 0b00000],
        '<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        '>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_with_several_controllers_follows_the_game_until_the_player_chooses() {
        let mut layout = TouchLayout::default_for("ps1emu");
        let has = |layout: &TouchLayout, id: &str| layout.portrait.iter().any(|c| c.id == id);
        assert_eq!(layout.system, "psx");
        assert_eq!(layout.choice_label(), "Auto (Digital Pad)");
        assert!(!has(&layout, "stick_l"));

        assert!(!layout.follow(None), "the game did not say");
        assert!(!layout.follow(Some("digital")), "it is that one already");
        assert!(!layout.follow(Some("wheel")), "there is none");
        assert!(layout.follow(Some("dualshock")));
        assert!(has(&layout, "stick_l") && has(&layout, "analog"));
        assert_eq!(layout.choice_label(), "Auto (DualShock)");

        layout.choose_next();
        assert_eq!(layout.chosen().map(|pad| pad.id), Some("digital"));
        assert!(!layout.follow(Some("dualshock")), "the player chose");
        layout.choose_next();
        assert_eq!(layout.choice_label(), "DualShock");
        layout.choose_next();
        assert_eq!(layout.chosen(), None);

        let mut one = TouchLayout::default_for("nes");
        one.choose_next();
        assert!(!one.follow(Some("dualshock")) && one.pad().is_none());
        assert!(!one.to_text().contains("controller ="));
    }

    #[test]
    fn each_controller_keeps_its_own_places() {
        let mut layout = TouchLayout::default_for("psx");
        let side = TouchOrientation::Landscape;
        let place = |layout: &TouchLayout, id: &str| {
            let control = layout.controls(side).iter().find(|c| c.id == id).expect("a control");
            (control.x * 100.0).round() as i32
        };
        let usual = place(&layout, "cross");
        layout.controls_mut(side).iter_mut().find(|c| c.id == "cross").expect("cross").x = 0.5;
        layout.choose(Some("dualshock"));
        layout.controls_mut(side).iter_mut().find(|c| c.id == "cross").expect("cross").x = 0.6;
        layout.set_screen(side, Some(ScreenPlacement { x: 0.4, y: 0.5, scale: 0.8 }));

        let mut again = TouchLayout::parse("psx", &layout.to_text());
        assert_eq!(again.choice_label(), "DualShock");
        assert_eq!(place(&again, "cross"), 60);
        assert!(again.screen(side).is_some());
        again.choose(None);
        assert!(again.follow(Some("digital")));
        assert_eq!(place(&again, "cross"), 50);
        assert!(again.screen(side).is_none());
        again.reset_orientation(side);
        assert_eq!(place(&again, "cross"), usual);
        again.choose(Some("dualshock"));
        assert_eq!(place(&again, "cross"), 60, "only the shown one is reset");

        // A file from when it had another system's controls.
        let old = TouchLayout::parse("psx", "mode = bezel\nportrait.dpad = 0.5, 0.5, 1.0\n");
        assert_eq!(old.mode, TouchMode::Bezel);
        assert_eq!(old.portrait, TouchLayout::default_for("psx").portrait);
    }

    /// The systems with one controller, and the shape of their picture.
    const ONE_PAD: [(&str, f32); 23] = [
        ("nes", 4.0 / 3.0),
        ("snes", 4.0 / 3.0),
        ("md", 4.0 / 3.0),
        ("n64", 4.0 / 3.0),
        ("gc", 4.0 / 3.0),
        ("xbox", 4.0 / 3.0),
        ("ps2", 4.0 / 3.0),
        ("nx2", 16.0 / 9.0),
        ("gb", 10.0 / 9.0),
        ("gba", 1.5),
        ("ngp", 160.0 / 152.0),
        ("pcengine", 4.0 / 3.0),
        ("sms", 4.0 / 3.0),
        ("sg1000", 4.0 / 3.0),
        ("neogeo", 4.0 / 3.0),
        ("wonderswan", 224.0 / 144.0),
        ("lynx", 160.0 / 102.0),
        ("nds", 256.0 / 384.0),
        ("atari2600", 4.0 / 3.0),
        ("colecovision", 4.0 / 3.0),
        ("intellivision", 4.0 / 3.0),
        ("odyssey2", 4.0 / 3.0),
        ("vectrex", 0.8),
    ];

    #[test]
    fn the_controls_of_each_controller_are_apart_and_on_the_screen() {
        let mut wrong = Vec::new();
        let bars = ([0.0, 80.0, 0.0, 60.0], [80.0, 0.0, 60.0, 0.0]);
        // The last is a phone with a room's bar open.
        let screens = [
            ((1080, 2400), bars),
            ((1080, 1920), bars),
            ((1344, 2992), bars),
            ((750, 1334), bars),
            ((1344, 2992), ([0.0, 152.0, 0.0, 684.0], [152.0, 0.0, 145.0, 331.0])),
        ];
        let playstation = pads("psx").iter().map(|pad| ("psx", pad, 4.0 / 3.0));
        let wide = pads("arcade").iter().map(|pad| ("arcade", pad, 4.0 / 3.0));
        let tall = pads("arcade").iter().map(|pad| ("arcade", pad, 3.0 / 4.0));
        let one = |system: &'static str, shape| (system, TouchPad { id: "", label: "" }, shape);
        let several = playstation.chain(wide).chain(tall).map(|(s, pad, shape)| (s, *pad, shape));
        let single = ONE_PAD.iter().map(|(system, shape)| one(system, *shape));
        for (system, pad, shape) in several.chain(single) {
            let mut layout = TouchLayout::default_for(system);
            layout.fit(shape);
            layout.choose(Some(pad.id).filter(|id| !id.is_empty()));
            for ((short, long), (upright, side)) in screens {
                for (window, insets) in [((short, long), upright), ((long, short), side)] {
                    let vp = compute_viewport_for(window, insets, shape, &layout);
                    let picture = vp.game_rect[1] + vp.game_rect[3];
                    let round = |kind| {
                        let ball = matches!(kind, ControlKind::Ball { .. });
                        ball || matches!(
                            kind,
                            ControlKind::Circle { .. } | ControlKind::Stick { .. }
                        )
                    };
                    let all: Vec<_> = (layout.controls(vp.orientation).iter())
                        .map(|c| (c, TouchLayout::control_bounds(c, &vp)))
                        .collect();
                    for (i, (a, (ax, ay, aw, ah))) in all.iter().enumerate() {
                        let what = format!("{system} {} {} in {window:?}, {shape}", pad.id, a.id);
                        // These two have upright pictures, and their controls are over them.
                        let below = !matches!(system, "nds" | "vectrex");
                        let upright = vp.orientation == TouchOrientation::Portrait;
                        if below && upright && ay - ah < picture - 1.0 {
                            wrong.push(format!("{what} is on the picture"));
                        }
                        // Beside the picture on a phone's screen, where a thumb does not need it.
                        let beside = system != "nds" && long > 2 * short && !upright;
                        let over = ax + aw > vp.game_rect[0] + 1.0
                            && ax - aw < vp.game_rect[0] + vp.game_rect[2] - 1.0;
                        if beside && a.kind == ControlKind::Menu && over {
                            wrong.push(format!("{what} is over the picture"));
                        }
                        let [x, y, w, h] = vp.safe;
                        let across = ax - aw >= x - 1.0 && ax + aw <= x + w + 1.0;
                        if !across || ay - ah < y - 1.0 || ay + ah > y + h + 1.0 {
                            wrong.push(format!("{what} is outside"));
                        }
                        for (b, (bx, by, bw, bh)) in &all[i + 1..] {
                            let (dx, dy) = ((ax - bx).abs(), (ay - by).abs());
                            let apart = if round(a.kind) && round(b.kind) {
                                dx.hypot(dy) >= aw + bw
                            } else {
                                dx >= aw + bw - 1.0 || dy >= ah + bh - 1.0
                            };
                            if !apart {
                                wrong.push(format!("{what} is on {}", b.id));
                            }
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn an_arcade_game_gets_its_buttons_and_a_joystick_under_the_thumb() {
        let mut layout = TouchLayout::default_for("cabemu");
        assert_eq!(layout.choice_label(), "Auto (6 Buttons)", "the game did not say");
        let caps = |l: &TouchLayout| l.portrait.iter().filter(|c| c.id.starts_with('b')).count();
        assert!(layout.follow(Some("2")) && caps(&layout) == 2);
        assert!(layout.fit(0.75) && caps(&layout) == 2, "a tall picture keeps the buttons");
        assert_eq!(layout.shape_label(), Some("Vertical"));
        assert!(layout.follow(Some("3")) && layout.shape_label() == Some("Vertical"));

        let vp = compute_viewport_for((1080, 2400), [0.0; 4], 0.75, &layout);
        let mut pad = TouchPadState::default();
        let held = |pad: &TouchPadState| {
            let ways =
                [PadButton::DPadUp, PadButton::DPadDown, PadButton::DPadLeft, PadButton::DPadRight];
            ways.map(|way| u8::from(pad.is_pressed(way)))
        };
        // Anywhere below the picture on the left: it is not pushed yet.
        let thumb = (430.0, 2300.0);
        assert!(!pad.pointer_down(1, thumb, &layout, &vp));
        assert_eq!(held(&pad), [0; 4]);
        for (dx, dy, ways) in [
            (80.0, 0.0, [0, 0, 0, 1]),
            (80.0, 30.0, [0, 0, 0, 1]),
            (70.0, 70.0, [0, 1, 0, 1]),
            (0.0, -90.0, [1, 0, 0, 0]),
            (-90.0, 10.0, [0, 0, 1, 0]),
        ] {
            pad.pointer_move(1, (thumb.0 + dx, thumb.1 + dy), &layout, &vp);
            assert_eq!(held(&pad), ways, "{dx} {dy}");
        }
        // It stays where it came to, however far the thumb goes.
        let middle = pad.joysticks[0].map(|held| held.middle);
        for far in [400.0, 200.0] {
            pad.pointer_move(1, (thumb.0 - far, thumb.1), &layout, &vp);
            assert_eq!(held(&pad), [0, 0, 1, 0]);
            assert_eq!(pad.joysticks[0].map(|held| held.middle), middle);
        }
        pad.pointer_up(1, &layout, &vp);
        assert_eq!(held(&pad), [0; 4]);
        assert!(!pad.pointer_down(1, (300.0, 900.0), &layout, &vp));
        assert_eq!(pad.joysticks, [None; 2], "the picture is no place for it");

        // A game that reads a stick's way gets that.
        layout.follow(Some("2-analog"));
        pad.pointer_down(1, thumb, &layout, &vp);
        pad.pointer_move(1, (thumb.0 + 40.0, thumb.1), &layout, &vp);
        assert!(pad.value(PadAxis::LeftStickX) > 0.2 && held(&pad) == [0; 4]);

        layout.turn_steering();
        layout.controls_mut(TouchOrientation::Portrait)[0].x = 0.5;
        let mut again = TouchLayout::parse("arcade", &layout.to_text());
        assert_eq!(again.steers_label(), Some("D-Pad"));
        assert!(again.portrait.iter().all(|c| !matches!(c.kind, ControlKind::Ball { .. })));
        assert_eq!(again.to_text().matches(".b1 = ").count(), 2, "only what was changed is kept");
        again.follow(Some("2"));
        again.fit(0.75);
        assert!((again.portrait[0].x - 0.5).abs() < 0.001);
    }

    #[test]
    fn a_driving_game_has_the_pedals_and_buttons_that_it_says() {
        let mut layout = TouchLayout::default_for("arcade");
        let ids = |layout: &TouchLayout| {
            let all = layout.dressed(TouchOrientation::Landscape);
            all.into_iter()
                .map(|c| c.id)
                .filter(|id| OPTIONAL.contains(&id.as_str()))
                .collect::<Vec<_>>()
        };
        assert!(layout.follow(Some("drive;")) && ids(&layout).is_empty(), "a wheel and the gas");
        assert!(layout.follow(Some("drive;brake;gear_up=hi/lo;x1=oil slick")));
        assert!(!layout.follow(Some("drive;brake;gear_up=hi/lo;x1=oil slick")));
        assert_eq!(ids(&layout), ["brake", "gear_up", "x1"]);
        let all = layout.dressed(TouchOrientation::Portrait);
        let named = |label| {
            let is = |c: &ControlPlacement| matches!(c.kind, ControlKind::Shoulder { label: l, .. } if l == label);
            all.iter().any(is)
        };
        assert!(named("OIL SLICK"));

        let vp = compute_viewport_for((1080, 2400), [0.0; 4], 4.0 / 3.0, &layout);
        let middle = |id: &str| {
            let control = layout.portrait.iter().find(|c| c.id == id).expect("a control");
            let (x, y, ..) = TouchLayout::control_bounds(control, &vp);
            (x, y)
        };
        let mut pad = TouchPadState::default();
        let gas = middle("gas");
        pad.pointer_down(1, gas, &layout, &vp);
        assert_eq!(pad.pressure(PadButton::RightTrigger2), 1.0, "a touch is all of it");
        assert!(pad.is_pressed(PadButton::RightTrigger2));
        pad.pointer_move(1, (gas.0, gas.1 + 130.0), &layout, &vp);
        let some = pad.pressure(PadButton::RightTrigger2);
        assert!(some > 0.1 && some < 0.5 && !pad.is_pressed(PadButton::RightTrigger2), "{some}");
        pad.pointer_up(1, &layout, &vp);
        assert_eq!(pad.pressure(PadButton::RightTrigger2), 0.0);
        // What the game does not have is not there for a thumb either.
        assert!(!pad.pointer_down(2, middle("gear_down"), &layout, &vp));
        assert!(!pad.is_pressed(PadButton::LeftTrigger));
    }

    #[test]
    fn a_tap_on_the_picture_is_a_shot_after_the_gun_points_there() {
        let mut layout = TouchLayout::default_for("arcade");
        layout.follow(Some("gun;second"));
        for window in [(1080, 2400), (2400, 1080)] {
            let vp = compute_viewport_for(window, [0.0; 4], 4.0 / 3.0, &layout);
            let [x, y, w, h] = vp.game_rect;
            let mut pad = TouchPadState::default();
            // Also far left on a screen that lies, where a joystick would be otherwise.
            for (across, down) in [(0.25, 0.5), (0.12, 0.35)] {
                let at = (x + w * across, y + h * down);
                assert!(!pad.pointer_down(1, at, &layout, &vp));
                pad.pointer_up(1, &layout, &vp);
                let seen: Vec<_> = std::iter::from_fn(|| pad.tapped()).collect();
                assert_eq!(
                    seen.iter().map(|t| t.1).collect::<Vec<_>>(),
                    [false, false, true, true, true, true]
                );
                assert!(
                    seen.iter()
                        .all(|((x, y), _)| (x - across).abs() < 0.01 && (y - down).abs() < 0.01)
                );
            }
            pad.pointer_down(1, (x + w * 0.5, y + h * 0.5), &layout, &vp);
            assert_eq!((0..50).filter(|_| pad.tapped().is_some_and(|t| t.1)).count(), 48, "held");
        }
        // In a paddle's game a finger only moves it, and a stylus touches at once.
        for (system, game, presses) in [("arcade", Some("1-analog"), false), ("nds", None, true)] {
            let mut layout = TouchLayout::default_for(system);
            layout.follow(game);
            let vp = compute_viewport_for((1080, 2400), [0.0; 4], 4.0 / 3.0, &layout);
            let mut pad = TouchPadState::default();
            pad.pointer_down(1, (540.0, vp.game_rect[1] + 50.0), &layout, &vp);
            assert_eq!(pad.tapped().map(|t| t.1), Some(presses), "{system}");
        }
    }

    #[test]
    fn two_joysticks_are_the_directions_and_the_face_buttons() {
        let mut layout = TouchLayout::default_for("arcade");
        layout.follow(Some("twin"));
        let vp = compute_viewport_for((2400, 1080), [0.0; 4], 4.0 / 3.0, &layout);
        let mut pad = TouchPadState::default();
        pad.pointer_down(1, (300.0, 700.0), &layout, &vp);
        pad.pointer_down(2, (2100.0, 700.0), &layout, &vp);
        pad.pointer_move(1, (300.0, 600.0), &layout, &vp);
        pad.pointer_move(2, (2000.0, 700.0), &layout, &vp);
        assert!(pad.is_pressed(PadButton::DPadUp) && pad.is_pressed(PadButton::West));
        pad.pointer_up(1, &layout, &vp);
        assert!(!pad.is_pressed(PadButton::DPadUp) && pad.is_pressed(PadButton::West));
    }

    #[test]
    fn an_aiming_stick_is_the_right_one_and_fires_where_the_game_says_so() {
        for (game, fires, buttons) in
            [("aim;fires;b1;b2=bomb", true, 2), ("aim;b3=flash", false, 1)]
        {
            for window in [(2400, 1080), (1080, 2400)] {
                let mut layout = TouchLayout::default_for("arcade");
                layout.follow(Some(game));
                let vp = compute_viewport_for(window, [0.0; 4], 4.0 / 3.0, &layout);
                let way = if window.0 > window.1 {
                    TouchOrientation::Landscape
                } else {
                    TouchOrientation::Portrait
                };
                let shown = layout.dressed(way);
                let caps = shown.iter().filter(|c| matches!(c.kind, ControlKind::Circle { .. }));
                assert_eq!(caps.count(), buttons, "{game}");
                let aim = shown.iter().find(|c| c.id == "aim").expect("it has one");
                let at = (window.0 as f32 * aim.x, window.1 as f32 * aim.y);
                let mut pad = TouchPadState::default();
                pad.pointer_down(1, at, &layout, &vp);
                assert!(!pad.is_pressed(PadButton::South), "only aimed");
                pad.pointer_move(1, (at.0 - 400.0, at.1), &layout, &vp);
                assert!(pad.sticks[1][0] < -0.9 && pad.sticks[0] == [0.0; 2]);
                assert_eq!(pad.is_pressed(PadButton::South), fires, "{game}");
                pad.pointer_up(1, &layout, &vp);
                assert!(!pad.is_pressed(PadButton::South) && pad.sticks[1] == [0.0; 2]);
            }
        }
    }

    #[test]
    fn a_joystick_that_moves_leaves_nothing_behind() {
        let mut layout = TouchLayout::default_for("arcade");
        layout.follow(Some("2"));
        let vp = compute_viewport_for((540, 1200), [0.0; 4], 4.0 / 3.0, &layout);
        let mut renderer = TouchOverlayRenderer::default();
        let mut pad = TouchPadState::default();
        let mut shown = match renderer.update(&layout, &vp, &pad) {
            OverlayUpdate::Full(rgba, _) => rgba.to_vec(),
            _ => panic!("the first one is whole"),
        };
        pad.pointer_down(1, (60.0, 1100.0), &layout, &vp);
        for at in [(90.0, 1080.0), (240.0, 900.0), (70.0, 1150.0), (0.0, 0.0)] {
            if at == (0.0, 0.0) {
                pad.pointer_up(1, &layout, &vp);
            } else {
                pad.pointer_move(1, at, &layout, &vp);
            }
            let OverlayUpdate::Regions(regions) = renderer.update(&layout, &vp, &pad) else {
                panic!("only what changed");
            };
            for region in regions {
                for (row, line) in region.rgba.chunks(region.width as usize * 4).enumerate() {
                    let start = ((region.y as usize + row) * 540 + region.x as usize) * 4;
                    shown[start..start + line.len()].copy_from_slice(line);
                }
            }
            let mut whole = vec![0; 540 * 1200 * 4];
            render_rgba(&mut whole, &layout, &vp, Some(&pad), None);
            assert!(shown == whole, "at {at:?}");
        }
    }

    #[test]
    fn the_xbox_controller_has_all_that_the_real_one_has() {
        let layout = TouchLayout::default_for("xbox");
        for side in [TouchOrientation::Portrait, TouchOrientation::Landscape] {
            let mut ids: Vec<_> = layout.controls(side).iter().map(|c| c.id.as_str()).collect();
            ids.sort_unstable();
            let all = "a b back black dpad l3 lt menu r3 rt start stick_l stick_r white x y";
            assert_eq!(ids.join(" "), all);
        }
    }

    #[test]
    fn a_control_that_no_gamepad_has_is_a_button_of_the_core() {
        let mut layout = TouchLayout::default_for("psx");
        layout.choose(Some("dualshock"));
        let vp = compute_viewport_for((1080, 2400), [0.0; 4], 4.0 / 3.0, &layout);
        let analog = layout.portrait.iter().find(|c| c.id == "analog").expect("the button");
        let (x, y, ..) = TouchLayout::control_bounds(analog, &vp);
        let mut pad = TouchPadState::default();
        assert!(!pad.pointer_down(0, (x, y), &layout, &vp));
        assert!(pad.holds("analog") && !pad.holds("cross"));
        pad.pointer_up(0, &layout, &vp);
        assert!(!pad.holds("analog"));
    }

    #[test]
    fn coordinate_map_round_trips_per_system_and_orientation() {
        let dir = std::env::temp_dir().join(format!("emuforge_touch_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut layout = TouchLayout::default_for("snes");
        layout.mode = TouchMode::Bezel;
        layout.opacity = 0.48;
        layout.portrait[0].x = 0.25;
        layout.portrait[0].y = 0.72;
        layout.portrait[0].scale = 1.25;
        layout.landscape[0].x = 0.14;
        layout.write(&dir).expect("write coordinate map");

        let read = TouchLayout::read(&dir, "snes");
        let parsed = TouchLayout::parse("snes", &layout.to_text());
        assert_eq!(parsed.mode, read.mode);
        assert!((parsed.opacity - read.opacity).abs() < 0.01);
        assert!((parsed.portrait[0].x - read.portrait[0].x).abs() < 0.001);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read.mode, TouchMode::Bezel);
        assert!((read.opacity - 0.48).abs() < 0.02);
        assert!((read.portrait[0].x - 0.25).abs() < 0.001);
        assert!((read.portrait[0].y - 0.72).abs() < 0.001);
        assert!((read.portrait[0].scale - 1.25).abs() < 0.02);
        assert!((read.landscape[0].x - 0.14).abs() < 0.001);
    }

    #[test]
    fn screen_relocation_and_bezel_resize_round_trip_and_adapt_viewport() {
        let dir =
            std::env::temp_dir().join(format!("emuforge_touch_screen_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut layout = TouchLayout::default_for("nes");
        layout.mode = TouchMode::Bezel;
        layout.set_bezel_ratio(TouchOrientation::Portrait, Some(0.28));
        layout.set_screen(
            TouchOrientation::Portrait,
            Some(ScreenPlacement { x: 0.50, y: 0.20, scale: 0.80 }),
        );
        layout.set_bezel_ratio(TouchOrientation::Landscape, Some(0.14));
        layout.write(&dir).expect("write");

        let read = TouchLayout::read(&dir, "nes");
        let _ = std::fs::remove_dir_all(&dir);
        assert!((read.bezel_ratio(TouchOrientation::Portrait).unwrap() - 0.28).abs() < 0.001);
        assert!((read.bezel_ratio(TouchOrientation::Landscape).unwrap() - 0.14).abs() < 0.001);
        let sc = read.screen(TouchOrientation::Portrait).unwrap();
        assert!((sc.y - 0.20).abs() < 0.001);
        assert!((sc.scale - 0.80).abs() < 0.01);

        let vp = compute_viewport_for((1080, 2400), [0.0; 4], 4.0 / 3.0, &read);
        // Smaller bezel deck (0.28) starts lower on screen than default (0.45).
        assert!(vp.bezel_split[1] > 2400.0 * 0.70);
        // Landscape smaller bezel rails (0.14) leave wider center area.
        let vpl = compute_viewport_for((2400, 1080), [0.0; 4], 4.0 / 3.0, &read);
        assert!((vpl.bezel_split[0] - 2400.0 * 0.14).abs() < 2.0);
    }

    #[test]
    fn bezel_viewport_adapts_portrait_landscape_4_3_and_16_9() {
        // Portrait 4:3 leaves >= 44% height below for controller deck.
        let p = compute_viewport((1080, 2400), [0.0, 96.0, 0.0, 64.0], 4.0 / 3.0, TouchMode::Bezel);
        assert_eq!(p.orientation, TouchOrientation::Portrait);
        assert!(p.game_bounds.is_some());
        assert!(p.game_rect[1] + p.game_rect[3] < p.safe[1] + p.safe[3] * 0.56);

        // Landscape 16:9 still carves comfortable left and right bezel rails.
        let l16 =
            compute_viewport((2400, 1080), [96.0, 0.0, 48.0, 48.0], 16.0 / 9.0, TouchMode::Bezel);
        assert_eq!(l16.orientation, TouchOrientation::Landscape);
        assert!(l16.game_rect[0] - l16.safe[0] >= l16.safe[2] * 0.17);
        assert!(
            (l16.safe[0] + l16.safe[2]) - (l16.game_rect[0] + l16.game_rect[2])
                >= l16.safe[2] * 0.17
        );

        // Overlay mode does not shrink or bound the game viewport.
        let ov =
            compute_viewport((2400, 1080), [96.0, 0.0, 48.0, 48.0], 4.0 / 3.0, TouchMode::Overlay);
        assert!(ov.game_bounds.is_none());
    }

    #[test]
    fn multitouch_dpad_diagonals_and_simultaneous_buttons_work() {
        let layout = TouchLayout::default_for("nes");
        let vp = compute_viewport((1080, 2400), [0.0; 4], 4.0 / 3.0, TouchMode::Overlay);
        let mut pad = TouchPadState::default();

        let (dx, dy, drx, dry) = TouchLayout::control_bounds(&layout.portrait[0], &vp);
        let (ax, ay, _, _) = TouchLayout::control_bounds(&layout.portrait[2], &vp);

        // Finger 0 pushes D-pad up-right diagonal; Finger 1 presses A simultaneously.
        assert!(!pad.pointer_down(0, (dx + drx * 0.5, dy - dry * 0.5), &layout, &vp));
        assert!(!pad.pointer_down(1, (ax, ay), &layout, &vp));
        assert!(pad.is_pressed(PadButton::DPadUp));
        assert!(pad.is_pressed(PadButton::DPadRight));
        assert!(pad.is_pressed(PadButton::East));

        // Lifting finger 0 leaves A still pressed.
        pad.pointer_up(0, &layout, &vp);
        assert!(!pad.is_pressed(PadButton::DPadUp));
        assert!(pad.is_pressed(PadButton::East));
    }

    #[test]
    fn bezel_mode_leaves_transparent_cutout_for_game_screen() {
        let mut layout = TouchLayout::default_for("snes");
        layout.mode = TouchMode::Bezel;
        let vp = compute_viewport((320, 640), [0.0; 4], 4.0 / 3.0, TouchMode::Bezel);
        let mut rgba = vec![0u8; 320 * 640 * 4];
        render_rgba(&mut rgba, &layout, &vp, None, None);
        // Center of game screen cutout must be transparent (alpha == 0).
        let gx = (vp.game_rect[0] + vp.game_rect[2] * 0.5) as usize;
        let gy = (vp.game_rect[1] + vp.game_rect[3] * 0.5) as usize;
        assert_eq!(rgba[(gy * 320 + gx) * 4 + 3], 0, "game cutout must be transparent");
        // Bottom bezel area must be opaque (alpha == 255).
        assert_eq!(rgba[(600 * 320 + 160) * 4 + 3], 255, "bezel deck must be opaque");
    }

    #[test]
    fn portrait_overlay_places_game_high_up_and_nds_prioritizes_screen_width() {
        let nes = TouchLayout::default_for("nes");
        let vp_nes = compute_viewport_for((1080, 2400), [0.0, 100.0, 0.0, 60.0], 4.0 / 3.0, &nes);
        assert!(vp_nes.game_bounds.is_some(), "portrait overlay should position game screen");
        assert!(
            vp_nes.game_rect[1] < 140.0,
            "portrait overlay should start high up near top safe inset, got y={}",
            vp_nes.game_rect[1]
        );

        let mut nds = TouchLayout::default_for("nds");
        nds.mode = TouchMode::Bezel;
        let vp_nds = compute_viewport_for((1080, 2400), [0.0, 100.0, 0.0, 60.0], 2.0 / 3.0, &nds);
        assert!(
            vp_nds.game_rect[2] >= vp_nds.safe[2] * 0.94,
            "DS portrait bezel should fill horizontally, got width {} of {}",
            vp_nds.game_rect[2],
            vp_nds.safe[2]
        );
    }

    #[test]
    fn incremental_touch_overlay_renderer_emits_only_dirty_regions_matching_full_render() {
        let mut layout = TouchLayout::default_for("nes");
        layout.mode = TouchMode::Bezel;
        let vp = compute_viewport_for((360, 720), [0.0; 4], 4.0 / 3.0, &layout);
        let mut pad = TouchPadState::default();
        let mut renderer = TouchOverlayRenderer::default();

        // First update must emit Full.
        let mut screen = match renderer.update(&layout, &vp, &pad) {
            OverlayUpdate::Full(buf, size) => {
                assert_eq!(size, (360, 720));
                buf.to_vec()
            }
            _ => panic!("first update should be Full"),
        };

        // Press A button -> must emit only a small dirty sub-region, not Full!
        let (ax, ay, _, _) = TouchLayout::control_bounds(&layout.portrait[2], &vp);
        pad.pointer_down(1, (ax, ay), &layout, &vp);
        match renderer.update(&layout, &vp, &pad) {
            OverlayUpdate::Regions(regions) => {
                assert_eq!(regions.len(), 1);
                let r = &regions[0];
                assert!(
                    (r.width * r.height) < (360 * 720) / 10,
                    "dirty region should be a tiny fraction of full screen"
                );
                // Apply dirty region to `screen` and verify pixel-for-pixel match with full render.
                for dy in 0..r.height as usize {
                    let dst = ((r.y as usize + dy) * 360 + r.x as usize) * 4;
                    let src = dy * r.width as usize * 4;
                    screen[dst..dst + r.width as usize * 4]
                        .copy_from_slice(&r.rgba[src..src + r.width as usize * 4]);
                }
            }
            _ => panic!("pressing one button should emit dirty Regions"),
        }

        let mut expected = vec![0u8; 360 * 720 * 4];
        render_rgba(&mut expected, &layout, &vp, Some(&pad), None);
        assert_eq!(screen, expected, "incremental dirty-rect render must match full render");
    }

    #[test]
    fn gc_controller_profile_maps_all_controls_stays_apart_and_round_trips() {
        assert_eq!(canonical_system("gc"), "gc");
        assert_eq!(canonical_system("gamecube"), "gc");
        assert_eq!(canonical_system("gcemu"), "gc");
        assert!(pads("gc").is_empty());

        let layout = TouchLayout::default_for("gcemu");
        assert_eq!(layout.system, "gc");
        assert_eq!(layout.pad(), None);

        let expected_ids =
            ["l", "z", "r", "menu", "a", "b", "x", "y", "stick_l", "dpad", "stick_r", "start"];
        for side in [TouchOrientation::Portrait, TouchOrientation::Landscape] {
            let controls = layout.controls(side);
            assert_eq!(controls.len(), expected_ids.len(), "{side:?} control count");
            for id in expected_ids {
                assert!(controls.iter().any(|c| c.id == id), "missing {id} in gc {side:?} layout");
            }
        }

        let vp = compute_viewport_for((1080, 2400), [0.0, 80.0, 0.0, 60.0], 4.0 / 3.0, &layout);
        let find = |id: &str| layout.portrait.iter().find(|c| c.id == id).expect("control");
        let checks = [
            ("a", PadButton::South),
            ("b", PadButton::West),
            ("x", PadButton::East),
            ("y", PadButton::North),
            ("l", PadButton::LeftTrigger2),
            ("r", PadButton::RightTrigger2),
            ("z", PadButton::RightTrigger),
            ("start", PadButton::Start),
        ];
        for (id, expected_btn) in checks {
            let mut pad = TouchPadState::default();
            let (cx, cy, _, _) = TouchLayout::control_bounds(find(id), &vp);
            assert!(!pad.pointer_down(1, (cx, cy), &layout, &vp));
            assert!(pad.is_pressed(expected_btn), "{id} must trigger {expected_btn:?}");
        }

        let mut pad = TouchPadState::default();
        let (lx, ly, lrx, _) = TouchLayout::control_bounds(find("stick_l"), &vp);
        let (rx, ry, rrx, _) = TouchLayout::control_bounds(find("stick_r"), &vp);
        pad.pointer_down(1, (lx, ly), &layout, &vp);
        pad.pointer_move(1, (lx + lrx * 0.8, ly), &layout, &vp);
        pad.pointer_down(2, (rx, ry), &layout, &vp);
        pad.pointer_move(2, (rx, ry - rrx * 0.8), &layout, &vp);
        assert!(pad.value(PadAxis::LeftStickX) > 0.5, "stick_l right must emit +LeftStickX");
        assert!(pad.value(PadAxis::RightStickY) > 0.5, "stick_r up must emit +RightStickY");

        let mut custom = layout.clone();
        custom.mode = TouchMode::Bezel;
        let reparsed = TouchLayout::parse("gcemu", &custom.to_text());
        assert_eq!(reparsed.system, "gc");
        assert_eq!(reparsed.mode, TouchMode::Bezel);
        assert_eq!(reparsed.portrait.len(), custom.portrait.len());
        assert_eq!(reparsed.landscape.len(), custom.landscape.len());

        let mut rgba = vec![0u8; 360 * 720 * 4];
        let small_vp = compute_viewport_for((360, 720), [0.0; 4], 4.0 / 3.0, &custom);
        render_rgba(&mut rgba, &custom, &small_vp, None, None);
        assert_eq!(rgba[(680 * 360 + 180) * 4 + 3], 255, "gc bezel deck must render opaque");
    }

    #[test]
    fn ps2_dualshock2_profile_maps_all_controls_stays_apart_and_round_trips() {
        assert_eq!(canonical_system("ps2"), "ps2");
        assert_eq!(canonical_system("ps2emu"), "ps2");
        assert_eq!(canonical_system("playstation2"), "ps2");
        assert!(pads("ps2").is_empty());

        let layout = TouchLayout::default_for("ps2emu");
        assert_eq!(layout.system, "ps2");
        assert_eq!(layout.pad(), None);

        let expected_ids = [
            "l1", "l2", "r2", "r1", "menu", "triangle", "square", "circle", "cross", "stick_l",
            "dpad", "stick_r", "l3", "r3", "select", "start",
        ];
        for side in [TouchOrientation::Portrait, TouchOrientation::Landscape] {
            let controls = layout.controls(side);
            assert_eq!(controls.len(), expected_ids.len(), "{side:?} control count");
            for id in expected_ids {
                assert!(controls.iter().any(|c| c.id == id), "missing {id} in ps2 {side:?} layout");
            }
            assert!(
                !controls.iter().any(|c| c.id == "analog"),
                "ps2 DualShock 2 layout must not emit an unused ps1 analog button"
            );
        }

        // Verify zero overlap, zero picture intrusion, and safe-area bounds across 4 phone sizes.
        let screens = [(1080, 2400), (1080, 1920), (1344, 2992), (750, 1334)];
        let round = |kind| matches!(kind, ControlKind::Circle { .. } | ControlKind::Stick { .. });
        let mut wrong = Vec::new();
        for (short, long) in screens {
            for (window, insets) in
                [((short, long), [0.0, 80.0, 0.0, 60.0]), ((long, short), [80.0, 0.0, 60.0, 0.0])]
            {
                let vp = compute_viewport_for(window, insets, 4.0 / 3.0, &layout);
                let picture = vp.game_rect[1] + vp.game_rect[3];
                let all: Vec<_> = layout
                    .controls(vp.orientation)
                    .iter()
                    .map(|c| (c, TouchLayout::control_bounds(c, &vp)))
                    .collect();
                for (i, (a, (ax, ay, aw, ah))) in all.iter().enumerate() {
                    let what = format!("ps2 {} in {window:?}", a.id);
                    if vp.orientation == TouchOrientation::Portrait && ay - ah < picture - 1.0 {
                        wrong.push(format!("{what} is on the picture"));
                    }
                    let [x, y, w, h] = vp.safe;
                    let across = ax - aw >= x - 1.0 && ax + aw <= x + w + 1.0;
                    if !across || ay - ah < y - 1.0 || ay + ah > y + h + 1.0 {
                        wrong.push(format!("{what} is outside"));
                    }
                    for (b, (bx, by, bw, bh)) in &all[i + 1..] {
                        let (dx, dy) = ((ax - bx).abs(), (ay - by).abs());
                        let apart = if round(a.kind) && round(b.kind) {
                            dx.hypot(dy) >= aw + bw
                        } else {
                            dx >= aw + bw - 1.0 || dy >= ah + bh - 1.0
                        };
                        if !apart {
                            wrong.push(format!("{what} meets {}", b.id));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));

        // Verify touch presses map to the expected standard PadButtons & analog axes.
        let vp = compute_viewport_for((1080, 2400), [0.0, 80.0, 0.0, 60.0], 4.0 / 3.0, &layout);
        let find = |id: &str| layout.portrait.iter().find(|c| c.id == id).expect("control");
        let checks = [
            ("cross", PadButton::South),
            ("circle", PadButton::East),
            ("square", PadButton::West),
            ("triangle", PadButton::North),
            ("l1", PadButton::LeftTrigger),
            ("l2", PadButton::LeftTrigger2),
            ("r1", PadButton::RightTrigger),
            ("r2", PadButton::RightTrigger2),
            ("l3", PadButton::LeftThumb),
            ("r3", PadButton::RightThumb),
            ("select", PadButton::Select),
            ("start", PadButton::Start),
        ];
        for (id, expected_btn) in checks {
            let mut pad = TouchPadState::default();
            let (cx, cy, _, _) = TouchLayout::control_bounds(find(id), &vp);
            assert!(!pad.pointer_down(1, (cx, cy), &layout, &vp));
            assert!(pad.is_pressed(expected_btn), "{id} must trigger {expected_btn:?}");
        }

        // Verify left and right analog sticks emit positive/negative axes cleanly.
        let mut pad = TouchPadState::default();
        let (lx, ly, lrx, _) = TouchLayout::control_bounds(find("stick_l"), &vp);
        let (rx, ry, rrx, _) = TouchLayout::control_bounds(find("stick_r"), &vp);
        pad.pointer_down(1, (lx, ly), &layout, &vp);
        pad.pointer_move(1, (lx + lrx * 0.8, ly), &layout, &vp);
        pad.pointer_down(2, (rx, ry), &layout, &vp);
        pad.pointer_move(2, (rx, ry - rrx * 0.8), &layout, &vp);
        assert!(pad.value(PadAxis::LeftStickX) > 0.5, "stick_l right must emit +LeftStickX");
        assert!(pad.value(PadAxis::RightStickY) > 0.5, "stick_r up must emit +RightStickY");

        // Verify serialization round-trip and Bezel rendering.
        let mut custom = layout.clone();
        custom.mode = TouchMode::Bezel;
        let reparsed = TouchLayout::parse("ps2emu", &custom.to_text());
        assert_eq!(reparsed.system, "ps2");
        assert_eq!(reparsed.mode, TouchMode::Bezel);
        assert_eq!(reparsed.portrait.len(), custom.portrait.len());
        assert_eq!(reparsed.landscape.len(), custom.landscape.len());

        let mut rgba = vec![0u8; 360 * 720 * 4];
        let small_vp = compute_viewport_for((360, 720), [0.0; 4], 4.0 / 3.0, &custom);
        render_rgba(&mut rgba, &custom, &small_vp, None, None);
        assert_eq!(rgba[(680 * 360 + 180) * 4 + 3], 255, "ps2 bezel deck must render opaque");
    }

    #[test]
    fn nx2_switch2_profile_maps_all_controls_stays_apart_and_round_trips() {
        assert_eq!(canonical_system("nx2"), "nx2");
        assert_eq!(canonical_system("nx2emu"), "nx2");
        assert_eq!(canonical_system("switch2"), "nx2");
        assert!(pads("nx2").is_empty());

        let theme = console_theme("nx2emu");
        assert!((theme.aspect - 16.0 / 9.0).abs() < 0.001, "nx2 default aspect must be 16:9");

        let layout = TouchLayout::default_for("nx2emu");
        assert_eq!(layout.system, "nx2");
        assert_eq!(layout.pad(), None);

        let expected_ids = [
            "l", "zl", "zr", "r", "menu", "x", "y", "a", "b", "stick_l", "dpad", "stick_r", "l3",
            "r3", "minus", "plus",
        ];
        for side in [TouchOrientation::Portrait, TouchOrientation::Landscape] {
            let controls = layout.controls(side);
            assert_eq!(controls.len(), expected_ids.len(), "{side:?} control count");
            for id in expected_ids {
                assert!(controls.iter().any(|c| c.id == id), "missing {id} in nx2 {side:?} layout");
            }
        }

        // Verify touch presses map to the expected standard PadButtons (A=East, B=South, X=North, Y=West).
        let vp = compute_viewport_for((1080, 2400), [0.0, 80.0, 0.0, 60.0], 16.0 / 9.0, &layout);
        let find = |id: &str| layout.portrait.iter().find(|c| c.id == id).expect("control");
        let checks = [
            ("a", PadButton::East),
            ("b", PadButton::South),
            ("x", PadButton::North),
            ("y", PadButton::West),
            ("l", PadButton::LeftTrigger),
            ("zl", PadButton::LeftTrigger2),
            ("r", PadButton::RightTrigger),
            ("zr", PadButton::RightTrigger2),
            ("l3", PadButton::LeftThumb),
            ("r3", PadButton::RightThumb),
            ("minus", PadButton::Select),
            ("plus", PadButton::Start),
        ];
        for (id, expected_btn) in checks {
            let mut pad = TouchPadState::default();
            let (cx, cy, _, _) = TouchLayout::control_bounds(find(id), &vp);
            assert!(!pad.pointer_down(1, (cx, cy), &layout, &vp));
            assert!(pad.is_pressed(expected_btn), "{id} must trigger {expected_btn:?}");
        }

        // Verify left and right analog sticks emit positive/negative axes cleanly.
        let mut pad = TouchPadState::default();
        let (lx, ly, lrx, _) = TouchLayout::control_bounds(find("stick_l"), &vp);
        let (rx, ry, rrx, _) = TouchLayout::control_bounds(find("stick_r"), &vp);
        pad.pointer_down(1, (lx, ly), &layout, &vp);
        pad.pointer_move(1, (lx + lrx * 0.8, ly), &layout, &vp);
        pad.pointer_down(2, (rx, ry), &layout, &vp);
        pad.pointer_move(2, (rx, ry - rrx * 0.8), &layout, &vp);
        assert!(pad.value(PadAxis::LeftStickX) > 0.5, "stick_l right must emit +LeftStickX");
        assert!(pad.value(PadAxis::RightStickY) > 0.5, "stick_r up must emit +RightStickY");

        // Verify serialization round-trip and Bezel rendering.
        let mut custom = layout.clone();
        custom.mode = TouchMode::Bezel;
        let reparsed = TouchLayout::parse("nx2emu", &custom.to_text());
        assert_eq!(reparsed.system, "nx2");
        assert_eq!(reparsed.mode, TouchMode::Bezel);
        assert_eq!(reparsed.portrait.len(), custom.portrait.len());
        assert_eq!(reparsed.landscape.len(), custom.landscape.len());

        let mut rgba = vec![0u8; 360 * 720 * 4];
        let small_vp = compute_viewport_for((360, 720), [0.0; 4], 16.0 / 9.0, &custom);
        render_rgba(&mut rgba, &custom, &small_vp, None, None);
        assert_eq!(rgba[(680 * 360 + 180) * 4 + 3], 255, "nx2 bezel deck must render opaque");
    }

    #[test]
    fn dreamcast_layout_maps_controls_and_sticks_cleanly() {
        assert_eq!(canonical_system("dcemu"), "dc");
        assert_eq!(canonical_system("dreamcast"), "dc");
        assert_eq!(canonical_system("dc"), "dc");
        let theme = console_theme("dcemu");
        assert!((theme.aspect - 4.0 / 3.0).abs() < 0.001, "dc default aspect must be 4:3");

        let layout = TouchLayout::default_for("dcemu");
        assert_eq!(layout.system, "dc");
        assert_eq!(layout.pad(), None);

        let expected_ids = ["l", "r", "menu", "a", "b", "x", "y", "stick_l", "dpad", "start"];
        for side in [TouchOrientation::Portrait, TouchOrientation::Landscape] {
            let controls = layout.controls(side);
            assert_eq!(controls.len(), expected_ids.len(), "{side:?} control count");
            for id in expected_ids {
                assert!(controls.iter().any(|c| c.id == id), "missing {id} in dc {side:?} layout");
            }
        }

        // Verify touch presses map to dcemu's exact PadButtons (A=South, B=East, X=West, Y=North, L=L2, R=R2).
        let vp = compute_viewport_for((1080, 2400), [0.0, 80.0, 0.0, 60.0], 4.0 / 3.0, &layout);
        let find = |id: &str| layout.portrait.iter().find(|c| c.id == id).expect("control");
        let checks = [
            ("a", PadButton::South),
            ("b", PadButton::East),
            ("x", PadButton::West),
            ("y", PadButton::North),
            ("l", PadButton::LeftTrigger2),
            ("r", PadButton::RightTrigger2),
            ("start", PadButton::Start),
        ];
        for (id, expected_btn) in checks {
            let mut pad = TouchPadState::default();
            let (cx, cy, _, _) = TouchLayout::control_bounds(find(id), &vp);
            assert!(!pad.pointer_down(1, (cx, cy), &layout, &vp));
            assert!(pad.is_pressed(expected_btn), "{id} must trigger {expected_btn:?}");
        }

        // Verify left analog thumbstick emits horizontal/vertical axes cleanly.
        let mut pad = TouchPadState::default();
        let (lx, ly, lrx, _) = TouchLayout::control_bounds(find("stick_l"), &vp);
        pad.pointer_down(1, (lx, ly), &layout, &vp);
        pad.pointer_move(1, (lx + lrx * 0.8, ly), &layout, &vp);
        assert!(pad.value(PadAxis::LeftStickX) > 0.5, "stick_l right must emit +LeftStickX");

        // Verify serialization round-trip and Bezel rendering.
        let mut custom = layout.clone();
        custom.mode = TouchMode::Bezel;
        let reparsed = TouchLayout::parse("dcemu", &custom.to_text());
        assert_eq!(reparsed.system, "dc");
        assert_eq!(reparsed.mode, TouchMode::Bezel);
        assert_eq!(reparsed.portrait.len(), custom.portrait.len());
        assert_eq!(reparsed.landscape.len(), custom.landscape.len());

        let mut rgba = vec![0u8; 360 * 720 * 4];
        let small_vp = compute_viewport_for((360, 720), [0.0; 4], 4.0 / 3.0, &custom);
        render_rgba(&mut rgba, &custom, &small_vp, None, None);
        assert_eq!(rgba[(680 * 360 + 180) * 4 + 3], 255, "dc bezel deck must render opaque");
    }
}
