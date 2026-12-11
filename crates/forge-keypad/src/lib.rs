//! Generalized on-screen keypad and compact keyboard overlay for emuforge.
//!
//! Promoted and generalized from `ivemu`'s Intellivision keypad overlay so any
//! console with a numeric keypad or compact keyboard (Intellivision,
//! ColecoVision, Atari 5200, Odyssey 2 / Videopac, Sega SC-3000, and custom
//! layouts) can share one zero-dependency, WASM-compatible implementation:
//!
//! - [`KeyCell`] and [`KeypadLayout`] describe arbitrary `rows x cols` grids.
//! - Built-in layouts: [`INTV_3X4`], [`COLECO_3X4`], [`ATARI5200_3X4`],
//!   [`ATARI5200_3X5`], [`ODYSSEY2_KEYBOARD`], and [`SC3000_KEYBOARD`].
//! - [`KeypadOverlay`] takes raw `(buttons: u32, axis_x: i16, axis_y: i16)`
//!   inputs, supports both hold-to-open and toggle-to-open triggers, wraps
//!   cleanly across grid edges, repeats held directions smoothly, and renders
//!   an alpha-blended RGBA8 overlay using a built-in 5x7 bitmap font.
//! - Zero rendering work when [`KeypadOverlay::is_active`] is `false`.

#![forbid(unsafe_code)]

/// Default menu choices for [`Opacity`].
pub const OPACITY_CHOICES: [&str; 4] = ["100%", "75%", "50%", "25%"];

/// Default menu choices for [`TriggerMode`].
pub const TRIGGER_MODE_CHOICES: [&str; 2] = ["Hold", "Toggle"];

/// Key code for Clear (`CLR`) on keyboard layouts.
pub const KEY_CLEAR: u16 = 0x08;

/// Key code for Enter / Return (`ENT` / `RET`) on keyboard layouts.
pub const KEY_ENTER: u16 = 0x0D;

/// Key code for Space (`SPC`) on keyboard layouts.
pub const KEY_SPACE: u16 = b' ' as u16;

/// Key code for Reset (`RST`) on keyboard layouts.
pub const KEY_RESET: u16 = 0x1B;

/// Key code for Run (`RUN`) on keyboard layouts.
pub const KEY_RUN: u16 = 0x12;

/// Key code for Delete (`DEL`) on keyboard layouts.
pub const KEY_DELETE: u16 = 0x7F;

/// Key code for Atari 5200 `Start` on [`ATARI5200_3X5`].
pub const KEY_START: u16 = 12;

/// Key code for Atari 5200 `Pause` on [`ATARI5200_3X5`].
pub const KEY_PAUSE: u16 = 13;

/// Key code for Atari 5200 `Reset` on [`ATARI5200_3X5`].
pub const KEY_ATARI_RESET: u16 = 14;

/// A single key cell inside a [`KeypadLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCell {
    /// Short ASCII label rendered inside the key cell (e.g. `"1"`, `"*"`, `"ENT"`).
    pub label: &'static str,
    /// Key code returned when this cell is confirmed.
    pub code: u16,
}

impl KeyCell {
    /// Constructs a new [`KeyCell`].
    #[inline]
    #[must_use]
    pub const fn new(label: &'static str, code: u16) -> Self {
        Self { label, code }
    }
}

/// Static description of a `rows x cols` keypad or keyboard grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeypadLayout {
    /// Number of grid rows.
    pub rows: u8,
    /// Number of grid columns.
    pub cols: u8,
    /// Row-major cells (`rows * cols` entries expected).
    pub cells: &'static [KeyCell],
}

impl KeypadLayout {
    /// Returns the cell at `(row, col)`, or `None` if out of bounds.
    #[inline]
    #[must_use]
    pub const fn cell(&self, row: u8, col: u8) -> Option<&'static KeyCell> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        let idx = (row as usize) * (self.cols as usize) + (col as usize);
        if idx < self.cells.len() { Some(&self.cells[idx]) } else { None }
    }

    /// Returns the number of defined cells in this layout.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.cells.len()
    }

    /// Returns `true` if this layout has zero rows, zero columns, or zero cells.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.rows == 0 || self.cols == 0 || self.cells.is_empty()
    }
}

/// 3x4 Intellivision keypad (`1..9, C, 0, E`, codes `0..=11`, matching `ivemu`).
pub const INTV_3X4: KeypadLayout = KeypadLayout {
    rows: 4,
    cols: 3,
    cells: &[
        KeyCell::new("1", 0),
        KeyCell::new("2", 1),
        KeyCell::new("3", 2),
        KeyCell::new("4", 3),
        KeyCell::new("5", 4),
        KeyCell::new("6", 5),
        KeyCell::new("7", 6),
        KeyCell::new("8", 7),
        KeyCell::new("9", 8),
        KeyCell::new("C", 9),
        KeyCell::new("0", 10),
        KeyCell::new("E", 11),
    ],
};

/// 3x4 ColecoVision keypad (`1..9, *, 0, #`, codes `0..=11`).
pub const COLECO_3X4: KeypadLayout = KeypadLayout {
    rows: 4,
    cols: 3,
    cells: &[
        KeyCell::new("1", 0),
        KeyCell::new("2", 1),
        KeyCell::new("3", 2),
        KeyCell::new("4", 3),
        KeyCell::new("5", 4),
        KeyCell::new("6", 5),
        KeyCell::new("7", 6),
        KeyCell::new("8", 7),
        KeyCell::new("9", 8),
        KeyCell::new("*", 9),
        KeyCell::new("0", 10),
        KeyCell::new("#", 11),
    ],
};

/// 3x4 Atari 5200 numeric keypad (`1..9, *, 0, #`, codes `0..=11`).
pub const ATARI5200_3X4: KeypadLayout = KeypadLayout { rows: 4, cols: 3, cells: COLECO_3X4.cells };

/// 3x5 Atari 5200 keypad including the `Start`, `Pause`, and `Reset` row (`codes 0..=14`).
pub const ATARI5200_3X5: KeypadLayout = KeypadLayout {
    rows: 5,
    cols: 3,
    cells: &[
        KeyCell::new("1", 0),
        KeyCell::new("2", 1),
        KeyCell::new("3", 2),
        KeyCell::new("4", 3),
        KeyCell::new("5", 4),
        KeyCell::new("6", 5),
        KeyCell::new("7", 6),
        KeyCell::new("8", 7),
        KeyCell::new("9", 8),
        KeyCell::new("*", 9),
        KeyCell::new("0", 10),
        KeyCell::new("#", 11),
        KeyCell::new("STA", KEY_START),
        KeyCell::new("PAU", KEY_PAUSE),
        KeyCell::new("RST", KEY_ATARI_RESET),
    ],
};

/// Compact 4x10 Odyssey 2 / Videopac keyboard (`0-9`, `A-Z`, `SPC`, `CLR`, `ENT`, `RST`).
///
/// Printable keys use ASCII codes (`b'0' as u16..=b'9' as u16`,
/// `b'A' as u16..=b'Z' as u16`, [`KEY_SPACE`]); special keys use
/// [`KEY_CLEAR`], [`KEY_ENTER`], and [`KEY_RESET`].
pub const ODYSSEY2_KEYBOARD: KeypadLayout = KeypadLayout {
    rows: 4,
    cols: 10,
    cells: &[
        KeyCell::new("1", b'1' as u16),
        KeyCell::new("2", b'2' as u16),
        KeyCell::new("3", b'3' as u16),
        KeyCell::new("4", b'4' as u16),
        KeyCell::new("5", b'5' as u16),
        KeyCell::new("6", b'6' as u16),
        KeyCell::new("7", b'7' as u16),
        KeyCell::new("8", b'8' as u16),
        KeyCell::new("9", b'9' as u16),
        KeyCell::new("0", b'0' as u16),
        KeyCell::new("Q", b'Q' as u16),
        KeyCell::new("W", b'W' as u16),
        KeyCell::new("E", b'E' as u16),
        KeyCell::new("R", b'R' as u16),
        KeyCell::new("T", b'T' as u16),
        KeyCell::new("Y", b'Y' as u16),
        KeyCell::new("U", b'U' as u16),
        KeyCell::new("I", b'I' as u16),
        KeyCell::new("O", b'O' as u16),
        KeyCell::new("P", b'P' as u16),
        KeyCell::new("A", b'A' as u16),
        KeyCell::new("S", b'S' as u16),
        KeyCell::new("D", b'D' as u16),
        KeyCell::new("F", b'F' as u16),
        KeyCell::new("G", b'G' as u16),
        KeyCell::new("H", b'H' as u16),
        KeyCell::new("J", b'J' as u16),
        KeyCell::new("K", b'K' as u16),
        KeyCell::new("L", b'L' as u16),
        KeyCell::new("CLR", KEY_CLEAR),
        KeyCell::new("Z", b'Z' as u16),
        KeyCell::new("X", b'X' as u16),
        KeyCell::new("C", b'C' as u16),
        KeyCell::new("V", b'V' as u16),
        KeyCell::new("B", b'B' as u16),
        KeyCell::new("N", b'N' as u16),
        KeyCell::new("M", b'M' as u16),
        KeyCell::new("SPC", KEY_SPACE),
        KeyCell::new("ENT", KEY_ENTER),
        KeyCell::new("RST", KEY_RESET),
    ],
};

/// Compact 4x10 Sega SC-3000 keyboard (`0-9`, `A-Z`, `DEL`, `SPC`, `RET`, `RUN`).
///
/// Printable keys use ASCII codes (`b'0' as u16..=b'9' as u16`,
/// `b'A' as u16..=b'Z' as u16`, [`KEY_SPACE`]); special keys use
/// [`KEY_DELETE`], [`KEY_ENTER`], and [`KEY_RUN`].
pub const SC3000_KEYBOARD: KeypadLayout = KeypadLayout {
    rows: 4,
    cols: 10,
    cells: &[
        KeyCell::new("1", b'1' as u16),
        KeyCell::new("2", b'2' as u16),
        KeyCell::new("3", b'3' as u16),
        KeyCell::new("4", b'4' as u16),
        KeyCell::new("5", b'5' as u16),
        KeyCell::new("6", b'6' as u16),
        KeyCell::new("7", b'7' as u16),
        KeyCell::new("8", b'8' as u16),
        KeyCell::new("9", b'9' as u16),
        KeyCell::new("0", b'0' as u16),
        KeyCell::new("Q", b'Q' as u16),
        KeyCell::new("W", b'W' as u16),
        KeyCell::new("E", b'E' as u16),
        KeyCell::new("R", b'R' as u16),
        KeyCell::new("T", b'T' as u16),
        KeyCell::new("Y", b'Y' as u16),
        KeyCell::new("U", b'U' as u16),
        KeyCell::new("I", b'I' as u16),
        KeyCell::new("O", b'O' as u16),
        KeyCell::new("P", b'P' as u16),
        KeyCell::new("A", b'A' as u16),
        KeyCell::new("S", b'S' as u16),
        KeyCell::new("D", b'D' as u16),
        KeyCell::new("F", b'F' as u16),
        KeyCell::new("G", b'G' as u16),
        KeyCell::new("H", b'H' as u16),
        KeyCell::new("J", b'J' as u16),
        KeyCell::new("K", b'K' as u16),
        KeyCell::new("L", b'L' as u16),
        KeyCell::new("DEL", KEY_DELETE),
        KeyCell::new("Z", b'Z' as u16),
        KeyCell::new("X", b'X' as u16),
        KeyCell::new("C", b'C' as u16),
        KeyCell::new("V", b'V' as u16),
        KeyCell::new("B", b'B' as u16),
        KeyCell::new("N", b'N' as u16),
        KeyCell::new("M", b'M' as u16),
        KeyCell::new("SPC", KEY_SPACE),
        KeyCell::new("RET", KEY_ENTER),
        KeyCell::new("RUN", KEY_RUN),
    ],
};

/// Visual opacity of the rendered keypad overlay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Opacity {
    /// 100% alpha scale (default).
    #[default]
    Opaque,
    /// 75% alpha scale.
    Light,
    /// 50% alpha scale.
    Medium,
    /// 25% alpha scale.
    Subtle,
}

impl Opacity {
    /// Menu choices matching [`Self::from_index`] and [`Self::to_index`].
    pub const CHOICES: [&str; 4] = OPACITY_CHOICES;

    /// Converts a menu index into an [`Opacity`] (unknown values default to [`Self::Opaque`]).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::Medium,
            3 => Self::Subtle,
            _ => Self::Opaque,
        }
    }

    /// Returns the menu index for this opacity (`0..=3`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::Opaque => 0,
            Self::Light => 1,
            Self::Medium => 2,
            Self::Subtle => 3,
        }
    }

    /// Returns the alpha multiplier in `0..=255` (`255`, `191`, `128`, or `64`).
    #[inline]
    #[must_use]
    pub const fn alpha_scale(self) -> u8 {
        match self {
            Self::Opaque => 255,
            Self::Light => 191,
            Self::Medium => 128,
            Self::Subtle => 64,
        }
    }
}

/// How the trigger button opens and closes [`KeypadOverlay`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TriggerMode {
    /// Overlay stays open only while the trigger button is held (like `ivemu`'s `L2`).
    #[default]
    Hold,
    /// Each press (rising edge) of the trigger button toggles the overlay open or closed.
    Toggle,
}

impl TriggerMode {
    /// Menu choices matching [`Self::from_index`] and [`Self::to_index`].
    pub const CHOICES: [&str; 2] = TRIGGER_MODE_CHOICES;

    /// Converts a menu index into a [`TriggerMode`] (unknown values default to [`Self::Hold`]).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Toggle,
            _ => Self::Hold,
        }
    }

    /// Returns the menu index for this mode (`0` or `1`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::Hold => 0,
            Self::Toggle => 1,
        }
    }
}

/// Input and navigation configuration for [`KeypadOverlay`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeypadConfig {
    /// Bit index in `buttons` for D-pad Up (default `0`).
    pub up_bit: u32,
    /// Bit index in `buttons` for D-pad Down (default `1`).
    pub down_bit: u32,
    /// Bit index in `buttons` for D-pad Left (default `2`).
    pub left_bit: u32,
    /// Bit index in `buttons` for D-pad Right (default `3`).
    pub right_bit: u32,
    /// Bit index in `buttons` that opens or toggles the overlay (default `10`).
    pub trigger_bit: u32,
    /// Bit index in `buttons` that presses the highlighted key (default `4`).
    pub confirm_bit: u32,
    /// Whether the trigger button holds or toggles the overlay open.
    pub trigger_mode: TriggerMode,
    /// Frames a direction must be held before auto-repeat begins (default `18`).
    pub repeat_delay: u8,
    /// Frames between repeated cursor steps once repeating (default `10`).
    pub repeat_interval: u8,
    /// Analog stick magnitude threshold (`axis_x` / `axis_y`) for cursor movement (default `16_384`).
    pub stick_threshold: i16,
    /// When `true` (default, matching `forge-app`), positive `axis_y` moves up and negative moves down.
    pub axis_y_up_positive: bool,
}

impl Default for KeypadConfig {
    fn default() -> Self {
        Self {
            up_bit: 0,
            down_bit: 1,
            left_bit: 2,
            right_bit: 3,
            trigger_bit: 10,
            confirm_bit: 4,
            trigger_mode: TriggerMode::Hold,
            repeat_delay: 18,
            repeat_interval: 10,
            stick_threshold: 16_384,
            axis_y_up_positive: true,
        }
    }
}

impl KeypadConfig {
    /// Creates a [`KeypadConfig`] with standard D-pad bits (`0..=3`) and custom trigger/confirm bits.
    #[inline]
    #[must_use]
    pub fn with_buttons(trigger_bit: u32, confirm_bit: u32) -> Self {
        Self { trigger_bit, confirm_bit, ..Self::default() }
    }
}

/// Per-player on-screen keypad/keyboard overlay state.
#[derive(Debug, Clone, Default)]
pub struct KeypadOverlay {
    config: KeypadConfig,
    active: bool,
    row: u8,
    col: u8,
    pressed: bool,
    prev_trigger: bool,
    prev_dir: (i8, i8),
    hold_frames: u8,
}

impl KeypadOverlay {
    /// Creates a new [`KeypadOverlay`] with the given [`KeypadConfig`].
    #[inline]
    #[must_use]
    pub const fn new(config: KeypadConfig) -> Self {
        Self {
            config,
            active: false,
            row: 0,
            col: 0,
            pressed: false,
            prev_trigger: false,
            prev_dir: (0, 0),
            hold_frames: 0,
        }
    }

    /// Returns the active [`KeypadConfig`].
    #[inline]
    #[must_use]
    pub const fn config(&self) -> &KeypadConfig {
        &self.config
    }

    /// Returns a mutable reference to the active [`KeypadConfig`].
    #[inline]
    pub fn config_mut(&mut self) -> &mut KeypadConfig {
        &mut self.config
    }

    /// Resets the overlay to its closed initial state (cursor at `(0, 0)`).
    pub fn reset(&mut self) {
        self.active = false;
        self.row = 0;
        self.col = 0;
        self.pressed = false;
        self.prev_trigger = false;
        self.prev_dir = (0, 0);
        self.hold_frames = 0;
    }

    /// Returns `true` when the overlay is currently visible and capturing navigation input.
    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Returns `true` when the highlighted key is currently being pressed.
    #[inline]
    #[must_use]
    pub const fn is_pressed(&self) -> bool {
        self.active && self.pressed
    }

    /// Returns the currently highlighted `(row, col)` cell.
    #[inline]
    #[must_use]
    pub const fn cursor(&self) -> (u8, u8) {
        (self.row, self.col)
    }

    /// Moves the cursor to `(row, col)` clamped inside `layout`.
    pub fn set_cursor(&mut self, row: u8, col: u8, layout: &KeypadLayout) {
        if layout.rows == 0 || layout.cols == 0 {
            self.row = 0;
            self.col = 0;
            return;
        }
        self.row = row.min(layout.rows - 1);
        self.col = col.min(layout.cols - 1);
    }

    /// Returns the key code of the currently highlighted cell in `layout`.
    #[inline]
    #[must_use]
    pub const fn selected_code(&self, layout: &KeypadLayout) -> Option<u16> {
        match layout.cell(self.row, self.col) {
            Some(cell) => Some(cell.code),
            None => None,
        }
    }

    /// Updates the overlay from one frame of raw `(buttons, axis_x, axis_y)` input.
    ///
    /// Returns `(active, pressed_code)`, where `active` indicates whether the
    /// overlay is open and `pressed_code` is `Some(code)` when the confirm
    /// button is held while open.
    pub fn update(
        &mut self,
        buttons: u32,
        axis_x: i16,
        axis_y: i16,
        layout: &KeypadLayout,
    ) -> (bool, Option<u16>) {
        if layout.is_empty() {
            self.close();
            self.prev_trigger = bit_is_set(buttons, self.config.trigger_bit);
            return (false, None);
        }

        // Clamp cursor in case the caller swapped to a smaller layout.
        if self.row >= layout.rows {
            self.row = layout.rows - 1;
        }
        if self.col >= layout.cols {
            self.col = layout.cols - 1;
        }

        let trigger_held = bit_is_set(buttons, self.config.trigger_bit);
        let was_active = self.active;

        match self.config.trigger_mode {
            TriggerMode::Hold => {
                self.active = trigger_held;
            }
            TriggerMode::Toggle => {
                if trigger_held && !self.prev_trigger {
                    self.active = !self.active;
                }
            }
        }
        self.prev_trigger = trigger_held;

        if !self.active {
            self.close();
            return (false, None);
        }

        let dir = self.read_direction(buttons, axis_x, axis_y);
        if !was_active {
            // Ignore any already-held direction on the opening frame.
            self.prev_dir = dir;
            self.hold_frames = 0;
        } else if dir == (0, 0) {
            self.prev_dir = (0, 0);
            self.hold_frames = 0;
        } else if dir != self.prev_dir {
            self.step_cursor(dir, layout);
            self.prev_dir = dir;
            self.hold_frames = 0;
        } else {
            self.hold_frames = self.hold_frames.saturating_add(1);
            let delay = self.config.repeat_delay;
            let interval = self.config.repeat_interval.max(1);
            if self.hold_frames >= delay {
                let elapsed = self.hold_frames - delay;
                if elapsed == 0 {
                    self.step_cursor(dir, layout);
                } else if elapsed >= interval {
                    self.step_cursor(dir, layout);
                    self.hold_frames = delay;
                }
            }
        }

        self.pressed = bit_is_set(buttons, self.config.confirm_bit);
        let code = if self.pressed { self.selected_code(layout) } else { None };
        (true, code)
    }

    /// Convenience wrapper over [`Self::update`] for bitmask-based 12-key to
    /// 16-key consoles (such as `ivemu`, `cvemu`, and `at00emu`).
    ///
    /// Maps a pressed key `code < 16` to `1u16 << code`.
    #[inline]
    pub fn update_bitmask(
        &mut self,
        buttons: u32,
        axis_x: i16,
        axis_y: i16,
        layout: &KeypadLayout,
    ) -> (bool, u16) {
        let (active, code) = self.update(buttons, axis_x, axis_y, layout);
        let mask = match code {
            Some(c) if c < 16 => 1u16 << c,
            _ => 0,
        };
        (active, mask)
    }

    /// Alpha-blends the keypad overlay onto an RGBA8 framebuffer (`width x height`).
    ///
    /// Performs zero work when `!self.is_active()`. When `align_right` is
    /// `true`, places the panel in the bottom-right corner (Player 1); when
    /// `false`, places it in the bottom-left corner (Player 2).
    #[inline]
    pub fn draw_rgba(
        &self,
        rgba: &mut [u8],
        width: usize,
        height: usize,
        layout: &KeypadLayout,
        align_right: bool,
        opacity: Opacity,
    ) {
        if !self.active {
            return;
        }
        let title = if align_right { "P1 KEY" } else { "P2 KEY" };
        self.draw_rgba_with_title(rgba, width, height, layout, title, align_right, opacity);
    }

    /// Alpha-blends the keypad overlay with a custom header title onto an RGBA8 framebuffer.
    ///
    /// Performs zero work when `!self.is_active()`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba_with_title(
        &self,
        rgba: &mut [u8],
        width: usize,
        height: usize,
        layout: &KeypadLayout,
        title: &str,
        align_right: bool,
        opacity: Opacity,
    ) {
        if !self.active || layout.is_empty() || width < 16 || height < 16 {
            return;
        }
        let Some(byte_len) = width.checked_mul(height).and_then(|n| n.checked_mul(4)) else {
            return;
        };
        if rgba.len() < byte_len {
            return;
        }

        let rows = usize::from(layout.rows);
        let cols = usize::from(layout.cols);
        let max_chars = layout.cells.iter().map(|c| c.label.len()).max().unwrap_or(1).max(1);

        let metrics = PanelMetrics::fit(width, height, rows, cols, max_chars);
        let x0 = if align_right {
            width.saturating_sub(metrics.panel_w + metrics.margin)
        } else {
            metrics.margin.min(width.saturating_sub(metrics.panel_w))
        };
        let y0 = height.saturating_sub(metrics.panel_h + metrics.margin);

        let mut frame = Frame { rgba: &mut rgba[..byte_len], w: width, h: height };
        let panel = Rect { x: x0, y: y0, w: metrics.panel_w, h: metrics.panel_h };

        // Semi-transparent dark bezel with warm gold border.
        frame.fill_rect(panel, scale_alpha([14, 16, 22, 215], opacity));
        frame.stroke_rect(panel, scale_alpha([212, 164, 56, 240], opacity));

        // Optional header title bar.
        let title_chars = title.chars().count();
        if metrics.header_h >= 7 && title_chars > 0 {
            let t_scale = metrics.title_scale;
            let char_advance = 6 * t_scale;
            let title_w = title_chars * char_advance - t_scale;
            if title_w + 4 <= metrics.panel_w {
                let tx = x0 + (metrics.panel_w - title_w) / 2;
                let ty = y0 + metrics.pad.min(4 * t_scale);
                let title_color = scale_alpha([224, 184, 88, 255], opacity);
                for (i, ch) in title.chars().enumerate() {
                    frame.draw_glyph_scaled(tx + i * char_advance, ty, ch, t_scale, title_color);
                }
            }
        }

        let grid_y = y0 + metrics.pad + metrics.header_h;
        for r in 0..rows {
            for c in 0..cols {
                let Some(key_cell) = layout.cell(r as u8, c as u8) else {
                    continue;
                };
                let selected = r as u8 == self.row && c as u8 == self.col;
                let cell = Rect {
                    x: x0 + metrics.pad + c * (metrics.cell_w + metrics.gap),
                    y: grid_y + r * (metrics.cell_h + metrics.gap),
                    w: metrics.cell_w,
                    h: metrics.cell_h,
                };

                let (fill, border, fg) = if selected && self.pressed {
                    ([245, 194, 66, 250], [255, 245, 200, 255], [20, 18, 16, 255])
                } else if selected {
                    ([68, 56, 26, 240], [248, 204, 84, 255], [255, 244, 204, 255])
                } else {
                    ([32, 36, 46, 225], [96, 104, 122, 235], [230, 234, 242, 255])
                };

                let fill = scale_alpha(fill, opacity);
                let border = scale_alpha(border, opacity);
                let fg = scale_alpha(fg, opacity);

                frame.fill_rect(cell, fill);
                frame.stroke_rect(cell, border);
                if selected && cell.w >= 4 && cell.h >= 4 {
                    frame.stroke_rect(
                        Rect { x: cell.x + 1, y: cell.y + 1, w: cell.w - 2, h: cell.h - 2 },
                        border,
                    );
                }

                draw_cell_label(&mut frame, cell, key_cell.label, metrics.ui_scale, fg);
            }
        }
    }

    fn close(&mut self) {
        self.active = false;
        self.pressed = false;
        self.prev_dir = (0, 0);
        self.hold_frames = 0;
    }

    fn read_direction(&self, buttons: u32, axis_x: i16, axis_y: i16) -> (i8, i8) {
        let thresh = i32::from(self.config.stick_threshold).abs();
        let ax = i32::from(axis_x);
        let ay = i32::from(axis_y);

        let mut dx: i8 = 0;
        let mut dy: i8 = 0;

        if bit_is_set(buttons, self.config.left_bit) || ax <= -thresh {
            dx -= 1;
        }
        if bit_is_set(buttons, self.config.right_bit) || ax >= thresh {
            dx += 1;
        }

        let stick_up = if self.config.axis_y_up_positive { ay >= thresh } else { ay <= -thresh };
        let stick_down = if self.config.axis_y_up_positive { ay <= -thresh } else { ay >= thresh };

        if bit_is_set(buttons, self.config.up_bit) || stick_up {
            dy -= 1;
        }
        if bit_is_set(buttons, self.config.down_bit) || stick_down {
            dy += 1;
        }
        (dx, dy)
    }

    fn step_cursor(&mut self, (dx, dy): (i8, i8), layout: &KeypadLayout) {
        if layout.cols > 0 {
            if dx < 0 {
                self.col = if self.col == 0 { layout.cols - 1 } else { self.col - 1 };
            } else if dx > 0 {
                self.col = (self.col + 1) % layout.cols;
            }
        }
        if layout.rows > 0 {
            if dy < 0 {
                self.row = if self.row == 0 { layout.rows - 1 } else { self.row - 1 };
            } else if dy > 0 {
                self.row = (self.row + 1) % layout.rows;
            }
        }
    }
}

#[inline]
const fn bit_is_set(buttons: u32, bit: u32) -> bool {
    bit < 32 && (buttons & (1u32 << bit)) != 0
}

#[inline]
const fn scale_alpha(color: [u8; 4], opacity: Opacity) -> [u8; 4] {
    let a = ((color[3] as u16 * opacity.alpha_scale() as u16 + 127) / 255) as u8;
    [color[0], color[1], color[2], a]
}

struct PanelMetrics {
    ui_scale: usize,
    title_scale: usize,
    cell_w: usize,
    cell_h: usize,
    gap: usize,
    pad: usize,
    header_h: usize,
    margin: usize,
    panel_w: usize,
    panel_h: usize,
}

impl PanelMetrics {
    fn fit(width: usize, height: usize, rows: usize, cols: usize, max_chars: usize) -> Self {
        let base_cell_w = if cols <= 4 { 22 } else { (max_chars * 6 + 4).max(16) };
        let base_cell_h = if cols <= 4 { 20 } else { 15 };
        let base_gap = if cols <= 4 { 3 } else { 2 };
        let base_pad = if cols <= 4 { 5 } else { 4 };
        let base_header_h = 12;
        let base_margin = 8;

        // Pick the largest integer UI scale (1..=3) that fits comfortably.
        let mut chosen_scale = 1usize;
        for scale in (1..=3usize).rev() {
            let pw = base_pad * 2 * scale
                + base_cell_w * scale * cols
                + base_gap * scale * cols.saturating_sub(1);
            let ph = base_pad * 2 * scale
                + base_header_h * scale
                + base_cell_h * scale * rows
                + base_gap * scale * rows.saturating_sub(1);
            let m = base_margin * scale;
            if pw + m * 2 <= width && ph + m * 2 <= height {
                chosen_scale = scale;
                break;
            }
        }

        let mut cell_w = base_cell_w * chosen_scale;
        let mut cell_h = base_cell_h * chosen_scale;
        let mut gap = base_gap * chosen_scale;
        let mut pad = base_pad * chosen_scale;
        let mut header_h = base_header_h * chosen_scale;
        let mut margin = base_margin * chosen_scale;

        let calc_w = |cw: usize, g: usize, p: usize| p * 2 + cw * cols + g * cols.saturating_sub(1);
        let calc_h = |ch: usize, g: usize, p: usize, hh: usize| {
            p * 2 + hh + ch * rows + g * rows.saturating_sub(1)
        };

        // Shrink horizontally if needed on narrow framebuffers.
        if calc_w(cell_w, gap, pad) + margin * 2 > width {
            margin = margin.min(2);
            pad = pad.min(2);
            gap = gap.min(1);
            let avail = width.saturating_sub(margin * 2 + pad * 2 + gap * cols.saturating_sub(1));
            cell_w = (avail / cols).max(6);
        }

        // Shrink vertically if needed on short framebuffers.
        if calc_h(cell_h, gap, pad, header_h) + margin * 2 > height {
            margin = margin.min(2);
            pad = pad.min(2);
            gap = gap.min(1);
            if calc_h(9, gap, pad, header_h) + margin * 2 > height {
                header_h = 0;
            }
            let avail = height
                .saturating_sub(margin * 2 + pad * 2 + header_h + gap * rows.saturating_sub(1));
            cell_h = (avail / rows).max(7);
        }

        let panel_w = calc_w(cell_w, gap, pad).min(width);
        let panel_h = calc_h(cell_h, gap, pad, header_h).min(height);

        Self {
            ui_scale: chosen_scale,
            title_scale: if header_h >= 12 * chosen_scale { chosen_scale } else { 1 },
            cell_w,
            cell_h,
            gap,
            pad,
            header_h,
            margin,
            panel_w,
            panel_h,
        }
    }
}

fn draw_cell_label(frame: &mut Frame<'_>, cell: Rect, label: &str, ui_scale: usize, fg: [u8; 4]) {
    if label.is_empty() {
        return;
    }
    let char_count = label.chars().count();
    let max_scale = if char_count == 1 { ui_scale * 2 } else { ui_scale };

    let mut chosen = 0usize;
    for s in (1..=max_scale).rev() {
        let text_w = (char_count * 6 - 1) * s;
        let text_h = 7 * s;
        if text_w + 2 <= cell.w && text_h + 2 <= cell.h {
            chosen = s;
            break;
        }
    }
    if chosen == 0 {
        return;
    }

    let text_w = (char_count * 6 - 1) * chosen;
    let text_h = 7 * chosen;
    let gx = cell.x + (cell.w - text_w) / 2;
    let gy = cell.y + (cell.h - text_h) / 2;
    let advance = 6 * chosen;
    for (i, ch) in label.chars().enumerate() {
        frame.draw_glyph_scaled(gx + i * advance, gy, ch, chosen, fg);
    }
}

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

struct Frame<'a> {
    rgba: &'a mut [u8],
    w: usize,
    h: usize,
}

impl Frame<'_> {
    #[inline]
    fn blend_pixel(&mut self, x: usize, y: usize, color: [u8; 4]) {
        if x >= self.w || y >= self.h {
            return;
        }
        let off = (y * self.w + x) * 4;
        if off + 3 >= self.rgba.len() {
            return;
        }
        let a = u16::from(color[3]);
        if a == 0 {
            return;
        }
        let inv = 255 - a;
        for ch in 0..3 {
            let dst = u16::from(self.rgba[off + ch]);
            let src = u16::from(color[ch]);
            self.rgba[off + ch] = ((src * a + dst * inv + 127) / 255) as u8;
        }
        self.rgba[off + 3] = 255;
    }

    fn fill_rect(&mut self, r: Rect, color: [u8; 4]) {
        let x_end = r.x.saturating_add(r.w).min(self.w);
        let y_end = r.y.saturating_add(r.h).min(self.h);
        for py in r.y..y_end {
            for px in r.x..x_end {
                self.blend_pixel(px, py, color);
            }
        }
    }

    fn stroke_rect(&mut self, r: Rect, color: [u8; 4]) {
        if r.w == 0 || r.h == 0 {
            return;
        }
        let x_end = r.x.saturating_add(r.w);
        let y_end = r.y.saturating_add(r.h);
        for px in r.x..x_end {
            self.blend_pixel(px, r.y, color);
            self.blend_pixel(px, y_end - 1, color);
        }
        for py in r.y..y_end {
            self.blend_pixel(r.x, py, color);
            self.blend_pixel(x_end - 1, py, color);
        }
    }

    fn draw_glyph_scaled(&mut self, x: usize, y: usize, ch: char, scale: usize, color: [u8; 4]) {
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5usize {
                if ((bits >> (4 - rx)) & 1) != 0 {
                    let px0 = x + rx * scale;
                    let py0 = y + ry * scale;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            self.blend_pixel(px0 + dx, py0 + dy, color);
                        }
                    }
                }
            }
        }
    }
}

/// 5x7 pixel bitmap font covering `0-9`, `A-Z`, `*`, `#`, space, and basic punctuation.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '*' => [0b00000, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0b00000],
        '#' => [0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010],
        '-' => [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '=' => [0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        '?' => [0b01110, 0b10001, 0b00010, 0b00100, 0b00100, 0b00000, 0b00100],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: u32 = 1 << 0;
    const DOWN: u32 = 1 << 1;
    const LEFT: u32 = 1 << 2;
    const RIGHT: u32 = 1 << 3;
    const CONFIRM: u32 = 1 << 4;
    const TRIGGER: u32 = 1 << 10;

    #[test]
    fn built_in_layouts_have_complete_cells_and_codes() {
        assert_eq!(INTV_3X4.len(), 12);
        assert_eq!(INTV_3X4.cell(0, 0), Some(&KeyCell::new("1", 0)));
        assert_eq!(INTV_3X4.cell(3, 0), Some(&KeyCell::new("C", 9)));
        assert_eq!(INTV_3X4.cell(3, 1), Some(&KeyCell::new("0", 10)));
        assert_eq!(INTV_3X4.cell(3, 2), Some(&KeyCell::new("E", 11)));

        assert_eq!(COLECO_3X4.len(), 12);
        assert_eq!(COLECO_3X4.cell(3, 0), Some(&KeyCell::new("*", 9)));
        assert_eq!(COLECO_3X4.cell(3, 2), Some(&KeyCell::new("#", 11)));

        assert_eq!(ATARI5200_3X4.len(), 12);
        assert_eq!(ATARI5200_3X5.len(), 15);
        assert_eq!(ATARI5200_3X5.cell(4, 0), Some(&KeyCell::new("STA", KEY_START)));
        assert_eq!(ATARI5200_3X5.cell(4, 1), Some(&KeyCell::new("PAU", KEY_PAUSE)));
        assert_eq!(ATARI5200_3X5.cell(4, 2), Some(&KeyCell::new("RST", KEY_ATARI_RESET)));

        // Verify Odyssey 2 and SC-3000 keyboards cover 0-9, A-Z, and required special keys.
        assert_eq!(ODYSSEY2_KEYBOARD.len(), 40);
        assert_eq!(SC3000_KEYBOARD.len(), 40);
        for layout in [&ODYSSEY2_KEYBOARD, &SC3000_KEYBOARD] {
            for ch in '0'..='9' {
                assert!(layout.cells.iter().any(|c| c.code == ch as u16), "missing digit {ch}");
            }
            for ch in 'A'..='Z' {
                assert!(layout.cells.iter().any(|c| c.code == ch as u16), "missing letter {ch}");
            }
            assert!(layout.cells.iter().any(|c| c.label == "SPC"));
        }
        assert!(ODYSSEY2_KEYBOARD.cells.iter().any(|c| c.label == "CLR"));
        assert!(ODYSSEY2_KEYBOARD.cells.iter().any(|c| c.label == "ENT"));
        assert!(SC3000_KEYBOARD.cells.iter().any(|c| c.label == "RET"));
        assert!(SC3000_KEYBOARD.cells.iter().any(|c| c.label == "RUN"));
    }

    #[test]
    fn hold_mode_navigation_wrapping_and_intv_bitmask_compatibility() {
        let mut kp = KeypadOverlay::default();
        assert!(!kp.is_active());

        // Inactive frame returns (false, 0).
        assert_eq!(kp.update_bitmask(CONFIRM, 0, 0, &INTV_3X4), (false, 0));

        // Open with trigger held and an already-held direction: cursor stays at (0, 0) ("1", bit 0).
        assert_eq!(kp.update_bitmask(TRIGGER | RIGHT, 0, 0, &INTV_3X4), (true, 0));
        assert_eq!(kp.cursor(), (0, 0));

        // Confirm on (0, 0) produces bit 0 ("1").
        assert_eq!(kp.update_bitmask(TRIGGER | CONFIRM, 0, 0, &INTV_3X4), (true, 1 << 0));

        // Wrap left from col 0 -> col 2 ("3", bit 2).
        assert_eq!(kp.update_bitmask(TRIGGER | LEFT, 0, 0, &INTV_3X4), (true, 0));
        assert_eq!(kp.cursor(), (0, 2));

        // Wrap up from row 0 -> row 3 ("E", bit 11).
        assert_eq!(kp.update_bitmask(TRIGGER | UP | CONFIRM, 0, 0, &INTV_3X4), (true, 1 << 11));
        assert_eq!(kp.cursor(), (3, 2));

        // Move left to (3, 1) -> "0" (bit 10), then left to (3, 0) -> "C" (bit 9).
        let _ = kp.update_bitmask(TRIGGER | LEFT, 0, 0, &INTV_3X4);
        assert_eq!(kp.cursor(), (3, 1));
        assert_eq!(kp.update_bitmask(TRIGGER | CONFIRM, 0, 0, &INTV_3X4), (true, 1 << 10));
        let _ = kp.update_bitmask(TRIGGER | LEFT, 0, 0, &INTV_3X4);
        assert_eq!(kp.cursor(), (3, 0));
        assert_eq!(kp.update_bitmask(TRIGGER | CONFIRM, 0, 0, &INTV_3X4), (true, 1 << 9));

        // Wrap down from row 3 -> row 0.
        let _ = kp.update_bitmask(TRIGGER | DOWN, 0, 0, &INTV_3X4);
        assert_eq!(kp.cursor(), (0, 0));

        // Release trigger closes overlay.
        assert_eq!(kp.update_bitmask(CONFIRM, 0, 0, &INTV_3X4), (false, 0));
        assert!(!kp.is_active());
    }

    #[test]
    fn toggle_mode_opens_and_closes_on_rising_edges() {
        let cfg = KeypadConfig { trigger_mode: TriggerMode::Toggle, ..KeypadConfig::default() };
        let mut kp = KeypadOverlay::new(cfg);

        // Rising edge opens.
        assert_eq!(kp.update(TRIGGER, 0, 0, &COLECO_3X4), (true, None));
        // Holding trigger does not immediately close.
        assert_eq!(kp.update(TRIGGER, 0, 0, &COLECO_3X4), (true, None));
        // Releasing trigger keeps overlay open and allows navigation + confirm.
        assert_eq!(kp.update(RIGHT, 0, 0, &COLECO_3X4), (true, None));
        assert_eq!(kp.cursor(), (0, 1));
        assert_eq!(kp.update(CONFIRM, 0, 0, &COLECO_3X4), (true, Some(1)));
        // Second rising edge closes.
        assert_eq!(kp.update(TRIGGER, 0, 0, &COLECO_3X4), (false, None));
        assert!(!kp.is_active());
        // Still closed while trigger held and released.
        assert_eq!(kp.update(TRIGGER, 0, 0, &COLECO_3X4), (false, None));
        assert_eq!(kp.update(0, 0, 0, &COLECO_3X4), (false, None));
    }

    #[test]
    fn analog_stick_and_repeat_timing() {
        let cfg = KeypadConfig { repeat_delay: 5, repeat_interval: 3, ..KeypadConfig::default() };
        let mut kp = KeypadOverlay::new(cfg);

        // Open overlay.
        let _ = kp.update(TRIGGER, 0, 0, &ODYSSEY2_KEYBOARD);
        assert_eq!(kp.cursor(), (0, 0));

        // Deflect stick right: immediate step to (0, 1).
        let _ = kp.update(TRIGGER, 20_000, 0, &ODYSSEY2_KEYBOARD);
        assert_eq!(kp.cursor(), (0, 1));

        // Hold 4 frames (below repeat_delay=5): still (0, 1).
        for _ in 0..4 {
            let _ = kp.update(TRIGGER, 20_000, 0, &ODYSSEY2_KEYBOARD);
            assert_eq!(kp.cursor(), (0, 1));
        }

        // 5th held frame triggers first repeat -> (0, 2).
        let _ = kp.update(TRIGGER, 20_000, 0, &ODYSSEY2_KEYBOARD);
        assert_eq!(kp.cursor(), (0, 2));

        // Next 2 frames stay at (0, 2), 3rd frame (repeat_interval=3) advances -> (0, 3).
        let _ = kp.update(TRIGGER, 20_000, 0, &ODYSSEY2_KEYBOARD);
        let _ = kp.update(TRIGGER, 20_000, 0, &ODYSSEY2_KEYBOARD);
        assert_eq!(kp.cursor(), (0, 2));
        let _ = kp.update(TRIGGER, 20_000, 0, &ODYSSEY2_KEYBOARD);
        assert_eq!(kp.cursor(), (0, 3));

        // Stick down (negative axis_y when axis_y_up_positive=true) moves row 0 -> 1.
        let _ = kp.update(TRIGGER, 0, -20_000, &ODYSSEY2_KEYBOARD);
        assert_eq!(kp.cursor(), (1, 3));
    }

    #[test]
    fn inactive_draw_is_exact_noop() {
        let kp = KeypadOverlay::default();
        let mut buf = vec![42u8; 320 * 200 * 4];
        let before = buf.clone();
        kp.draw_rgba(&mut buf, 320, 200, &INTV_3X4, true, Opacity::Opaque);
        assert_eq!(buf, before);
    }

    #[test]
    fn draw_bounds_safety_across_small_and_large_framebuffers_and_opacities() {
        let mut kp = KeypadOverlay::default();
        let _ = kp.update(TRIGGER, 0, 0, &INTV_3X4);
        assert!(kp.is_active());

        // Tiny / undersized buffers never panic.
        let mut empty: Vec<u8> = Vec::new();
        kp.draw_rgba(&mut empty, 0, 0, &INTV_3X4, true, Opacity::Opaque);
        kp.draw_rgba(&mut empty, 320, 200, &INTV_3X4, true, Opacity::Opaque);

        let mut tiny = vec![0u8; 16 * 16 * 4];
        kp.draw_rgba(&mut tiny, 16, 16, &INTV_3X4, false, Opacity::Medium);

        // Small retro framebuffer (160x144) with both 3x4 keypad and 4x10 keyboard.
        for &(w, h) in &[(160usize, 144usize), (256, 192), (320, 200), (640, 480), (1280, 720)] {
            for layout in [&INTV_3X4, &ATARI5200_3X5, &ODYSSEY2_KEYBOARD, &SC3000_KEYBOARD] {
                let mut fb = vec![10u8; w * h * 4];
                let before = fb.clone();
                kp.draw_rgba(&mut fb, w, h, layout, true, Opacity::Light);
                assert_ne!(
                    fb, before,
                    "expected visible pixels drawn for {w}x{h} ({}x{})",
                    layout.rows, layout.cols
                );
            }
        }

        // Opacity ordering: higher opacity blends more strongly than Subtle.
        let mut fb_opaque = vec![0u8; 320 * 200 * 4];
        let mut fb_subtle = vec![0u8; 320 * 200 * 4];
        kp.draw_rgba(&mut fb_opaque, 320, 200, &INTV_3X4, true, Opacity::Opaque);
        kp.draw_rgba(&mut fb_subtle, 320, 200, &INTV_3X4, true, Opacity::Subtle);
        let sum_opaque: u64 = fb_opaque.as_chunks::<4>().0.iter().map(|p| u64::from(p[0])).sum();
        let sum_subtle: u64 = fb_subtle.as_chunks::<4>().0.iter().map(|p| u64::from(p[0])).sum();
        assert!(sum_opaque > sum_subtle && sum_subtle > 0);

        for i in 0..OPACITY_CHOICES.len() {
            assert_eq!(Opacity::from_index(i).to_index(), i);
        }
    }
}
