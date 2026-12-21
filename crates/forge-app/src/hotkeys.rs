//! **Customizable gamepad combos and hotkeys**, shared by standalone emulators and the front
//! end (`hotkeys.txt`).
//!
//! Follows RetroArch's well-known ergonomics:
//! - A **Hotkey Enable** modifier button (default `select`) with a configurable **block delay**
//!   in frames (default 5) so brief taps of a shared button (such as Select / Insert Coin) still
//!   reach the game, while holding it unlocks single-button chords (`Select + R1` to save state,
//!   `Select + L1` to load state, `Select + X` to open the menu, `Select + Start` to quit, etc.).
//! - Dedicated multi-button **Menu Toggle** and **Quit Game** combos that work without holding
//!   Hotkey Enable (matching RetroArch's 10 standard gamepad combo presets, plus `Guide`).
//! - Customizable keyboard hotkeys, defaulting to forge-app's standard F-keys (`F1`/`Escape`,
//!   `F2`, `F4`, `F6`, `F7`, `F9`, `F11`, `F12`, `Tab`).

#[cfg(target_family = "wasm")]
use crate::clock::Instant;
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(not(target_family = "wasm"))]
use std::time::Instant;

#[cfg(not(target_family = "wasm"))]
use gilrs::Button as PadButton;
#[cfg(not(target_family = "wasm"))]
use winit::keyboard::{KeyCode, ModifiersState};

#[cfg(not(target_family = "wasm"))]
use crate::basics::{Action, PadRead};

/// The file name for hotkey settings.
pub const FILE: &str = "hotkeys.txt";

/// A single button on the standard gamepad, used for Hotkey Enable and hotkey action bindings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PadInput {
    /// Unbound.
    #[default]
    None,
    /// Bottom face button (Xbox A / PS Cross).
    South,
    /// Right face button (Xbox B / PS Circle).
    East,
    /// Left face button (Xbox X / PS Square).
    West,
    /// Top face button (Xbox Y / PS Triangle).
    North,
    /// D-pad up.
    Up,
    /// D-pad down.
    Down,
    /// D-pad left.
    Left,
    /// D-pad right.
    Right,
    /// Left shoulder (L1 / LB).
    L1,
    /// Right shoulder (R1 / RB).
    R1,
    /// Left trigger (L2 / LT).
    L2,
    /// Right trigger (R2 / RT).
    R2,
    /// Left stick click (L3).
    L3,
    /// Right stick click (R3).
    R3,
    /// Start / Options / Plus.
    Start,
    /// Select / Back / Minus.
    Select,
    /// Guide / Home button.
    Guide,
}

impl PadInput {
    /// All selectable gamepad inputs in display order.
    pub const ALL: [Self; 18] = [
        Self::None,
        Self::Select,
        Self::Start,
        Self::Guide,
        Self::South,
        Self::East,
        Self::West,
        Self::North,
        Self::L1,
        Self::R1,
        Self::L2,
        Self::R2,
        Self::L3,
        Self::R3,
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
    ];

    /// Canonical file key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::South => "south",
            Self::East => "east",
            Self::West => "west",
            Self::North => "north",
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::L1 => "l1",
            Self::R1 => "r1",
            Self::L2 => "l2",
            Self::R2 => "r2",
            Self::L3 => "l3",
            Self::R3 => "r3",
            Self::Start => "start",
            Self::Select => "select",
            Self::Guide => "guide",
        }
    }

    /// Human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::South => "South (A/Cross)",
            Self::East => "East (B/Circle)",
            Self::West => "West (X/Square)",
            Self::North => "North (Y/Tri)",
            Self::Up => "D-Pad Up",
            Self::Down => "D-Pad Down",
            Self::Left => "D-Pad Left",
            Self::Right => "D-Pad Right",
            Self::L1 => "L1 / LB",
            Self::R1 => "R1 / RB",
            Self::L2 => "L2 / LT",
            Self::R2 => "R2 / RT",
            Self::L3 => "L3 (Left Stick)",
            Self::R3 => "R3 (Right Stick)",
            Self::Start => "Start",
            Self::Select => "Select",
            Self::Guide => "Guide / Home",
        }
    }

    /// Short compact badge label.
    #[must_use]
    pub const fn short(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::South => "A / South",
            Self::East => "B / East",
            Self::West => "X / West",
            Self::North => "Y / North",
            Self::Up => "Up",
            Self::Down => "Down",
            Self::Left => "Left",
            Self::Right => "Right",
            Self::L1 => "L1",
            Self::R1 => "R1",
            Self::L2 => "L2",
            Self::R2 => "R2",
            Self::L3 => "L3",
            Self::R3 => "R3",
            Self::Start => "Start",
            Self::Select => "Select",
            Self::Guide => "Guide",
        }
    }

    /// Parses a canonical key name.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let lower = text.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|p| p.key() == lower)
    }

    /// Converts from a `gilrs::Button`.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn from_gilrs(button: PadButton) -> Option<Self> {
        Some(match button {
            PadButton::South => Self::South,
            PadButton::East => Self::East,
            PadButton::West => Self::West,
            PadButton::North => Self::North,
            PadButton::DPadUp => Self::Up,
            PadButton::DPadDown => Self::Down,
            PadButton::DPadLeft => Self::Left,
            PadButton::DPadRight => Self::Right,
            PadButton::LeftTrigger => Self::L1,
            PadButton::RightTrigger => Self::R1,
            PadButton::LeftTrigger2 => Self::L2,
            PadButton::RightTrigger2 => Self::R2,
            PadButton::LeftThumb => Self::L3,
            PadButton::RightThumb => Self::R3,
            PadButton::Start => Self::Start,
            PadButton::Select => Self::Select,
            PadButton::Mode => Self::Guide,
            _ => return None,
        })
    }

    /// Steps to the next or previous input in [`Self::ALL`].
    #[must_use]
    pub fn step(self, by: isize) -> Self {
        let at = Self::ALL.iter().position(|&p| p == self).unwrap_or(0) as isize;
        Self::ALL[(at + by).rem_euclid(Self::ALL.len() as isize) as usize]
    }

    /// Whether this button is set in a standard `PadSnapshot` bitmask (`0..=16`).
    #[must_use]
    pub const fn is_pressed_mask(self, mask: u32) -> bool {
        let bit = match self {
            Self::None => return false,
            Self::Up => 0,
            Self::Down => 1,
            Self::Left => 2,
            Self::Right => 3,
            Self::South => 4,
            Self::East => 5,
            Self::West => 6,
            Self::North => 7,
            Self::L1 => 8,
            Self::R1 => 9,
            Self::L2 => 10,
            Self::R2 => 11,
            Self::Start => 12,
            Self::Select => 13,
            Self::L3 => 14,
            Self::R3 => 15,
            Self::Guide => 16,
        };
        (mask & (1 << bit)) != 0
    }

    /// Whether this button is currently held on `pad`.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn is_pressed(self, pad: &(impl PadRead + ?Sized)) -> bool {
        let button = match self {
            Self::None => return false,
            Self::South => PadButton::South,
            Self::East => PadButton::East,
            Self::West => PadButton::West,
            Self::North => PadButton::North,
            Self::Up => PadButton::DPadUp,
            Self::Down => PadButton::DPadDown,
            Self::Left => PadButton::DPadLeft,
            Self::Right => PadButton::DPadRight,
            Self::L1 => PadButton::LeftTrigger,
            Self::R1 => PadButton::RightTrigger,
            Self::L2 => PadButton::LeftTrigger2,
            Self::R2 => PadButton::RightTrigger2,
            Self::L3 => PadButton::LeftThumb,
            Self::R3 => PadButton::RightThumb,
            Self::Start => PadButton::Start,
            Self::Select => PadButton::Select,
            Self::Guide => PadButton::Mode,
        };
        pad.is_pressed(button)
    }
}

/// Multi-button gamepad combo presets (matching RetroArch's standard combo table).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Combo {
    /// Disabled.
    #[default]
    None,
    /// Down + West/Y + L1 + R1.
    DownYL1R1,
    /// L3 + R3 (click both analog sticks).
    L3R3,
    /// L1 + R1 + Start + Select.
    L1R1StartSelect,
    /// Start + Select.
    StartSelect,
    /// L3 + R1.
    L3R1,
    /// L1 + R1.
    L1R1,
    /// Hold Start for 2 seconds.
    HoldStart2s,
    /// Hold Select for 2 seconds.
    HoldSelect2s,
    /// Down + Select.
    DownSelect,
    /// L2 + R2.
    L2R2,
}

impl Combo {
    /// All presets in RetroArch index order (0..=10).
    pub const ALL: [Self; 11] = [
        Self::None,
        Self::DownYL1R1,
        Self::L3R3,
        Self::L1R1StartSelect,
        Self::StartSelect,
        Self::L3R1,
        Self::L1R1,
        Self::HoldStart2s,
        Self::HoldSelect2s,
        Self::DownSelect,
        Self::L2R2,
    ];

    /// Canonical file key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::DownYL1R1 => "down_y_l1_r1",
            Self::L3R3 => "l3_r3",
            Self::L1R1StartSelect => "l1_r1_start_select",
            Self::StartSelect => "start_select",
            Self::L3R1 => "l3_r1",
            Self::L1R1 => "l1_r1",
            Self::HoldStart2s => "hold_start_2s",
            Self::HoldSelect2s => "hold_select_2s",
            Self::DownSelect => "down_select",
            Self::L2R2 => "l2_r2",
        }
    }

    /// Human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::DownYL1R1 => "Down + Y + L1 + R1",
            Self::L3R3 => "L3 + R3",
            Self::L1R1StartSelect => "L1 + R1 + Start + Select",
            Self::StartSelect => "Start + Select",
            Self::L3R1 => "L3 + R1",
            Self::L1R1 => "L1 + R1",
            Self::HoldStart2s => "Hold Start (2s)",
            Self::HoldSelect2s => "Hold Select (2s)",
            Self::DownSelect => "Down + Select",
            Self::L2R2 => "L2 + R2",
        }
    }

    /// Parses by key or numeric index.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        if let Ok(idx) = trimmed.parse::<usize>() {
            return Self::ALL.get(idx).copied();
        }
        let lower = trimmed.to_ascii_lowercase();
        Self::ALL.into_iter().find(|c| c.key() == lower)
    }

    /// Cycles presets.
    #[must_use]
    pub fn step(self, by: isize) -> Self {
        let at = Self::ALL.iter().position(|&c| c == self).unwrap_or(0) as isize;
        Self::ALL[(at + by).rem_euclid(Self::ALL.len() as isize) as usize]
    }

    /// Whether the buttons required by this combo are held in a `PadSnapshot` bitmask.
    #[must_use]
    pub const fn raw_held_mask(self, mask: u32) -> bool {
        match self {
            Self::None => false,
            Self::DownYL1R1 => {
                PadInput::Down.is_pressed_mask(mask)
                    && PadInput::West.is_pressed_mask(mask)
                    && PadInput::L1.is_pressed_mask(mask)
                    && PadInput::R1.is_pressed_mask(mask)
            }
            Self::L3R3 => PadInput::L3.is_pressed_mask(mask) && PadInput::R3.is_pressed_mask(mask),
            Self::L1R1StartSelect => {
                PadInput::L1.is_pressed_mask(mask)
                    && PadInput::R1.is_pressed_mask(mask)
                    && PadInput::Start.is_pressed_mask(mask)
                    && PadInput::Select.is_pressed_mask(mask)
            }
            Self::StartSelect => {
                PadInput::Start.is_pressed_mask(mask) && PadInput::Select.is_pressed_mask(mask)
            }
            Self::L3R1 => PadInput::L3.is_pressed_mask(mask) && PadInput::R1.is_pressed_mask(mask),
            Self::L1R1 => PadInput::L1.is_pressed_mask(mask) && PadInput::R1.is_pressed_mask(mask),
            Self::HoldStart2s => PadInput::Start.is_pressed_mask(mask),
            Self::HoldSelect2s => PadInput::Select.is_pressed_mask(mask),
            Self::DownSelect => {
                PadInput::Down.is_pressed_mask(mask) && PadInput::Select.is_pressed_mask(mask)
            }
            Self::L2R2 => PadInput::L2.is_pressed_mask(mask) && PadInput::R2.is_pressed_mask(mask),
        }
    }

    /// Whether the buttons required by this combo are currently held.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn raw_held(self, pad: &(impl PadRead + ?Sized)) -> bool {
        let on = |p: PadInput| p.is_pressed(pad);
        match self {
            Self::None => false,
            Self::DownYL1R1 => {
                on(PadInput::Down) && on(PadInput::West) && on(PadInput::L1) && on(PadInput::R1)
            }
            Self::L3R3 => on(PadInput::L3) && on(PadInput::R3),
            Self::L1R1StartSelect => {
                on(PadInput::L1) && on(PadInput::R1) && on(PadInput::Start) && on(PadInput::Select)
            }
            Self::StartSelect => on(PadInput::Start) && on(PadInput::Select),
            Self::L3R1 => on(PadInput::L3) && on(PadInput::R1),
            Self::L1R1 => on(PadInput::L1) && on(PadInput::R1),
            Self::HoldStart2s => on(PadInput::Start),
            Self::HoldSelect2s => on(PadInput::Select),
            Self::DownSelect => on(PadInput::Down) && on(PadInput::Select),
            Self::L2R2 => on(PadInput::L2) && on(PadInput::R2),
        }
    }

    /// Whether this combo requires a 2-second continuous hold.
    #[must_use]
    pub const fn needs_hold(self) -> bool {
        matches!(self, Self::HoldStart2s | Self::HoldSelect2s)
    }
}

/// Every customizable hotkey action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    /// Open or close the in-game menu.
    Menu,
    /// Quit the running game back to the library / exit standalone.
    Quit,
    /// Save state to the selected slot.
    SaveState,
    /// Load state from the selected slot.
    LoadState,
    /// Select previous savestate slot.
    SlotPrev,
    /// Select next savestate slot.
    SlotNext,
    /// Reset console.
    Reset,
    /// Capture screenshot.
    Screenshot,
    /// Hold to fast-forward.
    FastForwardHold,
    /// Toggle fast-forward on/off.
    FastForwardToggle,
    /// Toggle fullscreen.
    Fullscreen,
    /// Cycle streaming stats overlay (Off / Compact / Detailed).
    StatsOverlay,
    /// Opens or folds the co-op bar of a game that several play.
    CoopBar,
}

impl HotkeyAction {
    /// All chordable actions in display order.
    pub const ALL: [Self; 13] = [
        Self::Menu,
        Self::Quit,
        Self::SaveState,
        Self::LoadState,
        Self::SlotPrev,
        Self::SlotNext,
        Self::Reset,
        Self::Screenshot,
        Self::FastForwardHold,
        Self::FastForwardToggle,
        Self::Fullscreen,
        Self::StatsOverlay,
        Self::CoopBar,
    ];

    /// Canonical key in `hotkeys.txt`.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Menu => "menu",
            Self::Quit => "quit",
            Self::SaveState => "save_state",
            Self::LoadState => "load_state",
            Self::SlotPrev => "slot_prev",
            Self::SlotNext => "slot_next",
            Self::Reset => "reset",
            Self::Screenshot => "screenshot",
            Self::FastForwardHold => "fast_forward_hold",
            Self::FastForwardToggle => "fast_forward_toggle",
            Self::Fullscreen => "fullscreen",
            Self::StatsOverlay => "stats_overlay",
            Self::CoopBar => "coop_bar",
        }
    }

    /// Player-facing label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Menu => "Open / Close Menu",
            Self::Quit => "Exit Game",
            Self::SaveState => "Save State",
            Self::LoadState => "Load State",
            Self::SlotPrev => "Previous State Slot",
            Self::SlotNext => "Next State Slot",
            Self::Reset => "Reset Console",
            Self::Screenshot => "Take Screenshot",
            Self::FastForwardHold => "Fast-Forward (Hold)",
            Self::FastForwardToggle => "Fast-Forward (Toggle)",
            Self::Fullscreen => "Toggle Fullscreen",
            Self::StatsOverlay => "Stats Overlay (Cycle)",
            Self::CoopBar => "Co-op Bar",
        }
    }

    /// Converts to [`Action`] for standalone dispatch.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub const fn to_action(self) -> Option<Action> {
        Some(match self {
            Self::Menu => Action::Menu,
            Self::Quit => Action::Quit,
            Self::SaveState => Action::SaveState,
            Self::LoadState => Action::LoadState,
            Self::SlotPrev => Action::SlotBefore,
            Self::SlotNext => Action::NextSlot,
            Self::Reset => Action::Reset,
            Self::Screenshot => Action::Screenshot,
            Self::FastForwardToggle => Action::FastForwardToggle,
            Self::Fullscreen => Action::Fullscreen,
            Self::FastForwardHold | Self::StatsOverlay | Self::CoopBar => return None,
        })
    }
}

/// Complete persisted hotkey and combo configuration (`hotkeys.txt`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hotkeys {
    /// Held gamepad modifier button that unlocks chord actions (default `Select`).
    pub enable: PadInput,
    /// Frames to wait while `enable` is held before blocking normal game input (0..=15, default 5).
    pub block_delay: u8,
    /// Dedicated multi-button combo to toggle the in-game menu without Hotkey Enable.
    pub menu_combo: Combo,
    /// Dedicated multi-button combo to quit the running game without Hotkey Enable.
    pub quit_combo: Combo,
    /// Whether the physical Guide/Home button always toggles the in-game menu.
    pub guide_opens_menu: bool,
    /// Gamepad button paired with `enable` for each [`HotkeyAction`] (in `HotkeyAction::ALL` order).
    pub pad: [PadInput; 13],
    /// Optional custom keyboard key name (e.g. `"F2"`, `"KeyP"`, `""` for default) per action.
    pub keys: [String; 13],
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            enable: PadInput::Select,
            block_delay: 5,
            menu_combo: Combo::L3R3,
            quit_combo: Combo::None,
            guide_opens_menu: true,
            pad: [
                PadInput::West,  // Menu: Select + X
                PadInput::Start, // Quit: Select + Start
                PadInput::R1,    // SaveState: Select + R1
                PadInput::L1,    // LoadState: Select + L1
                PadInput::Left,  // SlotPrev: Select + Left
                PadInput::Right, // SlotNext: Select + Right
                PadInput::North, // Reset: Select + Y
                PadInput::R2,    // Screenshot: Select + R2
                PadInput::L2,    // FastForwardHold: Select + L2
                PadInput::R3,    // FastForwardToggle: Select + R3
                PadInput::None,  // Fullscreen
                PadInput::Down,  // StatsOverlay: Select + Down
                PadInput::Up,    // CoopBar: Select + Up
            ],
            keys: [
                "F1".into(),
                String::new(),
                "F2".into(),
                "F4".into(),
                "F6".into(),
                "F7".into(),
                "F9".into(),
                "F12".into(),
                "Tab".into(),
                String::new(),
                "F11".into(),
                "F3".into(),
                "F8".into(),
            ],
        }
    }
}

impl Hotkeys {
    /// Index of an action in [`Self::pad`] and [`Self::keys`].
    #[must_use]
    pub fn index(action: HotkeyAction) -> usize {
        HotkeyAction::ALL.iter().position(|&a| a == action).unwrap_or(0)
    }

    /// Gamepad chord button for `action`.
    #[must_use]
    pub fn pad_for(&self, action: HotkeyAction) -> PadInput {
        self.pad[Self::index(action)]
    }

    /// Sets the gamepad chord button for `action`.
    pub fn set_pad(&mut self, action: HotkeyAction, input: PadInput) {
        self.pad[Self::index(action)] = input;
    }

    /// Keyboard binding name for `action`.
    #[must_use]
    pub fn key_for(&self, action: HotkeyAction) -> &str {
        &self.keys[Self::index(action)]
    }

    /// Sets the keyboard binding name for `action`.
    pub fn set_key(&mut self, action: HotkeyAction, key: impl Into<String>) {
        self.keys[Self::index(action)] = key.into();
    }

    /// Resolves a keyboard key press against custom hotkeys, falling back to [`crate::basics::action`].
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn match_key(&self, key: KeyCode, modifiers: ModifiersState) -> Option<Action> {
        // Alt+Enter always toggles fullscreen, and Escape always toggles the menu.
        if matches!(key, KeyCode::Enter | KeyCode::NumpadEnter) && modifiers.alt_key() {
            return Some(Action::Fullscreen);
        }
        if key == KeyCode::Escape {
            return Some(Action::Menu);
        }
        let name = format!("{key:?}");
        for (i, action) in HotkeyAction::ALL.into_iter().enumerate() {
            if !self.keys[i].is_empty() && self.keys[i].eq_ignore_ascii_case(&name) {
                return action.to_action();
            }
        }
        None
    }

    /// The hotkey that is the host's to act on for `key` (the co-op bar's, the stats overlay's),
    /// where it is one.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn host_key(&self, key: KeyCode) -> Option<HotkeyAction> {
        let name = format!("{key:?}");
        [HotkeyAction::CoopBar, HotkeyAction::StatsOverlay]
            .into_iter()
            .find(|&action| self.key_for(action).eq_ignore_ascii_case(&name))
    }

    /// Whether `key` is the configured Fast-Forward (Hold) key.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn is_fast_forward_hold_key(&self, key: KeyCode) -> bool {
        let configured = self.key_for(HotkeyAction::FastForwardHold);
        if configured.is_empty() {
            return false;
        }
        format!("{key:?}").eq_ignore_ascii_case(configured)
    }

    /// Loads `hotkeys.txt` from `data_dir` if present, otherwise falls back to the shared
    /// `emuforge` data folder so standalone cores and the front end share one configuration.
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let local = data_dir.join(FILE);
        if let Some(text) = crate::texts::read(&local) {
            return Self::parse(&text);
        }
        if let Some(shared) = shared_path()
            && shared != local
            && let Some(text) = crate::texts::read(&shared)
        {
            return Self::parse(&text);
        }
        Self::default()
    }

    /// Reads `hotkeys.txt` from `dir` only (default if absent).
    #[must_use]
    pub fn read(dir: &Path) -> Self {
        crate::texts::read(&dir.join(FILE)).map_or_else(Self::default, |t| Self::parse(&t))
    }

    /// Writes `hotkeys.txt` atomically into `dir`.
    ///
    /// # Errors
    /// File system write error.
    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        crate::texts::write(&dir.join(FILE), &self.text())
    }

    /// Parses `hotkeys.txt`.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "enable" => {
                    if let Some(p) = PadInput::parse(v) {
                        cfg.enable = p;
                    }
                }
                "block_delay" => {
                    if let Ok(n) = v.parse::<u8>() {
                        cfg.block_delay = n.min(15);
                    }
                }
                "menu_combo" => {
                    if let Some(c) = Combo::parse(v) {
                        cfg.menu_combo = c;
                    }
                }
                "quit_combo" => {
                    if let Some(c) = Combo::parse(v) {
                        cfg.quit_combo = c;
                    }
                }
                "guide_opens_menu" => cfg.guide_opens_menu = v != "off" && v != "false",
                _ => {
                    if let Some(rest) = k.strip_prefix("pad_") {
                        if let Some(act) = HotkeyAction::ALL.into_iter().find(|a| a.key() == rest)
                            && let Some(p) = PadInput::parse(v)
                        {
                            cfg.set_pad(act, p);
                        }
                    } else if let Some(rest) = k.strip_prefix("key_")
                        && let Some(act) = HotkeyAction::ALL.into_iter().find(|a| a.key() == rest)
                    {
                        cfg.set_key(act, if v.eq_ignore_ascii_case("none") { "" } else { v });
                    }
                }
            }
        }
        cfg
    }

    /// Serializes to `hotkeys.txt`.
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = String::from(
            "# emuforge hotkeys and gamepad combos. Shared by standalone cores and the front end.\n",
        );
        out.push_str(&format!("enable = {}\n", self.enable.key()));
        out.push_str(&format!("block_delay = {}\n", self.block_delay));
        out.push_str(&format!("menu_combo = {}\n", self.menu_combo.key()));
        out.push_str(&format!("quit_combo = {}\n", self.quit_combo.key()));
        out.push_str(&format!(
            "guide_opens_menu = {}\n",
            if self.guide_opens_menu { "on" } else { "off" }
        ));
        for (i, action) in HotkeyAction::ALL.into_iter().enumerate() {
            out.push_str(&format!("pad_{} = {}\n", action.key(), self.pad[i].key()));
        }
        for (i, action) in HotkeyAction::ALL.into_iter().enumerate() {
            let k = if self.keys[i].is_empty() { "none" } else { &self.keys[i] };
            out.push_str(&format!("key_{} = {k}\n", action.key()));
        }
        out
    }
}

fn shared_path() -> Option<PathBuf> {
    crate::files::default_data_dir("emuforge").map(|d| d.join(FILE))
}

/// Duration required for `HoldStart2s` and `HoldSelect2s` combos.
const HOLD_DURATION: Duration = Duration::from_secs(2);

/// Edge-triggered runtime detector for gamepad hotkey chords and combos.
#[derive(Clone, Debug, Default)]
pub struct HotkeyTracker {
    /// How many consecutive polls `enable` has been held.
    enable_frames: u16,
    /// Bitmask of `HotkeyAction::ALL` currently held while `enable` was active.
    chord_held: u16,
    /// When `menu_combo` started being held (for hold-duration combos) and whether it fired.
    menu_since: Option<Instant>,
    menu_fired: bool,
    /// When `quit_combo` started being held and whether it fired.
    quit_since: Option<Instant>,
    quit_fired: bool,
    /// Whether Guide was held last poll.
    guide_held: bool,
    /// Whether any chord fired during the current `enable` hold.
    chord_used: bool,
}

/// Result of polling gamepad hotkeys for one tick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HotkeyPoll {
    /// Edge-triggered actions to execute now.
    pub triggered: Vec<HotkeyAction>,
    /// Whether `FastForwardHold` chord is actively held right now.
    pub fast_forward_held: bool,
    /// Whether normal gamepad input to the game should be suppressed this frame (hotkey active).
    pub block_game: bool,
}

impl HotkeyTracker {
    /// Evaluates `hotkeys` against the union of `PadSnapshot` button bitmasks (`0..=16`) at `now`.
    pub fn poll_masks(&mut self, hotkeys: &Hotkeys, masks: &[u32], now: Instant) -> HotkeyPoll {
        let mut out = HotkeyPoll::default();
        if masks.is_empty() {
            self.reset_state();
            return out;
        }
        let any_input = |input: PadInput| {
            input != PadInput::None && masks.iter().any(|&m| input.is_pressed_mask(m))
        };
        let any_combo =
            |combo: Combo| combo != Combo::None && masks.iter().any(|&m| combo.raw_held_mask(m));

        let guide = hotkeys.guide_opens_menu && any_input(PadInput::Guide);
        if guide && !self.guide_held {
            out.triggered.push(HotkeyAction::Menu);
        }
        self.guide_held = guide;

        if Self::check_combo(
            hotkeys.menu_combo,
            any_combo(hotkeys.menu_combo),
            now,
            &mut self.menu_since,
            &mut self.menu_fired,
        ) && !out.triggered.contains(&HotkeyAction::Menu)
        {
            out.triggered.push(HotkeyAction::Menu);
        }

        if Self::check_combo(
            hotkeys.quit_combo,
            any_combo(hotkeys.quit_combo),
            now,
            &mut self.quit_since,
            &mut self.quit_fired,
        ) {
            out.triggered.push(HotkeyAction::Quit);
        }

        let enable_held = any_input(hotkeys.enable);
        if enable_held {
            self.enable_frames = self.enable_frames.saturating_add(1);
            let mut now_chords: u16 = 0;
            for (i, action) in HotkeyAction::ALL.into_iter().enumerate() {
                let btn = hotkeys.pad[i];
                if btn == PadInput::None || btn == hotkeys.enable {
                    continue;
                }
                if any_input(btn) {
                    let bit = 1u16 << i;
                    now_chords |= bit;
                    if action == HotkeyAction::FastForwardHold {
                        out.fast_forward_held = true;
                        self.chord_used = true;
                    } else if self.chord_held & bit == 0 {
                        self.chord_used = true;
                        if !out.triggered.contains(&action) {
                            out.triggered.push(action);
                        }
                    }
                }
            }
            self.chord_held = now_chords;
            if self.chord_used || self.enable_frames > u16::from(hotkeys.block_delay) {
                out.block_game = true;
            }
        } else {
            self.enable_frames = 0;
            self.chord_held = 0;
            self.chord_used = false;
        }
        if !out.triggered.is_empty() {
            out.block_game = true;
        }
        out
    }

    /// Evaluates `hotkeys` against the union of all connected gamepads at `now`.
    #[cfg(not(target_family = "wasm"))]
    pub fn poll(&mut self, hotkeys: &Hotkeys, pads: &[&dyn PadRead], now: Instant) -> HotkeyPoll {
        let mut out = HotkeyPoll::default();
        if pads.is_empty() {
            self.reset_state();
            return out;
        }
        let any_input =
            |input: PadInput| input != PadInput::None && pads.iter().any(|p| input.is_pressed(*p));
        let any_combo =
            |combo: Combo| combo != Combo::None && pads.iter().any(|p| combo.raw_held(*p));

        // 1. Guide button (always available if enabled).
        let guide = hotkeys.guide_opens_menu && any_input(PadInput::Guide);
        if guide && !self.guide_held {
            out.triggered.push(HotkeyAction::Menu);
        }
        self.guide_held = guide;

        // 2. Dedicated Menu Toggle combo.
        if Self::check_combo(
            hotkeys.menu_combo,
            any_combo(hotkeys.menu_combo),
            now,
            &mut self.menu_since,
            &mut self.menu_fired,
        ) && !out.triggered.contains(&HotkeyAction::Menu)
        {
            out.triggered.push(HotkeyAction::Menu);
        }

        // 3. Dedicated Quit combo.
        if Self::check_combo(
            hotkeys.quit_combo,
            any_combo(hotkeys.quit_combo),
            now,
            &mut self.quit_since,
            &mut self.quit_fired,
        ) {
            out.triggered.push(HotkeyAction::Quit);
        }

        // 4. Hotkey Enable + Chord buttons.
        let enable_held = any_input(hotkeys.enable);
        if enable_held {
            self.enable_frames = self.enable_frames.saturating_add(1);
            let mut now_chords: u16 = 0;
            for (i, action) in HotkeyAction::ALL.into_iter().enumerate() {
                let btn = hotkeys.pad[i];
                if btn == PadInput::None || btn == hotkeys.enable {
                    continue;
                }
                if any_input(btn) {
                    let bit = 1u16 << i;
                    now_chords |= bit;
                    if action == HotkeyAction::FastForwardHold {
                        out.fast_forward_held = true;
                        self.chord_used = true;
                    } else if self.chord_held & bit == 0 {
                        self.chord_used = true;
                        if !out.triggered.contains(&action) {
                            out.triggered.push(action);
                        }
                    }
                }
            }
            self.chord_held = now_chords;
            if self.chord_used || self.enable_frames > u16::from(hotkeys.block_delay) {
                out.block_game = true;
            }
        } else {
            self.enable_frames = 0;
            self.chord_held = 0;
            self.chord_used = false;
        }
        if !out.triggered.is_empty() {
            out.block_game = true;
        }
        out
    }

    fn check_combo(
        combo: Combo,
        held: bool,
        now: Instant,
        since: &mut Option<Instant>,
        fired: &mut bool,
    ) -> bool {
        if !held {
            *since = None;
            *fired = false;
            return false;
        }
        let start = *since.get_or_insert(now);
        if *fired {
            return false;
        }
        if !combo.needs_hold() || now.duration_since(start) >= HOLD_DURATION {
            *fired = true;
            return true;
        }
        false
    }

    fn reset_state(&mut self) {
        self.enable_frames = 0;
        self.chord_held = 0;
        self.menu_since = None;
        self.menu_fired = false;
        self.quit_since = None;
        self.quit_fired = false;
        self.guide_held = false;
        self.chord_used = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gilrs::Axis;

    #[derive(Default)]
    struct FakePad(Vec<PadButton>);

    impl PadRead for FakePad {
        fn is_pressed(&self, button: PadButton) -> bool {
            self.0.contains(&button)
        }
        fn value(&self, _axis: Axis) -> f32 {
            0.0
        }
        fn pressure(&self, button: PadButton) -> f32 {
            if self.is_pressed(button) { 1.0 } else { 0.0 }
        }
    }

    #[test]
    fn hotkeys_round_trip_through_text() {
        let mut hk = Hotkeys {
            enable: PadInput::L3,
            block_delay: 8,
            menu_combo: Combo::StartSelect,
            quit_combo: Combo::HoldStart2s,
            ..Hotkeys::default()
        };
        hk.set_pad(HotkeyAction::SaveState, PadInput::North);
        hk.set_key(HotkeyAction::SaveState, "F5");
        let parsed = Hotkeys::parse(&hk.text());
        assert_eq!(parsed, hk);
    }

    #[test]
    fn hotkey_chords_respect_block_delay_and_edge_trigger() {
        let hk = Hotkeys::default(); // enable = Select, block_delay = 5, SaveState = R1
        let mut tracker = HotkeyTracker::default();
        let t0 = Instant::now();
        let select_only = FakePad(vec![PadButton::Select]);
        // First 5 frames of holding Select alone should NOT block the game (so short taps work).
        for f in 1..=5 {
            let poll = tracker.poll(&hk, &[&select_only], t0 + Duration::from_millis(f * 16));
            assert!(poll.triggered.is_empty());
            assert!(!poll.block_game, "frame {f} should stay unblocked");
        }
        // Frame 6 exceeds block_delay -> blocks game.
        let poll6 = tracker.poll(&hk, &[&select_only], t0 + Duration::from_millis(96));
        assert!(poll6.block_game);

        // Pressing R1 while Select is held triggers SaveState once.
        let select_r1 = FakePad(vec![PadButton::Select, PadButton::RightTrigger]);
        let p_save = tracker.poll(&hk, &[&select_r1], t0 + Duration::from_millis(112));
        assert_eq!(p_save.triggered, vec![HotkeyAction::SaveState]);
        assert!(p_save.block_game);
        // Holding R1 next frame does not fire again.
        let p_repeat = tracker.poll(&hk, &[&select_r1], t0 + Duration::from_millis(128));
        assert!(p_repeat.triggered.is_empty());
    }

    #[test]
    fn dedicated_combos_and_hold_combos_fire_once() {
        let hk = Hotkeys {
            menu_combo: Combo::L3R3,
            quit_combo: Combo::HoldStart2s,
            ..Hotkeys::default()
        };
        let mut tracker = HotkeyTracker::default();
        let t0 = Instant::now();

        let l3r3 = FakePad(vec![PadButton::LeftThumb, PadButton::RightThumb]);
        let p1 = tracker.poll(&hk, &[&l3r3], t0);
        assert_eq!(p1.triggered, vec![HotkeyAction::Menu]);
        let p2 = tracker.poll(&hk, &[&l3r3], t0 + Duration::from_millis(50));
        assert!(p2.triggered.is_empty());

        let start = FakePad(vec![PadButton::Start]);
        assert!(tracker.poll(&hk, &[&start], t0 + Duration::from_secs(1)).triggered.is_empty());
        assert!(
            tracker.poll(&hk, &[&start], t0 + Duration::from_millis(2999)).triggered.is_empty()
        );
        let p_quit = tracker.poll(&hk, &[&start], t0 + Duration::from_secs(3));
        assert_eq!(p_quit.triggered, vec![HotkeyAction::Quit]);
    }
}
