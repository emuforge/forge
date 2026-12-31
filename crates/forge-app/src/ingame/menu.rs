//! **Mini-frontend pause and settings menu (`MiniMenu`)**, implementing [`crate::shell::GameMenu`].

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use forge_menu::{SLOTS, Values};

use crate::clock::Instant;
use crate::control::{Control, Itself, Target};
use crate::session::{Owner, SettingNow};
use crate::shell::{Button, DisplayMetrics, DragPhase, GameMenu, InputSource, MenuFlow, Point};
use crate::touch_controls::{TouchLayout, TouchMode, canonical_system, pads as touch_pads};
use crate::ui_gpu::UiFrame;

use super::draw::{Canvas, Face, Image, Rect, Rgba, Text};
use super::i18n::{self, Locale, t, tf};
use super::icons::{prompt, ui};
use super::scroll::Overscroll;
use super::settings::{
    SettingCategory, categorize, localized_description, localized_label, localized_value,
};

/// Visibility mode for on-screen touch controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TouchMenuMode {
    /// Show automatically on touch input and hide when a physical gamepad is active.
    #[default]
    Auto,
    /// Always show touch controls over the game.
    On,
    /// Never show touch controls.
    Off,
}

impl TouchMenuMode {
    /// Canonical lowercase string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// Parses `"auto"`, `"on"`, or `"off"`.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "on" | "always" | "true" => Self::On,
            "off" | "none" | "false" => Self::Off,
            _ => Self::Auto,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Auto => t("core_setting.value.auto"),
            Self::On => t("core_setting.value.on"),
            Self::Off => t("core_setting.value.off"),
        }
    }

    fn step(self, delta: isize) -> Self {
        let all = [Self::Auto, Self::On, Self::Off];
        let idx = all.iter().position(|&m| m == self).unwrap_or(0);
        let next = (idx as isize + delta).rem_euclid(all.len() as isize) as usize;
        all[next]
    }
}

/// Host capabilities and initial options for [`MiniMenu`].
#[derive(Clone, Debug)]
pub struct MenuConfig {
    /// Maximum number of savestate slots displayed (`1..=SLOTS`).
    pub slot_count: usize,
    /// Whether the host can pick/open another ROM from the menu (true in web player).
    pub can_open_another: bool,
    /// Whether the host supports closing the current game without exiting the process.
    pub can_close_game: bool,
    /// Whether the host can quit the process (true in standalone desktop/mobile).
    pub can_quit: bool,
    /// Whether the host handles importing an external battery save file.
    pub can_import_save: bool,
    /// Whether the host provides a Swap Disc picker even without a local `.m3u` playlist.
    pub can_swap_disc_picker: bool,
    /// Whether the Touch Controls page is shown in the sidebar.
    pub show_touch_page: bool,
    /// Whether Game Saves page is shown.
    pub show_saves_page: bool,
    /// Whether Controls remapping is shown.
    pub show_controls_page: bool,
    /// Whether Save States page is shown.
    pub show_states_page: bool,
}

impl Default for MenuConfig {
    fn default() -> Self {
        Self {
            slot_count: SLOTS,
            can_open_another: false,
            can_close_game: false,
            can_quit: true,
            can_import_save: false,
            can_swap_disc_picker: false,
            show_touch_page: cfg!(any(
                target_os = "android",
                target_os = "ios",
                target_family = "wasm"
            )),
            show_saves_page: true,
            show_controls_page: true,
            show_states_page: true,
        }
    }
}

/// Actions emitted by [`MiniMenu`] for external hosts (such as `wasmemu-ui.wasm`) that cannot
/// execute file pickers, downloads, or external browser operations synchronously inside `Control`.
#[derive(Clone, Debug, PartialEq)]
pub enum HostAction {
    /// User chose "Open another game".
    OpenAnother,
    /// User confirmed "Close game".
    CloseGame,
    /// User clicked "Import Save".
    ImportSave,
    /// User clicked "Export Save".
    ExportSave,
    /// User clicked "Swap Disc" when host handles file picking.
    SwapDiscPicker,
    /// User clicked "Screenshot".
    Screenshot,
    /// User rebound a keyboard key for `control` index to `key_name` (web host).
    RebindKey {
        /// Control index in `session.controls()`.
        control: usize,
        /// Key code string (e.g. `"KeyZ"` or `"ArrowUp"`).
        key: String,
    },
    /// User rebound a gamepad source for `control` index to `pad_name` (web host).
    RebindPad {
        /// Control index in `session.controls()`.
        control: usize,
        /// Canonical pad input name.
        pad: String,
    },
    /// User reset all controls to defaults (web host).
    ResetControls,
    /// User changed touch overlay mode (`"auto"`, `"on"`, `"off"`).
    TouchModeChanged(TouchMenuMode),
    /// User changed the live [`TouchLayout`] (style, opacity, scale, pad selection, reset).
    TouchLayoutChanged,
    /// User changed the UI language.
    LocaleChanged(Locale),
}

/// Top-level pages in the mini-frontend pause menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// Quick actions: Resume, Restart Now (if pending), Screenshot, Reset, Quit/Close.
    Main,
    /// Visual 2x5 / 2x3 savestate slot grid with Save/Load toggle and Delete.
    SaveStates,
    /// Battery / SRAM save status, Export, and Import.
    GameSaves,
    /// Multi-disc switcher.
    Discs,
    /// Keyboard and gamepad remapping + core control hints.
    Controls,
    /// On-screen touch controls: Auto/On/Off, Overlay/Bezel, controller layout, opacity, scale.
    Touch,
    /// Categorized core and app settings.
    Settings(SettingCategory),
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Main => t("game_menu.paused"),
            Self::SaveStates => t("game_menu.save_states"),
            Self::GameSaves => t("game_menu.game_saves"),
            Self::Discs => t("game_menu.swap_disc"),
            Self::Controls => t("game_menu.controls"),
            Self::Touch => t("settings.touch.controls"),
            Self::Settings(cat) => cat.label(),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Main => ui::PLAY,
            Self::SaveStates => ui::GRID,
            Self::GameSaves => ui::DATABASE,
            Self::Discs => ui::DISC,
            Self::Controls => ui::CONTROLLER,
            Self::Touch => ui::SLIDERS,
            Self::Settings(SettingCategory::Video) => ui::MONITOR,
            Self::Settings(SettingCategory::Audio) => ui::SPEAKER,
            Self::Settings(SettingCategory::System) => ui::CPU,
            Self::Settings(SettingCategory::Enhancements) => ui::SPARKLE,
            Self::Settings(SettingCategory::Input) => ui::GEAR,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    SoftReset,
    HardReset,
    DeleteSlot(usize),
    ResetControls,
    CloseGame,
    Quit,
}

impl Ask {
    fn question(self) -> String {
        match self {
            Self::SoftReset => t("game_menu.ask_soft_reset").into(),
            Self::HardReset => t("game_menu.ask_power_cycle").into(),
            Self::DeleteSlot(slot) => {
                tf("game_menu.ask_delete_slot", &[("slot", &(slot + 1).to_string())])
            }
            Self::ResetControls => t("game_menu.ask_restore_controls").into(),
            Self::CloseGame => t("game_menu.ask_quit").into(),
            Self::Quit => t("game_menu.ask_quit").into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureTarget {
    Pad(usize),
    Key(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowAction {
    Resume,
    ApplyRestart,
    OpenPage(Page),
    Screenshot,
    SoftReset,
    HardReset,
    OpenAnother,
    CloseGame,
    Quit,
    ExportSave,
    ImportSave,
    SwapDiscPicker,
    InsertDisc(usize),
    Setting(usize),
    Language,
    RebindControl(usize, bool), // (index, is_key)
    ResetControls,
    TouchVisMode,
    TouchStyle,
    TouchPadChoice,
    TouchOpacity,
    TouchScale,
    TouchReset,
    None,
}

struct RowItem {
    label: String,
    value: String,
    detail: String,
    icon: Option<&'static str>,
    action: RowAction,
    slider: Option<(f32, i32, i32, i32)>, // (norm 0..1, first, last, step)
    danger: bool,
    accent: bool,
}

impl RowItem {
    fn new(label: impl Into<String>, action: RowAction) -> Self {
        Self {
            label: label.into(),
            value: String::new(),
            detail: String::new(),
            icon: None,
            action,
            slider: None,
            danger: false,
            accent: false,
        }
    }

    fn value(mut self, v: impl Into<String>) -> Self {
        self.value = v.into();
        self
    }

    fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = d.into();
        self
    }

    fn icon(mut self, glyph: &'static str) -> Self {
        self.icon = Some(glyph);
        self
    }
}

#[derive(Clone, Copy, Debug)]
enum Hit {
    Rail(Page),
    Row(usize),
    RowLeft(usize),
    RowRight(usize),
    Slider(usize, Rect),
    Slot(usize),
    SlotDelete(usize),
    SlotMode(bool), // true = Save, false = Load
    AskChoice(bool),
    Back,
    Close,
    Panel,
    Backdrop,
}

struct Palette {
    scrim: Rgba,
    panel: Rgba,
    rail: Rgba,
    raised: Rgba,
    hover: Rgba,
    border: Rgba,
    accent: Rgba,
    on_accent: Rgba,
    text: Rgba,
    dim: Rgba,
    danger: Rgba,
    warn: Rgba,
}

impl Palette {
    fn for_mode(dark: bool, see_through: bool) -> Self {
        let scrim_a = if see_through { 96 } else { 188 };
        let panel_a = if see_through { 222 } else { 255 };
        let card_a = if see_through { 238 } else { 255 };
        if dark {
            Self {
                scrim: Rgba(6, 9, 14, scrim_a),
                panel: Rgba(15, 21, 31, panel_a),
                rail: Rgba(11, 16, 24, panel_a),
                raised: Rgba(25, 35, 50, card_a),
                hover: Rgba(34, 48, 68, card_a),
                border: Rgba(88, 118, 156, 92),
                accent: Rgba::hex(0x38bdf8),
                on_accent: Rgba::hex(0x07131d),
                text: Rgba::hex(0xf1f5f9),
                dim: Rgba::hex(0x94a3b8),
                danger: Rgba::hex(0xf87171),
                warn: Rgba::hex(0xfbbf24),
            }
        } else {
            Self {
                scrim: Rgba(15, 23, 42, if see_through { 72 } else { 140 }),
                panel: Rgba(244, 247, 251, panel_a),
                rail: Rgba(232, 238, 246, panel_a),
                raised: Rgba(255, 255, 255, card_a),
                hover: Rgba(226, 236, 248, card_a),
                border: Rgba(100, 116, 139, 90),
                accent: Rgba::hex(0x0284c7),
                on_accent: Rgba::hex(0xffffff),
                text: Rgba::hex(0x0f172a),
                dim: Rgba::hex(0x475569),
                danger: Rgba::hex(0xdc2626),
                warn: Rgba::hex(0xd97706),
            }
        }
    }
}

/// **The mini-frontend pause menu**, implementing [`GameMenu`] over [`Control`].
pub struct MiniMenu {
    config: MenuConfig,
    page: Page,
    in_rail: bool,
    chosen: usize,
    scroll: f32,
    max_scroll: f32,
    overscroll: Overscroll,
    follow_chosen: bool,
    rail_scroll: f32,
    rail_max_scroll: f32,
    rail_rect: Rect,
    last_pointer: Option<(f32, f32)>,
    last_u: f32,
    slot_cols: usize,
    save_mode: bool,
    asking: Option<(Ask, bool)>,
    capturing: Option<CaptureTarget>,
    toast: String,
    pending_reset: Vec<String>,
    metrics: DisplayMetrics,
    input_source: InputSource,
    size: (u32, u32),
    hovered: Option<usize>,
    dragging_slider: Option<(usize, Rect)>,
    hits: Vec<(Rect, Hit)>,
    thumbs: HashMap<usize, Image>,
    thumbs_loaded: bool,
    touch_mode: TouchMenuMode,
    touch_layout: Option<TouchLayout>,
    controls_override: Option<Vec<(String, String, String)>>, // (name, pad, key)
    actions: Vec<HostAction>,
    text: Text,
    dirty: bool,
    locale_gen: u64,
}

impl Default for MiniMenu {
    fn default() -> Self {
        Self::new(MenuConfig::default())
    }
}

impl MiniMenu {
    /// Creates a new mini-frontend pause menu with the given [`MenuConfig`].
    #[must_use]
    pub fn new(config: MenuConfig) -> Self {
        i18n::init_system_locale();
        Self {
            config,
            page: Page::Main,
            in_rail: false,
            chosen: 0,
            scroll: 0.0,
            max_scroll: 0.0,
            overscroll: Overscroll::default(),
            follow_chosen: false,
            rail_scroll: 0.0,
            rail_max_scroll: 0.0,
            rail_rect: Rect::default(),
            last_pointer: None,
            last_u: 1.0,
            slot_cols: 3,
            save_mode: false,
            asking: None,
            capturing: None,
            toast: String::new(),
            pending_reset: Vec::new(),
            metrics: DisplayMetrics::default(),
            input_source: InputSource::MouseKeyboard,
            size: (960, 720),
            hovered: None,
            dragging_slider: None,
            hits: Vec::new(),
            thumbs: HashMap::new(),
            thumbs_loaded: false,
            touch_mode: TouchMenuMode::Auto,
            touch_layout: None,
            controls_override: None,
            actions: Vec::new(),
            text: Text::new(),
            dirty: true,
            locale_gen: i18n::generation(),
        }
    }

    /// Updates menu capabilities dynamically (e.g. web embedder feature toggles).
    pub fn set_config(&mut self, config: MenuConfig) {
        self.config = config;
        self.dirty = true;
    }

    /// Supplies or replaces a decoded savestate thumbnail for `slot` (used by web hosts).
    pub fn set_slot_thumbnail(&mut self, slot: usize, img: Option<Image>) {
        match img {
            Some(image) => {
                self.thumbs.insert(slot, image);
            }
            None => {
                self.thumbs.remove(&slot);
            }
        }
        self.dirty = true;
    }

    /// Clears cached thumbnails so they reload on next open.
    pub fn invalidate_thumbnails(&mut self) {
        self.thumbs.clear();
        self.thumbs_loaded = false;
        self.dirty = true;
    }

    /// Resets per-game transient UI state when opening or closing a game session.
    pub fn reset_session(&mut self) {
        self.page = Page::Main;
        self.in_rail = false;
        self.chosen = 0;
        self.scroll = 0.0;
        self.max_scroll = 0.0;
        self.overscroll.reset();
        self.follow_chosen = false;
        self.rail_scroll = 0.0;
        self.rail_max_scroll = 0.0;
        self.asking = None;
        self.capturing = None;
        self.toast.clear();
        self.pending_reset.clear();
        self.dragging_slider = None;
        self.controls_override = None;
        self.actions.clear();
        self.thumbs.clear();
        self.thumbs_loaded = false;
        self.dirty = true;
    }

    /// Sets the live touch visibility mode and layout displayed on the Touch Controls page.
    pub fn set_touch_state(&mut self, mode: TouchMenuMode, layout: TouchLayout) {
        self.touch_mode = mode;
        self.touch_layout = Some(layout);
        self.dirty = true;
    }

    /// Returns the currently edited [`TouchLayout`], if initialized.
    #[must_use]
    pub fn touch_layout(&self) -> Option<&TouchLayout> {
        self.touch_layout.as_ref()
    }

    /// Returns the active [`TouchMenuMode`].
    #[must_use]
    pub fn touch_mode(&self) -> TouchMenuMode {
        self.touch_mode
    }

    /// Provides custom `(control_name, pad_label, key_label)` rows for web hosts that manage
    /// browser keymaps outside native `Controls`.
    pub fn set_controls_override(&mut self, rows: Option<Vec<(String, String, String)>>) {
        self.controls_override = rows;
        self.dirty = true;
    }

    /// Shows a short player-facing status banner inside the menu.
    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = msg.into();
        self.dirty = true;
    }

    /// Drains queued [`HostAction`] items for external hosts (e.g. `wasmemu-ui.wasm`).
    pub fn take_actions(&mut self) -> Vec<HostAction> {
        std::mem::take(&mut self.actions)
    }

    /// Catches any active kinetic coast when a touch finger presses down, preserving velocity
    /// briefly for chained flicks.
    pub fn touch_down(&mut self) {
        self.overscroll.touch_down();
    }

    /// Applies an interactive touch scroll delta in physical pixels (`by > 0` scrolls down).
    pub fn touch_scroll(&mut self, by: f32) {
        if self.asking.is_some() || self.capturing.is_some() {
            return;
        }
        self.follow_chosen = false;
        self.overscroll.apply(&mut self.scroll, self.max_scroll, by, 72.0 * self.last_u);
        self.dirty = true;
    }

    /// Applies a discrete mouse-wheel scroll delta in pixels without activating touch overscroll
    /// or inertial mobile fling.
    pub fn wheel_scroll(&mut self, by: f32) {
        if self.asking.is_some() || self.capturing.is_some() || !by.is_finite() || by == 0.0 {
            return;
        }
        self.follow_chosen = false;
        self.overscroll.reset();
        if let Some(pt) = self.last_pointer
            && self.rail_max_scroll > 0.0
            && self.rail_rect.has(pt)
        {
            self.rail_scroll = (self.rail_scroll + by).clamp(0.0, self.rail_max_scroll);
        } else {
            self.scroll = (self.scroll + by).clamp(0.0, self.max_scroll);
        }
        self.dirty = true;
    }

    fn dark(&self) -> bool {
        self.metrics.dark_mode.unwrap_or(true)
    }

    fn dp(&self) -> f32 {
        self.metrics.scale.clamp(1.0, 4.5)
    }

    fn is_compact(&self) -> bool {
        let dp = self.dp();
        let logical_w = self.size.0 as f32 / dp;
        self.size.1 > self.size.0 || logical_w < 660.0
    }

    fn ui_unit(&self, w: u32, h: u32) -> f32 {
        let dp = self.dp();
        let wf = w as f32;
        let hf = h as f32;
        let logical_w = wf / dp;
        let logical_h = hf / dp;
        let [in_l, _, in_r, _] = self.metrics.insets;
        let safe_w = (wf - in_l - in_r).max(160.0);
        if hf > wf || logical_w < 660.0 || self.metrics.touch {
            (safe_w / 360.0).min(dp).max(0.92 * dp)
        } else {
            dp * (logical_h / 720.0).min(logical_w / 960.0).clamp(0.95, 1.35)
        }
    }

    fn active_categories(&self, game: &dyn Control) -> Vec<SettingCategory> {
        let settings = self.visible_settings(game);
        let mut cats = Vec::new();
        for cat in SettingCategory::ALL {
            if cat == SettingCategory::System || settings.iter().any(|s| categorize(s.id) == cat) {
                cats.push(cat);
            }
        }
        cats
    }

    fn visible_settings(&self, game: &dyn Control) -> Vec<SettingNow> {
        let has_app = game.has_app_settings();
        game.session()
            .settings()
            .into_iter()
            .filter(|s| has_app || s.owner == Owner::Core)
            .collect()
    }

    fn sidebar_pages(&self, game: &dyn Control) -> Vec<Page> {
        let mut pages = vec![Page::Main];
        if self.config.show_states_page {
            pages.push(Page::SaveStates);
        }
        if self.config.show_saves_page && game.save_data_len() > 0 {
            pages.push(Page::GameSaves);
        }
        if (game.session().changes_discs() && self.config.can_swap_disc_picker)
            || !game.session().discs().is_empty()
        {
            pages.push(Page::Discs);
        }
        if self.config.show_controls_page {
            pages.push(Page::Controls);
        }
        if self.config.show_touch_page || self.metrics.touch {
            pages.push(Page::Touch);
        }
        for cat in self.active_categories(game) {
            pages.push(Page::Settings(cat));
        }
        pages
    }

    fn ensure_touch_layout(&mut self, game: &dyn Control) {
        if self.touch_layout.is_some() {
            return;
        }
        let sys = canonical_system(game.session().emulator().name);
        #[cfg(not(target_family = "wasm"))]
        let layout = {
            let dir = game.session().paths().data;
            TouchLayout::read(&dir, game.session().emulator().name)
        };
        #[cfg(target_family = "wasm")]
        let layout = TouchLayout::default_for(sys);
        let _ = sys;
        self.touch_layout = Some(layout);
    }

    fn load_disk_thumbnails(&mut self, game: &dyn Control) {
        if self.thumbs_loaded {
            return;
        }
        self.thumbs_loaded = true;
        #[cfg(not(target_family = "wasm"))]
        {
            for slot in 0..self.config.slot_count.min(SLOTS) {
                if let Some(((w, h), rgba)) = game.session().slot_picture(slot)
                    && let Some(img) = Image::from_rgba(w, h, rgba)
                {
                    self.thumbs.insert(slot, img);
                }
            }
        }
        #[cfg(target_family = "wasm")]
        let _ = game;
    }

    fn rows_for(&self, page: Page, game: &dyn Control) -> Vec<RowItem> {
        let mut rows = Vec::new();
        match page {
            Page::Main => {
                if !self.pending_reset.is_empty() {
                    let mut r = RowItem::new(t("game_menu.restart_now"), RowAction::ApplyRestart)
                        .icon(ui::REFRESH)
                        .detail(tf(
                            "game_menu.pending_restart",
                            &[("list", &self.pending_reset.join(", "))],
                        ));
                    r.accent = true;
                    rows.push(r);
                }
                let mut resume = RowItem::new(t("game_menu.resume"), RowAction::Resume)
                    .icon(ui::PLAY)
                    .detail(t("game_menu.resume_desc"));
                resume.accent = true;
                rows.push(resume);
                if self.is_compact() {
                    for p in self.sidebar_pages(game) {
                        if p == Page::Main {
                            continue;
                        }
                        rows.push(RowItem::new(p.title(), RowAction::OpenPage(p)).icon(p.icon()));
                    }
                }
                rows.push(
                    RowItem::new(t("game_menu.screenshot"), RowAction::Screenshot)
                        .icon(ui::IMAGE)
                        .detail(t("game_menu.screenshot_desc")),
                );
                rows.push(
                    RowItem::new(t("game_menu.soft_reset"), RowAction::SoftReset)
                        .icon(ui::REFRESH)
                        .detail(t("game_menu.soft_reset_desc")),
                );
                rows.push(
                    RowItem::new(t("game_menu.power_cycle"), RowAction::HardReset)
                        .icon(ui::WARNING)
                        .detail(t("game_menu.power_cycle_desc")),
                );
                if self.config.can_open_another {
                    rows.push(
                        RowItem::new(t("common.open"), RowAction::OpenAnother)
                            .icon(ui::FOLDER_OPEN),
                    );
                }
                if self.config.can_close_game {
                    let mut close =
                        RowItem::new(t("common.close"), RowAction::CloseGame).icon(ui::CLOSE);
                    close.danger = true;
                    rows.push(close);
                }
                if self.config.can_quit {
                    let mut quit = RowItem::new(t("game_menu.quit_game"), RowAction::Quit)
                        .icon(ui::CLOSE)
                        .detail(t("game_menu.quit_desc"));
                    quit.danger = true;
                    rows.push(quit);
                }
            }
            Page::SaveStates => {}
            Page::GameSaves => {
                let save_bytes = game.save_data_len();
                let size_str = if save_bytes >= 1024 {
                    format!("{} KB", save_bytes / 1024)
                } else if save_bytes > 0 {
                    format!("{save_bytes} B")
                } else {
                    t("common.none").to_owned()
                };
                rows.push(
                    RowItem::new(t("game_menu.game_saves"), RowAction::None)
                        .value(size_str)
                        .detail(t("game_menu.game_saves_desc")),
                );
                if save_bytes > 0 {
                    rows.push(RowItem::new(t("game_menu.export_save"), RowAction::ExportSave));
                    if self.config.can_import_save {
                        rows.push(
                            RowItem::new(t("common.import"), RowAction::ImportSave)
                                .detail(t("game_menu.import_save_desc")),
                        );
                    }
                }
            }
            Page::Discs => {
                let discs = game.session().discs();
                if discs.is_empty() {
                    if self.config.can_swap_disc_picker {
                        rows.push(
                            RowItem::new(t("game_menu.swap_disc"), RowAction::SwapDiscPicker)
                                .detail(t("game_menu.change_disc_desc")),
                        );
                    }
                } else {
                    for (i, path) in discs.iter().enumerate() {
                        let name = path
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| format!("Disc {}", i + 1));
                        rows.push(RowItem::new(name, RowAction::InsertDisc(i)));
                    }
                    if self.config.can_swap_disc_picker {
                        rows.push(RowItem::new(
                            t("game_menu.swap_disc"),
                            RowAction::SwapDiscPicker,
                        ));
                    }
                }
            }
            Page::Controls => {
                let ctrls: Vec<(String, String, String)> = match &self.controls_override {
                    Some(list) => list.clone(),
                    None => game
                        .session()
                        .controls()
                        .into_iter()
                        .map(|c| (c.name, c.is[0].clone(), c.is[1].clone()))
                        .collect(),
                };
                for (i, (name, pad, key)) in ctrls.iter().enumerate() {
                    let capturing_key = self.capturing == Some(CaptureTarget::Key(i));
                    let capturing_pad = self.capturing == Some(CaptureTarget::Pad(i));
                    let bind_key = self.input_source != InputSource::Gamepad;
                    let val = if capturing_key {
                        t("settings.controllers.press_key").to_owned()
                    } else if capturing_pad {
                        t("settings.controllers.press_button").to_owned()
                    } else if !pad.is_empty() && !key.is_empty() {
                        format!("{pad}  /  {key}")
                    } else if !key.is_empty() {
                        key.clone()
                    } else if !pad.is_empty() {
                        pad.clone()
                    } else {
                        t("common.none").to_owned()
                    };
                    let mut row = RowItem::new(name.clone(), RowAction::RebindControl(i, bind_key))
                        .value(val);
                    if capturing_key || capturing_pad {
                        row.accent = true;
                    }
                    rows.push(row);
                }
                let mut reset =
                    RowItem::new(t("game_menu.restore_defaults"), RowAction::ResetControls);
                reset.danger = true;
                rows.push(reset);
                for (ctrl, does) in game.session().hints() {
                    rows.push(RowItem::new(ctrl, RowAction::None).detail(does));
                }
            }
            Page::Touch => {
                rows.push(
                    RowItem::new(t("settings.touch.controls"), RowAction::TouchVisMode)
                        .value(self.touch_mode.label()),
                );
                if let Some(layout) = &self.touch_layout {
                    let style_val = match layout.mode {
                        TouchMode::Overlay => t("settings.touch.overlay"),
                        TouchMode::Bezel => t("settings.touch.bezel"),
                    };
                    rows.push(
                        RowItem::new(t("core_setting.label.screen_layout"), RowAction::TouchStyle)
                            .value(style_val),
                    );
                    let sys_pads = touch_pads(&layout.system);
                    if !sys_pads.is_empty() {
                        rows.push(
                            RowItem::new(t("game_menu.controls"), RowAction::TouchPadChoice)
                                .value(layout.choice_label()),
                        );
                    }
                    let op_pct = (layout.opacity * 100.0).round().clamp(20.0, 100.0) as i32;
                    let op_label = t("settings.touch.opacity")
                        .replace("{pct}%", "")
                        .replace("{pct}", "")
                        .trim()
                        .to_owned();
                    let mut op =
                        RowItem::new(op_label, RowAction::TouchOpacity).value(format!("{op_pct}%"));
                    op.slider = Some(((op_pct - 20) as f32 / 80.0, 20, 100, 5));
                    rows.push(op);

                    let avg_scale = layout
                        .landscape
                        .first()
                        .or_else(|| layout.portrait.first())
                        .map_or(1.0, |e| e.scale)
                        .clamp(0.60, 1.40);
                    let sc_pct = (avg_scale * 100.0).round() as i32;
                    let mut sc = RowItem::new(t("settings.touch.size"), RowAction::TouchScale)
                        .value(format!("{sc_pct}%"));
                    sc.slider = Some(((sc_pct - 60) as f32 / 80.0, 60, 140, 5));
                    rows.push(sc);

                    let mut rst =
                        RowItem::new(t("game_menu.restore_defaults"), RowAction::TouchReset);
                    rst.danger = true;
                    rows.push(rst);
                }
            }
            Page::Settings(cat) => {
                for s in self.visible_settings(game) {
                    if categorize(s.id) != cat {
                        continue;
                    }
                    let mut label = localized_label(s.id, s.name).to_owned();
                    if s.at_reset {
                        label.push_str(" *");
                    }
                    let raw_val = s.values.show(s.value);
                    let shown_val = localized_value(&raw_val).into_owned();
                    let mut item = RowItem::new(label, RowAction::Setting(s.index))
                        .value(shown_val)
                        .detail(localized_description(s.id));
                    if let Values::Range(first, last, step, _) = s.values
                        && last > first
                    {
                        let norm =
                            ((s.value - first) as f32 / (last - first) as f32).clamp(0.0, 1.0);
                        item.slider = Some((norm, first, last, step.max(1)));
                    }
                    rows.push(item);
                }
                if cat == SettingCategory::System {
                    rows.push(
                        RowItem::new(t("settings.appearance.language"), RowAction::Language)
                            .value(i18n::current().native_name()),
                    );
                }
            }
        }
        rows
    }

    fn apply_setting(&mut self, game: &mut dyn Control, idx: usize, val: i32) {
        let info = game.session().settings().into_iter().find(|s| s.index == idx);
        game.set(idx, val);
        if let Some(s) = info
            && s.at_reset
        {
            let name = localized_label(s.id, s.name).to_owned();
            if !self.pending_reset.contains(&name) {
                self.pending_reset.push(name);
            }
        }
        self.dirty = true;
    }

    fn step_row(&mut self, game: &mut dyn Control, action: RowAction, delta: isize, wrap: bool) {
        match action {
            RowAction::Setting(idx) => {
                if let Some(s) = game.session().settings().into_iter().find(|s| s.index == idx) {
                    let next = s.values.step(s.value, delta > 0, wrap);
                    if next != s.value {
                        self.apply_setting(game, idx, next);
                    }
                }
            }
            RowAction::Language => {
                let all = Locale::ALL;
                let cur = all.iter().position(|&l| l == i18n::current()).unwrap_or(0);
                let next = all[(cur as isize + delta).rem_euclid(all.len() as isize) as usize];
                i18n::set_locale(next);
                self.actions.push(HostAction::LocaleChanged(next));
                self.dirty = true;
            }
            RowAction::TouchVisMode => {
                self.touch_mode = self.touch_mode.step(delta);
                if let Some(layout) = &mut self.touch_layout {
                    layout.enabled = self.touch_mode != TouchMenuMode::Off;
                    self.push_touch_live(game);
                }
                self.actions.push(HostAction::TouchModeChanged(self.touch_mode));
                self.dirty = true;
            }
            RowAction::TouchStyle => {
                if let Some(layout) = &mut self.touch_layout {
                    layout.mode = match layout.mode {
                        TouchMode::Overlay => TouchMode::Bezel,
                        TouchMode::Bezel => TouchMode::Overlay,
                    };
                    self.push_touch_live(game);
                    self.dirty = true;
                }
            }
            RowAction::TouchPadChoice => {
                if let Some(layout) = &mut self.touch_layout {
                    let all = touch_pads(&layout.system);
                    if !all.is_empty() {
                        if delta > 0 {
                            layout.choose_next();
                        } else {
                            let cur_idx = layout
                                .chosen()
                                .and_then(|c| all.iter().position(|p| p.id == c.id))
                                .map_or(0, |i| i + 1);
                            let total = all.len() + 1;
                            let prev = (cur_idx + total - 1) % total;
                            if prev == 0 {
                                layout.choose(None);
                            } else {
                                layout.choose(Some(all[prev - 1].id));
                            }
                        }
                        self.push_touch_live(game);
                        self.dirty = true;
                    }
                }
            }
            RowAction::TouchOpacity => {
                if let Some(layout) = &mut self.touch_layout {
                    let pct = ((layout.opacity * 100.0).round() as i32 + (delta as i32 * 5))
                        .clamp(20, 100);
                    layout.opacity = pct as f32 / 100.0;
                    self.push_touch_live(game);
                    self.dirty = true;
                }
            }
            RowAction::TouchScale => {
                if let Some(layout) = &mut self.touch_layout {
                    let cur = layout
                        .landscape
                        .first()
                        .or_else(|| layout.portrait.first())
                        .map_or(100, |e| (e.scale * 100.0).round() as i32);
                    let next = (cur + delta as i32 * 5).clamp(60, 140) as f32 / 100.0;
                    for el in &mut layout.portrait {
                        el.scale = next;
                    }
                    for el in &mut layout.landscape {
                        el.scale = next;
                    }
                    self.push_touch_live(game);
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    fn set_slider_value(&mut self, game: &mut dyn Control, row_idx: usize, norm: f32) {
        let rows = self.rows_for(self.page, game);
        let Some(row) = rows.get(row_idx) else { return };
        let Some((_, first, last, step)) = row.slider else { return };
        let steps = ((last - first) as f32 / step.max(1) as f32).max(1.0);
        let val = (first + (norm.clamp(0.0, 1.0) * steps).round() as i32 * step).clamp(first, last);
        match row.action {
            RowAction::Setting(idx) => self.apply_setting(game, idx, val),
            RowAction::TouchOpacity => {
                if let Some(layout) = &mut self.touch_layout {
                    layout.opacity = val as f32 / 100.0;
                    self.push_touch_live(game);
                    self.dirty = true;
                }
            }
            RowAction::TouchScale => {
                if let Some(layout) = &mut self.touch_layout {
                    let scale = val as f32 / 100.0;
                    for el in &mut layout.portrait {
                        el.scale = scale;
                    }
                    for el in &mut layout.landscape {
                        el.scale = scale;
                    }
                    self.push_touch_live(game);
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    fn push_touch_live(&mut self, game: &mut dyn Control) {
        if let Some(layout) = self.touch_layout.clone() {
            #[cfg(not(target_family = "wasm"))]
            {
                let dir = game.session().paths().data;
                let _ = layout.write(&dir);
            }
            game.set_touch_layout(Some(layout));
            self.actions.push(HostAction::TouchLayoutChanged);
        }
    }

    fn activate_row(&mut self, game: &mut dyn Control, action: RowAction) -> MenuFlow {
        match action {
            RowAction::Resume => return MenuFlow::Resume,
            RowAction::OpenPage(p) => {
                self.in_rail = false;
                self.open_page(p, game);
                return MenuFlow::Stay;
            }
            RowAction::ApplyRestart => match game.reset(true) {
                Ok(_) => {
                    self.pending_reset.clear();
                    self.toast.clear();
                    return MenuFlow::Resume;
                }
                Err(e) => self.toast = e,
            },
            RowAction::Screenshot => {
                self.actions.push(HostAction::Screenshot);
                if !game.does_itself(Itself::Screenshot) {
                    #[cfg(not(target_family = "wasm"))]
                    {
                        let ((w, h), rgba) = game.picture();
                        let path = game.screenshot_file();
                        match crate::files::write_png(&path, (w, h), &rgba) {
                            Ok(()) => self.toast = t("game_menu.toast.screenshot_saved").to_owned(),
                            Err(e) => self.toast = e,
                        }
                    }
                    #[cfg(target_family = "wasm")]
                    {
                        self.toast = t("game_menu.toast.screenshot_saved").to_owned();
                    }
                } else {
                    self.toast = t("game_menu.toast.screenshot_saved").to_owned();
                }
            }
            RowAction::SoftReset => self.asking = Some((Ask::SoftReset, false)),
            RowAction::HardReset => self.asking = Some((Ask::HardReset, false)),
            RowAction::OpenAnother => self.actions.push(HostAction::OpenAnother),
            RowAction::CloseGame => self.asking = Some((Ask::CloseGame, false)),
            RowAction::Quit => self.asking = Some((Ask::Quit, false)),
            RowAction::ExportSave => {
                self.actions.push(HostAction::ExportSave);
                let _ = game.does_itself(Itself::ExportSave);
                self.toast = t("game_menu.export_save").to_owned();
            }
            RowAction::ImportSave => self.actions.push(HostAction::ImportSave),
            RowAction::SwapDiscPicker => self.actions.push(HostAction::SwapDiscPicker),
            RowAction::InsertDisc(i) => {
                if let Some(path) = game.session().discs().get(i).cloned() {
                    match game.session_mut().insert_disc(&path) {
                        Ok(()) => {
                            self.toast.clear();
                            return MenuFlow::Resume;
                        }
                        Err(e) => self.toast = e,
                    }
                }
            }
            RowAction::Setting(_)
            | RowAction::Language
            | RowAction::TouchVisMode
            | RowAction::TouchStyle
            | RowAction::TouchPadChoice
            | RowAction::TouchOpacity
            | RowAction::TouchScale => {
                self.step_row(game, action, 1, true);
            }
            RowAction::RebindControl(idx, is_key) => {
                self.capturing =
                    Some(if is_key { CaptureTarget::Key(idx) } else { CaptureTarget::Pad(idx) });
                self.toast = if is_key {
                    t("settings.controllers.press_key").to_owned()
                } else {
                    t("settings.controllers.press_button").to_owned()
                };
            }
            RowAction::ResetControls => self.asking = Some((Ask::ResetControls, false)),
            RowAction::TouchReset => {
                let sys = canonical_system(game.session().emulator().name);
                let mut layout = TouchLayout::default_for(sys);
                layout.enabled = self.touch_mode != TouchMenuMode::Off;
                self.touch_layout = Some(layout);
                self.push_touch_live(game);
                self.toast = t("game_menu.restore_defaults").to_owned();
            }
            RowAction::None => {}
        }
        self.dirty = true;
        MenuFlow::Stay
    }

    fn activate_slot(
        &mut self,
        game: &mut dyn Control,
        slot: usize,
        force_save: Option<bool>,
    ) -> MenuFlow {
        let do_save = force_save.unwrap_or(self.save_mode);
        if do_save {
            match game.save_state(&Target::Slot(slot)) {
                Ok(()) => {
                    self.thumbs_loaded = false;
                    self.toast =
                        tf("game_menu.toast.saved_slot", &[("slot", &(slot + 1).to_string())]);
                    self.dirty = true;
                    return MenuFlow::Resume;
                }
                Err(e) => self.toast = e,
            }
        } else {
            match game.load_state(&Target::Slot(slot)) {
                Ok(_) => {
                    self.toast.clear();
                    self.dirty = true;
                    return MenuFlow::Resume;
                }
                Err(e) => self.toast = e,
            }
        }
        self.dirty = true;
        MenuFlow::Stay
    }

    fn confirm_ask(&mut self, game: &mut dyn Control, ask: Ask, yes: bool) -> MenuFlow {
        self.asking = None;
        self.dirty = true;
        if !yes {
            return MenuFlow::Stay;
        }
        match ask {
            Ask::SoftReset => match game.reset(false) {
                Ok(_) => {
                    self.pending_reset.clear();
                    return MenuFlow::Resume;
                }
                Err(e) => self.toast = e,
            },
            Ask::HardReset => match game.reset(true) {
                Ok(_) => {
                    self.pending_reset.clear();
                    return MenuFlow::Resume;
                }
                Err(e) => self.toast = e,
            },
            Ask::DeleteSlot(slot) => match game.delete_slot(slot) {
                Ok(()) => {
                    self.thumbs.remove(&slot);
                    self.toast =
                        tf("game_menu.toast.deleted_slot", &[("slot", &(slot + 1).to_string())]);
                }
                Err(e) => self.toast = e,
            },
            Ask::ResetControls => {
                game.default_controls();
                self.actions.push(HostAction::ResetControls);
                self.toast = t("game_menu.restore_defaults").to_owned();
            }
            Ask::CloseGame => {
                self.actions.push(HostAction::CloseGame);
                return MenuFlow::Resume;
            }
            Ask::Quit => {
                game.quit();
                return MenuFlow::Resume;
            }
        }
        MenuFlow::Stay
    }

    fn open_page(&mut self, page: Page, game: &dyn Control) {
        if self.page != page {
            self.page = page;
            self.chosen = 0;
            self.scroll = 0.0;
            self.max_scroll = 0.0;
            self.overscroll.reset();
            self.follow_chosen = false;
            self.capturing = None;
            if page == Page::Touch {
                self.ensure_touch_layout(game);
            }
            if page == Page::SaveStates {
                self.load_disk_thumbnails(game);
            }
            self.dirty = true;
        }
    }

    fn paint(&mut self, canvas: &mut Canvas<'_>, game: &dyn Control) {
        let (w, h) = canvas.size();
        self.size = (w, h);
        self.hits.clear();
        self.dirty = false;
        self.locale_gen = i18n::generation();

        let see_through = matches!(self.page, Page::Settings(SettingCategory::Video));
        let pal = Palette::for_mode(self.dark(), see_through);
        let compact = self.is_compact();
        let u = self.ui_unit(w, h);
        self.last_u = u;

        let wf = w as f32;
        let hf = h as f32;
        canvas.fill(Rect::new(0.0, 0.0, wf, hf), pal.scrim);

        let [in_l, in_t, in_r, in_b] = self.metrics.insets;
        let avail_w = (wf - in_l - in_r).max(160.0);
        let avail_h = (hf - in_t - in_b).max(160.0);
        let pad_x = (if compact { 6.0 } else { 20.0 } * u).min(avail_w * 0.04);
        let pad_y = (if compact { 6.0 } else { 18.0 } * u).min(avail_h * 0.04);
        let max_w = if compact {
            (avail_w - pad_x * 2.0).max(160.0)
        } else {
            (960.0 * u).min((avail_w - pad_x * 2.0).max(160.0))
        };
        let max_h = if compact {
            (avail_h - pad_y * 2.0).max(160.0)
        } else {
            (680.0 * u).min((avail_h - pad_y * 2.0).max(160.0))
        };
        let shell =
            Rect::new(in_l + (avail_w - max_w) * 0.5, in_t + (avail_h - max_h) * 0.5, max_w, max_h);
        self.hits.push((Rect::new(0.0, 0.0, wf, hf), Hit::Backdrop));
        self.hits.push((shell, Hit::Panel));

        let radius = 14.0 * u;
        canvas.rounded(shell, radius, pal.panel);
        canvas.outline(shell, radius, (1.5 * u).max(1.0), pal.border);

        let pages = self.sidebar_pages(game);
        let show_footer = !(compact && self.metrics.touch);
        let foot_h = if show_footer { 36.0 * u } else { 0.0 };
        let head_h = (if compact { 58.0 } else { 54.0 }) * u;

        // Header bar
        let head = Rect::new(shell.x, shell.y, shell.w, head_h);
        canvas.fill(Rect::new(head.x, head.y + head.h - 1.0, head.w, 1.0), pal.border);

        let close_sz = (if compact { 38.0 } else { 32.0 }) * u;
        let close_r = Rect::new(
            head.x + head.w - 12.0 * u - close_sz,
            head.y + (head.h - close_sz) * 0.5,
            close_sz,
            close_sz,
        );
        canvas.rounded(close_r, 9.0 * u, pal.raised);
        self.text.draw_centred(
            canvas,
            (close_r.x + close_r.w * 0.5, close_r.y + close_r.h * 0.5 + 5.5 * u),
            ui::CLOSE,
            15.0 * u,
            Face::Icons,
            pal.text,
        );
        self.hits.push((close_r, Hit::Close));

        let mut hx = head.x + 14.0 * u;
        if compact && self.page != Page::Main {
            let back_sz = 38.0 * u;
            let back_r = Rect::new(hx, head.y + (head.h - back_sz) * 0.5, back_sz, back_sz);
            canvas.rounded(back_r, 9.0 * u, pal.raised);
            self.text.draw_centred(
                canvas,
                (back_r.x + back_r.w * 0.5, back_r.y + back_r.h * 0.5 + 5.5 * u),
                ui::ARROW_LEFT,
                16.0 * u,
                Face::Icons,
                pal.text,
            );
            self.hits.push((back_r, Hit::Back));
            hx += back_sz + 10.0 * u;

            let title_max = (close_r.x - hx - 10.0 * u).max(40.0);
            let title_fit = self.text.fit(self.page.title(), 17.0 * u, Face::Bold, title_max);
            self.text.draw(
                canvas,
                (hx, head.y + head.h * 0.5 + 6.0 * u),
                &title_fit,
                17.0 * u,
                Face::Bold,
                pal.text,
            );
        } else {
            let emu_name = game.session().emulator().name.to_ascii_uppercase();
            let badge_w = self.text.width(&emu_name, 11.5 * u, Face::Mono) + 16.0 * u;
            let badge = Rect::new(hx, head.y + (head.h - 24.0 * u) * 0.5, badge_w, 24.0 * u);
            canvas.rounded(badge, 6.0 * u, pal.accent.alpha(42));
            self.text.draw_centred(
                canvas,
                (badge.x + badge.w * 0.5, badge.y + badge.h * 0.5 + 4.0 * u),
                &emu_name,
                11.5 * u,
                Face::Mono,
                pal.accent,
            );
            hx += badge.w + 10.0 * u;

            let title_max = (close_r.x - hx - 10.0 * u).max(40.0);
            let title = game.session().title();
            let title_fit = self.text.fit(
                if title.is_empty() { self.page.title() } else { title },
                17.0 * u,
                Face::Bold,
                title_max,
            );
            self.text.draw(
                canvas,
                (hx, head.y + head.h * 0.5 + 6.0 * u),
                &title_fit,
                17.0 * u,
                Face::Bold,
                pal.text,
            );
        }

        // Layout: single-column drill-down on portrait/compact (no overflowing tabs),
        // scrollable left sidebar rail on desktop/landscape.
        let body_top = head.y + head.h;
        let body_h = (shell.h - head.h - foot_h).max(60.0);
        let detail = if compact {
            self.rail_rect = Rect::default();
            self.rail_max_scroll = 0.0;
            Rect::new(shell.x, body_top, shell.w, body_h)
        } else {
            let rail_w = (212.0 * u).min(shell.w * 0.30);
            let rail = Rect::new(shell.x, body_top, rail_w, body_h);
            self.rail_rect = rail;
            canvas.fill(rail, pal.rail);
            canvas.fill(Rect::new(rail.x + rail.w - 1.0, rail.y, 1.0, rail.h), pal.border);

            let item_h = 38.0 * u;
            let item_gap = 4.0 * u;
            let total_rail_h = 20.0 * u
                + pages.len() as f32 * item_h
                + pages.len().saturating_sub(1) as f32 * item_gap;
            self.rail_max_scroll = (total_rail_h - rail.h).max(0.0);
            if self.in_rail
                && let Some(active_idx) = pages.iter().position(|&p| p == self.page)
            {
                let top = 10.0 * u + active_idx as f32 * (item_h + item_gap);
                let bot = top + item_h;
                if top < self.rail_scroll {
                    self.rail_scroll = top;
                } else if bot > self.rail_scroll + rail.h {
                    self.rail_scroll = bot - rail.h;
                }
            }
            self.rail_scroll = self.rail_scroll.clamp(0.0, self.rail_max_scroll);

            canvas.clip(rail);
            let mut ry = rail.y + 10.0 * u - self.rail_scroll;
            for &p in &pages {
                let r = Rect::new(rail.x + 10.0 * u, ry, rail.w - 20.0 * u, item_h);
                ry += item_h + item_gap;
                if r.y + r.h < rail.y || r.y > rail.y + rail.h {
                    continue;
                }
                let active = p == self.page;
                let focused = active && self.in_rail;
                if active {
                    canvas.rounded(r, 8.0 * u, if focused { pal.accent } else { pal.raised });
                    if !focused {
                        canvas.fill(
                            Rect::new(r.x, r.y + 6.0 * u, 3.0 * u, r.h - 12.0 * u),
                            pal.accent,
                        );
                    }
                }
                let fg = if focused {
                    pal.on_accent
                } else if active {
                    pal.text
                } else {
                    pal.dim
                };
                self.text.draw(
                    canvas,
                    (r.x + 12.0 * u, r.y + r.h * 0.5 + 5.5 * u),
                    p.icon(),
                    15.5 * u,
                    Face::Icons,
                    if active && !focused { pal.accent } else { fg },
                );
                let lbl = self.text.fit(p.title(), 14.0 * u, Face::Bold, r.w - 42.0 * u);
                self.text.draw(
                    canvas,
                    (r.x + 34.0 * u, r.y + r.h * 0.5 + 5.0 * u),
                    &lbl,
                    14.0 * u,
                    Face::Bold,
                    fg,
                );
                if let Some(hit_r) = intersect_rect(r, rail) {
                    self.hits.push((hit_r, Hit::Rail(p)));
                }
            }
            canvas.unclip();
            Rect::new(rail.x + rail.w, body_top, shell.w - rail.w, body_h)
        };

        // Detail pane header & optional stopped / toast banner
        let pad = (if compact { 12.0 } else { 16.0 }) * u;
        let mut content_top = detail.y + pad;
        if let Some(why) = game.session().stopped() {
            let b = Rect::new(detail.x + pad, content_top, detail.w - pad * 2.0, 32.0 * u);
            canvas.rounded(b, 8.0 * u, pal.danger.alpha(42));
            let msg = self.text.fit(why, 13.0 * u, Face::Bold, b.w - 16.0 * u);
            self.text.draw(
                canvas,
                (b.x + 10.0 * u, b.y + b.h * 0.5 + 4.5 * u),
                &msg,
                13.0 * u,
                Face::Bold,
                pal.danger,
            );
            content_top += b.h + 8.0 * u;
        } else if !self.toast.is_empty() {
            let b = Rect::new(detail.x + pad, content_top, detail.w - pad * 2.0, 30.0 * u);
            canvas.rounded(b, 8.0 * u, pal.accent.alpha(34));
            let msg = self.text.fit(&self.toast, 13.0 * u, Face::Bold, b.w - 16.0 * u);
            self.text.draw(
                canvas,
                (b.x + 10.0 * u, b.y + b.h * 0.5 + 4.5 * u),
                &msg,
                13.0 * u,
                Face::Bold,
                pal.accent,
            );
            content_top += b.h + 8.0 * u;
        }

        let content = Rect::new(
            detail.x + pad,
            content_top,
            (detail.w - pad * 2.0).max(40.0),
            (detail.y + detail.h - content_top - pad * 0.6).max(40.0),
        );

        if self.page == Page::SaveStates {
            self.draw_save_states(canvas, content, &pal, u, game);
        } else {
            self.draw_rows(canvas, content, &pal, u, game);
        }

        // Bottom prompt bar (desktop/gamepad)
        if show_footer {
            let foot = Rect::new(shell.x, shell.y + shell.h - foot_h, shell.w, foot_h);
            canvas.fill(Rect::new(foot.x, foot.y, foot.w, 1.0), pal.border);
            let hint_text = match self.capturing {
                Some(CaptureTarget::Key(_)) => t("settings.controllers.press_key").to_owned(),
                Some(CaptureTarget::Pad(_)) => t("settings.controllers.press_button").to_owned(),
                None if self.input_source == InputSource::Gamepad => format!(
                    "{} {}   {} {}   {} {}",
                    prompt::A,
                    t("common.select"),
                    prompt::B,
                    t("common.back"),
                    prompt::START,
                    t("game_menu.resume"),
                ),
                None => format!(
                    "Enter / Click: {}   Esc: {}   F1: {}",
                    t("common.select"),
                    t("common.back"),
                    t("game_menu.resume"),
                ),
            };
            let face = if self.input_source == InputSource::Gamepad && self.capturing.is_none() {
                Face::Prompts
            } else {
                Face::Regular
            };
            let hint_fit = self.text.fit(&hint_text, 12.5 * u, face, foot.w - 32.0 * u);
            self.text.draw(
                canvas,
                (foot.x + 16.0 * u, foot.y + foot.h * 0.5 + 4.5 * u),
                &hint_fit,
                12.5 * u,
                face,
                pal.dim,
            );
        }

        // Confirmation dialog overlay
        if let Some((ask, yes_focused)) = self.asking {
            self.draw_confirm(canvas, shell, &pal, u, ask, yes_focused);
        }
    }

    fn draw_save_states(
        &mut self,
        canvas: &mut Canvas<'_>,
        area: Rect,
        pal: &Palette,
        u: f32,
        game: &dyn Control,
    ) {
        let bar_h = 38.0 * u;
        let btn_w = (120.0 * u).min((area.w - 8.0 * u) * 0.5);
        let load_r = Rect::new(area.x, area.y, btn_w, bar_h);
        let save_r = Rect::new(area.x + btn_w + 8.0 * u, area.y, btn_w, bar_h);

        canvas.rounded(load_r, 8.0 * u, if !self.save_mode { pal.accent } else { pal.raised });
        self.text.draw_centred(
            canvas,
            (load_r.x + load_r.w * 0.5, load_r.y + load_r.h * 0.5 + 5.0 * u),
            t("game_menu.load"),
            13.5 * u,
            Face::Bold,
            if !self.save_mode { pal.on_accent } else { pal.text },
        );
        self.hits.push((load_r, Hit::SlotMode(false)));

        canvas.rounded(save_r, 8.0 * u, if self.save_mode { pal.accent } else { pal.raised });
        self.text.draw_centred(
            canvas,
            (save_r.x + save_r.w * 0.5, save_r.y + save_r.h * 0.5 + 5.0 * u),
            t("game_menu.save"),
            13.5 * u,
            Face::Bold,
            if self.save_mode { pal.on_accent } else { pal.text },
        );
        self.hits.push((save_r, Hit::SlotMode(true)));

        let slots = game.session().slots();
        let count = self.config.slot_count.clamp(1, SLOTS);
        let cols: usize = if area.w >= 540.0 * u {
            if count <= 6 { 3 } else { 5 }
        } else if area.w >= 380.0 * u {
            3
        } else {
            2
        };
        self.slot_cols = cols;
        let rows = count.div_ceil(cols).max(1);
        let gap = 10.0 * u;
        let grid_y = area.y + bar_h + 12.0 * u;
        let grid_h = (area.h - bar_h - 12.0 * u).max(80.0);
        let grid_rect = Rect::new(area.x, grid_y, area.w, grid_h);
        let card_w = ((area.w - gap * (cols - 1) as f32) / cols as f32).max(64.0);
        let card_h = if self.is_compact() {
            (card_w * 0.78).clamp(108.0 * u, 165.0 * u)
        } else {
            ((grid_h - gap * (rows - 1) as f32) / rows as f32).clamp(92.0 * u, 165.0 * u)
        };
        let total_h = rows as f32 * card_h + rows.saturating_sub(1) as f32 * gap;
        self.max_scroll = (total_h - grid_h).max(0.0);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);

        if self.follow_chosen && !self.in_rail {
            self.follow_chosen = false;
            let row_idx = self.chosen / cols;
            let top = row_idx as f32 * (card_h + gap);
            let bot = top + card_h;
            if top < self.scroll {
                self.scroll = top;
            } else if bot > self.scroll + grid_h {
                self.scroll = (bot - grid_h).min(self.max_scroll);
            }
        }

        let visual_scroll = self.scroll + self.overscroll.offset;
        canvas.clip(grid_rect);
        for slot in 0..count {
            let col = slot % cols;
            let row = slot / cols;
            let card = Rect::new(
                area.x + col as f32 * (card_w + gap),
                grid_y + row as f32 * (card_h + gap) - visual_scroll,
                card_w,
                card_h,
            );
            if card.y + card.h < grid_rect.y || card.y > grid_rect.y + grid_rect.h {
                continue;
            }
            let focused = !self.in_rail && self.chosen == slot;
            canvas.rounded(card, 10.0 * u, if focused { pal.hover } else { pal.raised });
            canvas.outline(
                card,
                10.0 * u,
                if focused { 2.0 * u } else { 1.0 },
                if focused { pal.accent } else { pal.border },
            );

            let info = slots.get(slot);
            let used = info.is_some_and(|s| s.saved.is_some());
            let thumb_r = Rect::new(
                card.x + 6.0 * u,
                card.y + 6.0 * u,
                card.w - 12.0 * u,
                (card.h - 36.0 * u).max(28.0),
            );
            canvas.rounded(thumb_r, 6.0 * u, Rgba(8, 12, 18, 220));
            if let Some(img) = self.thumbs.get(&slot) {
                canvas.image(thumb_r, img, 6.0 * u);
            } else {
                let txt =
                    if used { format!("#{}", slot + 1) } else { t("common.empty").to_owned() };
                self.text.draw_centred(
                    canvas,
                    (thumb_r.x + thumb_r.w * 0.5, thumb_r.y + thumb_r.h * 0.5 + 4.5 * u),
                    &txt,
                    12.5 * u,
                    Face::Mono,
                    pal.dim,
                );
            }

            let lbl = tf("game_menu.slot_n", &[("n", &(slot + 1).to_string())]);
            let when = info
                .and_then(|s| s.saved)
                .map(format_ago)
                .unwrap_or_else(|| t("common.empty").to_owned());
            let foot_y = card.y + card.h - 10.0 * u;
            self.text.draw(
                canvas,
                (card.x + 8.0 * u, foot_y),
                &lbl,
                12.0 * u,
                Face::Bold,
                pal.text,
            );
            let del_reserve = if used { 26.0 * u } else { 0.0 };
            let when_fit = self.text.fit(
                &when,
                11.0 * u,
                Face::Regular,
                (card.w - 64.0 * u - del_reserve).max(24.0),
            );
            let ww = self.text.width(&when_fit, 11.0 * u, Face::Regular);
            self.text.draw(
                canvas,
                (card.x + card.w - 8.0 * u - del_reserve - ww, foot_y),
                &when_fit,
                11.0 * u,
                Face::Regular,
                pal.dim,
            );

            if let Some(hit_card) = intersect_rect(card, grid_rect) {
                self.hits.push((hit_card, Hit::Slot(slot)));
            }
            if used {
                let del = Rect::new(
                    card.x + card.w - 28.0 * u,
                    card.y + card.h - 26.0 * u,
                    22.0 * u,
                    22.0 * u,
                );
                self.text.draw_centred(
                    canvas,
                    (del.x + del.w * 0.5, del.y + del.h * 0.5 + 4.0 * u),
                    ui::TRASH,
                    13.0 * u,
                    Face::Icons,
                    pal.danger,
                );
                if let Some(hit_del) = intersect_rect(del, grid_rect) {
                    self.hits.push((hit_del, Hit::SlotDelete(slot)));
                }
            }
        }
        canvas.unclip();
        draw_scrollbar(canvas, grid_rect, self.scroll, self.max_scroll, total_h, u, pal);
    }

    fn draw_rows(
        &mut self,
        canvas: &mut Canvas<'_>,
        area: Rect,
        pal: &Palette,
        u: f32,
        game: &dyn Control,
    ) {
        let rows = self.rows_for(self.page, game);
        if rows.is_empty() {
            self.max_scroll = 0.0;
            self.text.draw_centred(
                canvas,
                (area.x + area.w * 0.5, area.y + area.h * 0.45),
                t("common.none"),
                14.5 * u,
                Face::Regular,
                pal.dim,
            );
            return;
        }
        if self.chosen >= rows.len() {
            self.chosen = rows.len() - 1;
        }

        let compact = self.is_compact();
        let gap = (if compact { 8.0 } else { 7.0 }) * u;
        let single_h = (if compact { 50.0 } else { 46.0 }) * u;
        let detail_h = (if compact { 64.0 } else { 60.0 }) * u;
        let heights: Vec<f32> =
            rows.iter().map(|r| if r.detail.is_empty() { single_h } else { detail_h }).collect();
        let total_h: f32 = heights.iter().sum::<f32>() + gap * rows.len().saturating_sub(1) as f32;
        let max_scroll = (total_h - area.h).max(0.0);
        self.max_scroll = max_scroll;
        self.scroll = self.scroll.clamp(0.0, max_scroll);

        // Only auto-scroll `chosen` into view when keyboard/gamepad moved selection, never during
        // touch or mouse-wheel scrolling.
        if self.follow_chosen && !self.in_rail {
            self.follow_chosen = false;
            let mut chosen_top = 0.0f32;
            for h in heights.iter().take(self.chosen) {
                chosen_top += h + gap;
            }
            let chosen_bot = chosen_top + heights[self.chosen];
            if chosen_top < self.scroll {
                self.scroll = chosen_top;
            } else if chosen_bot > self.scroll + area.h {
                self.scroll = (chosen_bot - area.h).min(max_scroll);
            }
        }

        let visual_scroll = self.scroll + self.overscroll.offset;
        let bar_pad = if max_scroll > 1.0 { 8.0 * u } else { 0.0 };
        canvas.clip(area);
        let mut y = area.y - visual_scroll;
        for (i, row) in rows.iter().enumerate() {
            let rh = heights[i];
            let r = Rect::new(area.x, y, (area.w - bar_pad).max(40.0), rh);
            y += rh + gap;
            if r.y + r.h < area.y || r.y > area.y + area.h {
                continue;
            }

            let focused = !self.in_rail && self.chosen == i && !self.metrics.touch;
            let hovered = self.hovered == Some(i);
            let bg = if row.accent && (focused || (self.metrics.touch && i == 0)) {
                pal.accent
            } else if focused || hovered {
                pal.hover
            } else {
                pal.raised
            };
            canvas.rounded(r, 10.0 * u, bg);
            if focused {
                canvas.outline(r, 10.0 * u, (2.0 * u).max(1.0), pal.accent);
            } else {
                canvas.outline(r, 10.0 * u, 1.0, pal.border);
            }

            let on_accent = row.accent && (focused || (self.metrics.touch && i == 0));
            let fg = if on_accent {
                pal.on_accent
            } else if row.danger {
                pal.danger
            } else {
                pal.text
            };
            let sub_fg = if on_accent { pal.on_accent.alpha(210) } else { pal.dim };

            let is_nav = matches!(row.action, RowAction::OpenPage(_));
            let val_zone_w = if row.slider.is_some() {
                (176.0 * u).min(r.w * 0.44)
            } else if !row.value.is_empty() {
                (186.0 * u).min(r.w * 0.46)
            } else if is_nav {
                26.0 * u
            } else {
                0.0
            };
            let mut text_x = r.x + 14.0 * u;
            if let Some(glyph) = row.icon {
                let icon_col = if on_accent {
                    pal.on_accent
                } else if row.danger {
                    pal.danger
                } else {
                    pal.accent
                };
                self.text.draw(
                    canvas,
                    (text_x, r.y + r.h * 0.5 + 5.5 * u),
                    glyph,
                    16.5 * u,
                    Face::Icons,
                    icon_col,
                );
                text_x += 26.0 * u;
            }
            let lbl_max = (r.x + r.w - 14.0 * u - val_zone_w - text_x).max(60.0);
            let lbl = self.text.fit(&row.label, 14.5 * u, Face::Bold, lbl_max);
            let lbl_y =
                if row.detail.is_empty() { r.y + r.h * 0.5 + 5.0 * u } else { r.y + 23.0 * u };
            self.text.draw(canvas, (text_x, lbl_y), &lbl, 14.5 * u, Face::Bold, fg);

            if !row.detail.is_empty() {
                let det = self.text.fit(&row.detail, 12.0 * u, Face::Regular, lbl_max);
                self.text.draw(
                    canvas,
                    (text_x, r.y + 44.0 * u),
                    &det,
                    12.0 * u,
                    Face::Regular,
                    sub_fg,
                );
            }

            if let Some(hit_r) = intersect_rect(r, area) {
                self.hits.push((hit_r, Hit::Row(i)));
            }

            if is_nav {
                self.text.draw_centred(
                    canvas,
                    (r.x + r.w - 18.0 * u, r.y + r.h * 0.5 + 5.0 * u),
                    ui::CARET_RIGHT,
                    14.5 * u,
                    Face::Icons,
                    pal.dim,
                );
            } else if let Some((norm, _, _, _)) = row.slider {
                let val_w = self.text.width(&row.value, 13.0 * u, Face::Mono);
                let val_x = r.x + r.w - 14.0 * u - val_w;
                self.text.draw(
                    canvas,
                    (val_x, r.y + r.h * 0.5 + 4.5 * u),
                    &row.value,
                    13.0 * u,
                    Face::Mono,
                    pal.accent,
                );

                let track_w = (val_zone_w - val_w - 24.0 * u).max(56.0 * u);
                let track = Rect::new(
                    val_x - 12.0 * u - track_w,
                    r.y + r.h * 0.5 - 3.5 * u,
                    track_w,
                    7.0 * u,
                );
                canvas.rounded(track, 3.5 * u, pal.border);
                canvas.rounded(
                    Rect::new(track.x, track.y, (track.w * norm).max(7.0 * u), track.h),
                    3.5 * u,
                    pal.accent,
                );
                let knob_x = track.x + track.w * norm;
                canvas.rounded(
                    Rect::new(knob_x - 7.0 * u, track.y - 4.0 * u, 14.0 * u, 15.0 * u),
                    7.0 * u,
                    pal.text,
                );
                let slider_hit =
                    Rect::new(track.x - 10.0 * u, r.y + 4.0 * u, track.w + 20.0 * u, r.h - 8.0 * u);
                if let Some(hit_s) = intersect_rect(slider_hit, area) {
                    self.hits.push((hit_s, Hit::Slider(i, track)));
                }
            } else if !row.value.is_empty() {
                let steppable = matches!(
                    row.action,
                    RowAction::Setting(_)
                        | RowAction::Language
                        | RowAction::TouchVisMode
                        | RowAction::TouchStyle
                        | RowAction::TouchPadChoice
                );
                let arrow_w = if steppable { 26.0 * u } else { 0.0 };
                let val_max = (val_zone_w - arrow_w * 2.0 - 8.0 * u).max(32.0);
                let val_fit = self.text.fit(&row.value, 13.5 * u, Face::Mono, val_max);
                let vw = self.text.width(&val_fit, 13.5 * u, Face::Mono);
                let right_edge = r.x + r.w - 12.0 * u;
                if steppable {
                    let rr = Rect::new(right_edge - arrow_w, r.y + 4.0 * u, arrow_w, r.h - 8.0 * u);
                    let lr = Rect::new(
                        rr.x - vw - 10.0 * u - arrow_w,
                        r.y + 4.0 * u,
                        arrow_w,
                        r.h - 8.0 * u,
                    );
                    self.text.draw_centred(
                        canvas,
                        (lr.x + lr.w * 0.5, lr.y + lr.h * 0.5 + 4.5 * u),
                        ui::CARET_LEFT,
                        13.5 * u,
                        Face::Icons,
                        pal.dim,
                    );
                    self.text.draw_centred(
                        canvas,
                        (rr.x + rr.w * 0.5, rr.y + rr.h * 0.5 + 4.5 * u),
                        ui::CARET_RIGHT,
                        13.5 * u,
                        Face::Icons,
                        pal.dim,
                    );
                    self.text.draw(
                        canvas,
                        (lr.x + lr.w + 5.0 * u, r.y + r.h * 0.5 + 4.5 * u),
                        &val_fit,
                        13.5 * u,
                        Face::Mono,
                        pal.accent,
                    );
                    if let Some(hit_l) = intersect_rect(lr, area) {
                        self.hits.push((hit_l, Hit::RowLeft(i)));
                    }
                    if let Some(hit_r) = intersect_rect(rr, area) {
                        self.hits.push((hit_r, Hit::RowRight(i)));
                    }
                } else {
                    self.text.draw(
                        canvas,
                        (right_edge - vw, r.y + r.h * 0.5 + 4.5 * u),
                        &val_fit,
                        13.5 * u,
                        Face::Mono,
                        if row.accent { pal.warn } else { pal.accent },
                    );
                }
            }
        }
        canvas.unclip();
        draw_scrollbar(canvas, area, self.scroll, max_scroll, total_h, u, pal);
    }

    fn draw_confirm(
        &mut self,
        canvas: &mut Canvas<'_>,
        shell: Rect,
        pal: &Palette,
        u: f32,
        ask: Ask,
        yes_focused: bool,
    ) {
        canvas.fill(shell, Rgba(0, 0, 0, 148));
        let dw = (380.0 * u).min(shell.w - 32.0 * u);
        let dh = 152.0 * u;
        let box_r =
            Rect::new(shell.x + (shell.w - dw) * 0.5, shell.y + (shell.h - dh) * 0.5, dw, dh);
        canvas.rounded(box_r, 12.0 * u, pal.panel);
        canvas.outline(box_r, 12.0 * u, 2.0 * u, pal.accent);

        let q = ask.question();
        let q_fit = self.text.fit(&q, 15.0 * u, Face::Bold, box_r.w - 32.0 * u);
        self.text.draw_centred(
            canvas,
            (box_r.x + box_r.w * 0.5, box_r.y + 52.0 * u),
            &q_fit,
            15.0 * u,
            Face::Bold,
            pal.text,
        );

        let bw = (box_r.w - 48.0 * u) * 0.5;
        let bh = 38.0 * u;
        let by = box_r.y + box_r.h - bh - 18.0 * u;
        let no_r = Rect::new(box_r.x + 18.0 * u, by, bw, bh);
        let yes_r = Rect::new(no_r.x + bw + 12.0 * u, by, bw, bh);

        canvas.rounded(no_r, 8.0 * u, if !yes_focused { pal.accent } else { pal.raised });
        self.text.draw_centred(
            canvas,
            (no_r.x + no_r.w * 0.5, no_r.y + no_r.h * 0.5 + 5.0 * u),
            t("common.no"),
            13.5 * u,
            Face::Bold,
            if !yes_focused { pal.on_accent } else { pal.text },
        );
        canvas.rounded(yes_r, 8.0 * u, if yes_focused { pal.danger } else { pal.raised });
        self.text.draw_centred(
            canvas,
            (yes_r.x + yes_r.w * 0.5, yes_r.y + yes_r.h * 0.5 + 5.0 * u),
            t("common.yes"),
            13.5 * u,
            Face::Bold,
            if yes_focused { pal.on_accent } else { pal.text },
        );
        self.hits.push((no_r, Hit::AskChoice(false)));
        self.hits.push((yes_r, Hit::AskChoice(true)));
    }
}

fn intersect_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    (x1 > x0 && y1 > y0).then_some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn draw_scrollbar(
    canvas: &mut Canvas<'_>,
    area: Rect,
    scroll: f32,
    max_scroll: f32,
    total_h: f32,
    u: f32,
    pal: &Palette,
) {
    if max_scroll <= 1.0 || total_h <= area.h {
        return;
    }
    let bar_w = (3.5 * u).max(3.0);
    let track_h = (area.h - 8.0 * u).max(20.0);
    let thumb_h = ((area.h / total_h) * track_h).clamp(24.0 * u, track_h);
    let frac = (scroll / max_scroll).clamp(0.0, 1.0);
    let thumb_y = area.y + 4.0 * u + frac * (track_h - thumb_h);
    let bar_x = area.x + area.w - bar_w;
    canvas.rounded(Rect::new(bar_x, thumb_y, bar_w, thumb_h), bar_w * 0.5, pal.dim.alpha(120));
}

fn format_ago(saved: SystemTime) -> String {
    let now = crate::clock::unix_secs();
    let then = saved.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let diff = now.saturating_sub(then);
    if diff < 60 {
        t("game_menu.just_now").to_owned()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86_400 {
        format!("{}h", diff / 3600)
    } else {
        format!("{}d", diff / 86_400)
    }
}

impl GameMenu for MiniMenu {
    fn open(&mut self, game: &mut dyn Control) {
        self.page = Page::Main;
        self.in_rail = false;
        self.chosen = 0;
        self.scroll = 0.0;
        self.max_scroll = 0.0;
        self.overscroll.reset();
        self.follow_chosen = false;
        self.rail_scroll = 0.0;
        self.asking = None;
        self.capturing = None;
        self.toast.clear();
        self.dragging_slider = None;
        self.thumbs_loaded = false;
        self.ensure_touch_layout(game);
        self.dirty = true;
    }

    fn changed(&self) -> bool {
        self.dirty || self.locale_gen != i18n::generation()
    }

    fn next(&self) -> Option<Instant> {
        self.overscroll.next_frame()
    }

    fn tick(&mut self) -> bool {
        if self.overscroll.tick_pos(&mut self.scroll, self.max_scroll, Instant::now()) {
            self.dirty = true;
            return true;
        }
        false
    }

    fn draw(&mut self, rgba: &mut [u8], size: (u32, u32), game: &dyn Control) {
        let mut canvas = Canvas::new(rgba, size);
        self.paint(&mut canvas, game);
    }

    fn draw_gpu(&mut self, frame: &mut UiFrame, game: &dyn Control) -> bool {
        let mut canvas = Canvas::recording(frame);
        self.paint(&mut canvas, game);
        true
    }

    fn press(&mut self, button: Button, game: &mut dyn Control) -> MenuFlow {
        if self.capturing.is_some() {
            if matches!(button, Button::East | Button::Start) {
                self.capturing = None;
                self.toast.clear();
                self.dirty = true;
            }
            return MenuFlow::Stay;
        }
        if let Some((ask, yes)) = self.asking {
            return match button {
                Button::Left | Button::Right => {
                    self.asking = Some((ask, !yes));
                    self.dirty = true;
                    MenuFlow::Stay
                }
                Button::South => self.confirm_ask(game, ask, yes),
                Button::East | Button::Start => {
                    self.asking = None;
                    self.dirty = true;
                    MenuFlow::Stay
                }
                _ => MenuFlow::Stay,
            };
        }

        let pages = self.sidebar_pages(game);
        match button {
            Button::Start => return MenuFlow::Resume,
            Button::L1 | Button::R1 => {
                let idx = pages.iter().position(|&p| p == self.page).unwrap_or(0);
                let delta = if button == Button::R1 { 1 } else { -1 };
                let next = pages[(idx as isize + delta).rem_euclid(pages.len() as isize) as usize];
                self.in_rail = false;
                self.open_page(next, game);
                return MenuFlow::Stay;
            }
            Button::East => {
                if self.page != Page::Main {
                    self.in_rail = false;
                    self.open_page(Page::Main, game);
                    return MenuFlow::Stay;
                }
                return MenuFlow::Resume;
            }
            _ => {}
        }

        if self.in_rail && !self.is_compact() {
            let idx = pages.iter().position(|&p| p == self.page).unwrap_or(0);
            match button {
                Button::Up => {
                    let next = pages[(idx + pages.len() - 1) % pages.len()];
                    self.open_page(next, game);
                }
                Button::Down => {
                    let next = pages[(idx + 1) % pages.len()];
                    self.open_page(next, game);
                }
                Button::Right | Button::South => {
                    self.in_rail = false;
                    self.dirty = true;
                }
                _ => {}
            }
            return MenuFlow::Stay;
        }

        if self.page == Page::SaveStates {
            let count = self.config.slot_count.clamp(1, SLOTS);
            let cols = self.slot_cols.max(1);
            match button {
                Button::Left => {
                    if self.chosen.is_multiple_of(cols) && !self.is_compact() {
                        self.in_rail = true;
                    } else if self.chosen > 0 {
                        self.chosen -= 1;
                    }
                    self.follow_chosen = true;
                    self.overscroll.stop_fling();
                    self.dirty = true;
                }
                Button::Right => {
                    if self.chosen + 1 < count {
                        self.chosen += 1;
                        self.follow_chosen = true;
                        self.overscroll.stop_fling();
                        self.dirty = true;
                    }
                }
                Button::Up => {
                    if self.chosen >= cols {
                        self.chosen -= cols;
                        self.follow_chosen = true;
                        self.overscroll.stop_fling();
                        self.dirty = true;
                    }
                }
                Button::Down => {
                    if self.chosen + cols < count {
                        self.chosen += cols;
                        self.follow_chosen = true;
                        self.overscroll.stop_fling();
                        self.dirty = true;
                    }
                }
                Button::West => {
                    self.save_mode = !self.save_mode;
                    self.dirty = true;
                }
                Button::North => {
                    if game.session().is_used(self.chosen) {
                        self.asking = Some((Ask::DeleteSlot(self.chosen), false));
                        self.dirty = true;
                    }
                }
                Button::South => return self.activate_slot(game, self.chosen, None),
                _ => {}
            }
            return MenuFlow::Stay;
        }

        let rows = self.rows_for(self.page, game);
        if rows.is_empty() {
            if button == Button::Left && !self.is_compact() {
                self.in_rail = true;
                self.dirty = true;
            }
            return MenuFlow::Stay;
        }
        if self.chosen >= rows.len() {
            self.chosen = rows.len() - 1;
        }
        let action = rows[self.chosen].action;
        match button {
            Button::Up => {
                self.chosen = (self.chosen + rows.len() - 1) % rows.len();
                self.follow_chosen = true;
                self.overscroll.stop_fling();
                self.dirty = true;
            }
            Button::Down => {
                self.chosen = (self.chosen + 1) % rows.len();
                self.follow_chosen = true;
                self.overscroll.stop_fling();
                self.dirty = true;
            }
            Button::Left => {
                if matches!(
                    action,
                    RowAction::Setting(_)
                        | RowAction::Language
                        | RowAction::TouchVisMode
                        | RowAction::TouchStyle
                        | RowAction::TouchPadChoice
                        | RowAction::TouchOpacity
                        | RowAction::TouchScale
                ) {
                    self.step_row(game, action, -1, false);
                } else if !self.is_compact() {
                    self.in_rail = true;
                    self.dirty = true;
                }
            }
            Button::Right => {
                self.step_row(game, action, 1, false);
            }
            Button::South => return self.activate_row(game, action),
            _ => {}
        }
        MenuFlow::Stay
    }

    fn point(&mut self, at: (f64, f64), how: Point, game: &mut dyn Control) -> MenuFlow {
        if how == Point::RightClick {
            return self.press(Button::East, game);
        }
        if self.capturing.is_some() {
            self.capturing = None;
            self.toast.clear();
            self.dirty = true;
            return MenuFlow::Stay;
        }
        let pt = (at.0 as f32, at.1 as f32);
        let hit = self.hits.iter().rev().find(|(r, _)| r.has(pt)).map(|(_, h)| *h);
        let Some(hit) = hit else { return MenuFlow::Stay };

        if let Some((ask, _)) = self.asking {
            if let Hit::AskChoice(yes) = hit {
                return self.confirm_ask(game, ask, yes);
            }
            return MenuFlow::Stay;
        }

        match hit {
            Hit::Close | Hit::Backdrop => return MenuFlow::Resume,
            Hit::Panel => return MenuFlow::Stay,
            Hit::Back => {
                self.in_rail = false;
                self.open_page(Page::Main, game);
            }
            Hit::Rail(p) => {
                self.in_rail = false;
                self.open_page(p, game);
            }
            Hit::SlotMode(save) => {
                self.save_mode = save;
                self.dirty = true;
            }
            Hit::Slot(slot) => {
                self.chosen = slot;
                self.in_rail = false;
                return self.activate_slot(game, slot, None);
            }
            Hit::SlotDelete(slot) => {
                self.asking = Some((Ask::DeleteSlot(slot), false));
                self.dirty = true;
            }
            Hit::Slider(idx, track) => {
                let norm = (pt.0 - track.x) / track.w.max(1.0);
                self.chosen = idx;
                self.in_rail = false;
                self.set_slider_value(game, idx, norm);
            }
            Hit::RowLeft(idx) => {
                self.chosen = idx;
                self.in_rail = false;
                let rows = self.rows_for(self.page, game);
                if let Some(r) = rows.get(idx) {
                    self.step_row(game, r.action, -1, true);
                }
            }
            Hit::RowRight(idx) => {
                self.chosen = idx;
                self.in_rail = false;
                let rows = self.rows_for(self.page, game);
                if let Some(r) = rows.get(idx) {
                    self.step_row(game, r.action, 1, true);
                }
            }
            Hit::Row(idx) => {
                self.chosen = idx;
                self.in_rail = false;
                let rows = self.rows_for(self.page, game);
                if let Some(r) = rows.get(idx) {
                    return self.activate_row(game, r.action);
                }
            }
            Hit::AskChoice(_) => {}
        }
        MenuFlow::Stay
    }

    fn scroll(&mut self, by: f64, _game: &mut dyn Control) -> MenuFlow {
        if self.asking.is_some() || self.capturing.is_some() {
            return MenuFlow::Stay;
        }
        self.follow_chosen = false;
        if let Some(pt) = self.last_pointer
            && self.rail_max_scroll > 0.0
            && self.rail_rect.has(pt)
        {
            self.rail_scroll = (self.rail_scroll + by as f32).clamp(0.0, self.rail_max_scroll);
        } else {
            self.overscroll.apply(&mut self.scroll, self.max_scroll, by as f32, 72.0 * self.last_u);
        }
        self.dirty = true;
        MenuFlow::Stay
    }

    fn scroll_end(&mut self) {
        self.overscroll.release();
        self.dirty = true;
    }

    fn hover(&mut self, at: Option<(f64, f64)>) -> bool {
        let Some(at) = at else {
            self.last_pointer = None;
            if self.hovered.take().is_some() {
                self.dirty = true;
            }
            return false;
        };
        let pt = (at.0 as f32, at.1 as f32);
        self.last_pointer = Some(pt);
        if self.asking.is_some() || self.capturing.is_some() {
            let hit = self.hits.iter().rev().find(|(r, _)| r.has(pt)).map(|(_, h)| *h);
            return matches!(hit, Some(Hit::AskChoice(_)));
        }
        let hit = self.hits.iter().rev().find(|(r, _)| r.has(pt)).map(|(_, h)| *h);
        let next_row = match hit {
            Some(Hit::Row(i) | Hit::RowLeft(i) | Hit::RowRight(i) | Hit::Slider(i, _)) => Some(i),
            _ => None,
        };
        if self.hovered != next_row {
            self.hovered = next_row;
            self.dirty = true;
        }
        !matches!(hit, None | Some(Hit::Backdrop | Hit::Panel))
    }

    fn drag(&mut self, phase: DragPhase, at: (f64, f64), game: &mut dyn Control) -> bool {
        if self.asking.is_some() || self.capturing.is_some() {
            self.dragging_slider = None;
            return false;
        }
        let pt = (at.0 as f32, at.1 as f32);
        match phase {
            DragPhase::Start => {
                if let Some(Hit::Slider(idx, track)) =
                    self.hits.iter().rev().find(|(r, _)| r.has(pt)).map(|(_, h)| *h)
                {
                    self.dragging_slider = Some((idx, track));
                    let norm = (pt.0 - track.x) / track.w.max(1.0);
                    self.set_slider_value(game, idx, norm);
                    return true;
                }
                false
            }
            DragPhase::Move => {
                if let Some((idx, track)) = self.dragging_slider {
                    let norm = (pt.0 - track.x) / track.w.max(1.0);
                    self.set_slider_value(game, idx, norm);
                    return true;
                }
                false
            }
            DragPhase::End => self.dragging_slider.take().is_some(),
        }
    }

    fn capturing_input(&self) -> bool {
        self.capturing.is_some()
    }

    fn captured_key(&mut self, key_name: &str, game: &mut dyn Control) -> MenuFlow {
        let Some(target) = self.capturing.take() else { return MenuFlow::Stay };
        if key_name.eq_ignore_ascii_case("escape") {
            self.toast.clear();
            self.dirty = true;
            return MenuFlow::Stay;
        }
        let idx = match target {
            CaptureTarget::Key(i) | CaptureTarget::Pad(i) => i,
        };
        let bound =
            self.controls_override.is_some() || game.session_mut().rebind_key_name(idx, key_name);
        if bound {
            self.actions.push(HostAction::RebindKey { control: idx, key: key_name.to_owned() });
            self.toast = format!("{}: {key_name}", t("game_menu.controls"));
        } else {
            self.toast.clear();
        }
        self.dirty = true;
        MenuFlow::Stay
    }

    fn captured_pad(&mut self, pad_name: &str, game: &mut dyn Control) -> MenuFlow {
        let Some(target) = self.capturing.take() else { return MenuFlow::Stay };
        if pad_name.eq_ignore_ascii_case("guide") {
            self.toast.clear();
            self.dirty = true;
            return MenuFlow::Stay;
        }
        let idx = match target {
            CaptureTarget::Pad(i) | CaptureTarget::Key(i) => i,
        };
        let bound =
            self.controls_override.is_some() || game.session_mut().rebind_pad_name(idx, pad_name);
        if bound {
            self.actions.push(HostAction::RebindPad { control: idx, pad: pad_name.to_owned() });
            self.toast = format!("{}: {pad_name}", t("game_menu.controls"));
        } else {
            self.toast.clear();
        }
        self.dirty = true;
        MenuFlow::Stay
    }

    fn input_source(&mut self, source: InputSource) {
        if self.input_source != source {
            self.input_source = source;
            self.dirty = true;
        }
    }

    fn display_metrics(&mut self, metrics: DisplayMetrics) {
        if self.metrics != metrics {
            self.metrics = metrics;
            self.dirty = true;
        }
    }
}
