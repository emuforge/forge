//! **Built-in UI icons and gamepad prompt glyphs** for [`crate::ingame`], rendered via
//! [`super::draw::Face::Icons`] (Phosphor Icons, MIT) and [`super::draw::Face::Prompts`]
//! (PromptFont by Yukari "Shinmera" Hafner, SIL OFL 1.1).

/// Phosphor Icons Regular codepoints (`Face::Icons`).
pub mod ui {
    /// Game controller icon.
    pub const CONTROLLER: &str = "\u{e26e}";
    /// Settings gear icon.
    pub const GEAR: &str = "\u{e270}";
    /// Speaker icon.
    pub const SPEAKER: &str = "\u{e44a}";
    /// Sliders icon.
    pub const SLIDERS: &str = "\u{e434}";
    /// Disc icon.
    pub const DISC: &str = "\u{e564}";
    /// Globe / language icon.
    pub const GLOBE: &str = "\u{e288}";
    /// Monitor / display icon.
    pub const MONITOR: &str = "\u{e32e}";
    /// CPU / hardware icon.
    pub const CPU: &str = "\u{e610}";
    /// Refresh / reset icon.
    pub const REFRESH: &str = "\u{e094}";
    /// Trash / delete icon.
    pub const TRASH: &str = "\u{e4a6}";
    /// Checkmark icon.
    pub const CHECK: &str = "\u{e182}";
    /// Warning triangle icon.
    pub const WARNING: &str = "\u{e4e0}";
    /// Close X icon.
    pub const CLOSE: &str = "\u{e4f6}";
    /// Right caret icon.
    pub const CARET_RIGHT: &str = "\u{e13a}";
    /// Left caret icon.
    pub const CARET_LEFT: &str = "\u{e138}";
    /// Grid / save states icon.
    pub const GRID: &str = "\u{e464}";
    /// Image / screenshot icon.
    pub const IMAGE: &str = "\u{e2ca}";
    /// Play / resume triangle icon.
    pub const PLAY: &str = "\u{e3d0}";
    /// Keyboard icon.
    pub const KEYBOARD: &str = "\u{e2d8}";
    /// Back arrow icon.
    pub const ARROW_LEFT: &str = "\u{e058}";
    /// Sparkle / enhancements icon.
    pub const SPARKLE: &str = "\u{e6a2}";
    /// Database / game saves icon.
    pub const DATABASE: &str = "\u{e1de}";
    /// Folder / open another game icon.
    pub const FOLDER_OPEN: &str = "\u{e256}";
}

/// PromptFont controller glyphs (`Face::Prompts`).
pub mod prompt {
    /// South face button (A).
    pub const A: &str = "\u{21D3}";
    /// East face button (B).
    pub const B: &str = "\u{21D2}";
    /// West face button (X).
    pub const X: &str = "\u{21D0}";
    /// North face button (Y).
    pub const Y: &str = "\u{21D1}";
    /// Left shoulder (LB / L1).
    pub const LB: &str = "\u{2198}";
    /// Right shoulder (RB / R1).
    pub const RB: &str = "\u{2199}";
    /// Start / Menu button.
    pub const START: &str = "\u{21F8}";
    /// D-Pad glyph.
    pub const DPAD: &str = "\u{21CE}";
}
