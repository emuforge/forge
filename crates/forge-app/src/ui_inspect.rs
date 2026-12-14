//! **Shell-agnostic UI inspection, real-estate analysis, and structural linting.**
//!
//! Any front end [`crate::shell::View`] or [`crate::shell::GameMenu`] can record its regions,
//! painted panels, text runs, and interactive hit targets into a [`UiRecorder`] during a draw
//! pass. From that single recording, [`UiSnapshot`] produces:
//!
//! - a compact semantic element tree (`@e1`, `@e2`, ...) with focus and visibility state,
//! - an ASCII spatial block layout map showing used vs unused screen real estate,
//! - a quantitative [`RealEstateReport`] listing coverage percentages and largest unused dead zones,
//! - deterministic [`UiLint`] diagnostics (text clipping, modal cutoff, OSK collisions, hit
//!   overlaps, occluded/offscreen focus, safe-area inset collisions, small touch targets, and
//!   low-contrast text),
//! - geometric directional focus deltas ([`FocusDelta`]) for verifying gamepad `Up`/`Down`/`Left`/`Right`
//!   navigation, and
//! - an optional debug overlay painted directly onto a real RGBA framebuffer for annotated PNGs.

use serde_json::{Value, json};

use crate::shell::{Button, DisplayMetrics};

/// A rectangle in physical window pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InspectRect {
    /// Left edge in pixels.
    pub x: f32,
    /// Top edge in pixels.
    pub y: f32,
    /// Width in pixels.
    pub w: f32,
    /// Height in pixels.
    pub h: f32,
}

impl InspectRect {
    /// Creates a new rectangle.
    #[must_use]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Right edge (`x + w`).
    #[must_use]
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge (`y + h`).
    #[must_use]
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Center point `(cx, cy)`.
    #[must_use]
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    /// Area in square pixels (`0.0` if empty).
    #[must_use]
    pub fn area(&self) -> f32 {
        self.w.max(0.0) * self.h.max(0.0)
    }

    /// Whether a point lies inside this rectangle.
    #[must_use]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }

    /// Intersection with another rectangle, or a zero-sized rectangle when disjoint.
    #[must_use]
    pub fn intersect(&self, other: Self) -> Self {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 { Self::new(x0, y0, x1 - x0, y1 - y0) } else { Self::default() }
    }

    /// Area of intersection with another rectangle.
    #[must_use]
    pub fn intersection_area(&self, other: Self) -> f32 {
        self.intersect(other).area()
    }

    /// Serializes as `[x, y, w, h]` rounded to 1 decimal place.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let r = |v: f32| (f64::from(v) * 10.0).round() / 10.0;
        json!([r(self.x), r(self.y), r(self.w), r(self.h)])
    }
}

/// Semantic role of an interactive UI element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiRole {
    /// Clickable / pressable button.
    #[default]
    Button,
    /// System or section tab.
    Tab,
    /// Game card or media tile.
    Card,
    /// Selectable list or settings row.
    Row,
    /// Boolean toggle switch.
    Toggle,
    /// Multi-option selector.
    Choice,
    /// Numeric range or slider.
    Slider,
    /// Text input or search box.
    Input,
    /// On-screen keyboard key.
    Key,
    /// Context or start menu item.
    MenuItem,
    /// Window decoration button (minimize, maximize, close, titlebar drag).
    WindowControl,
    /// Modal backdrop or panel capture area (non-button hit absorber).
    Backdrop,
    /// Any other interactive control.
    Other,
}

impl UiRole {
    /// Machine-readable role name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Button => "button",
            Self::Tab => "tab",
            Self::Card => "card",
            Self::Row => "row",
            Self::Toggle => "toggle",
            Self::Choice => "choice",
            Self::Slider => "slider",
            Self::Input => "input",
            Self::Key => "key",
            Self::MenuItem => "menu_item",
            Self::WindowControl => "window_control",
            Self::Backdrop => "backdrop",
            Self::Other => "other",
        }
    }

    /// Whether this role represents a real user-facing interactive target (excluding backdrop absorbers).
    #[must_use]
    pub const fn is_control(self) -> bool {
        !matches!(self, Self::Backdrop | Self::WindowControl)
    }
}

/// High-level semantic region of the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiRegionKind {
    /// Top navigation or title chrome.
    TopBar,
    /// Console / category tab bar.
    TabStrip,
    /// Side navigation rail.
    Rail,
    /// Primary game collection area (grid, list, carousel, showcase).
    Library,
    /// Side or hero details inspector.
    Details,
    /// Settings category sidebar or header.
    SettingsNav,
    /// Settings items body.
    SettingsBody,
    /// Search bar strip.
    SearchBar,
    /// On-screen keyboard.
    Osk,
    /// Modal dialog, sheet, or context menu.
    Modal,
    /// Bottom navigation or status bar.
    BottomBar,
    /// Transient toast notification.
    Toast,
    /// In-game pause menu overlay.
    GameMenu,
    /// Any other named container.
    #[default]
    Other,
}

impl UiRegionKind {
    /// Machine-readable region kind name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TopBar => "top_bar",
            Self::TabStrip => "tab_strip",
            Self::Rail => "rail",
            Self::Library => "library",
            Self::Details => "details",
            Self::SettingsNav => "settings_nav",
            Self::SettingsBody => "settings_body",
            Self::SearchBar => "search_bar",
            Self::Osk => "osk",
            Self::Modal => "modal",
            Self::BottomBar => "bottom_bar",
            Self::Toast => "toast",
            Self::GameMenu => "game_menu",
            Self::Other => "other",
        }
    }

    /// Whether this region counts as navigation chrome rather than primary content.
    #[must_use]
    pub const fn is_chrome(self) -> bool {
        matches!(self, Self::TopBar | Self::TabStrip | Self::Rail | Self::BottomBar | Self::Toast)
    }

    /// Whether this region is an overlay drawn above the main screen.
    #[must_use]
    pub const fn is_overlay(self) -> bool {
        matches!(self, Self::Modal | Self::Osk | Self::GameMenu)
    }
}

/// A named layout region recorded during drawing.
#[derive(Clone, Debug)]
pub struct UiRegion {
    /// Semantic kind of this region.
    pub kind: UiRegionKind,
    /// Short stable identifier (e.g., `"top_bar"`, `"library"`, `"modal:edit"`).
    pub id: String,
    /// Human-readable title or summary.
    pub label: String,
    /// Bounding rectangle in physical pixels.
    pub rect: InspectRect,
    /// Draw order index.
    pub z: usize,
}

/// A filled rectangle or rounded box painted onto the canvas.
#[derive(Clone, Copy, Debug)]
pub struct UiPaintRect {
    /// Bounding rectangle in physical pixels.
    pub rect: InspectRect,
    /// RGBA color painted.
    pub rgba: [u8; 4],
    /// Active clip rectangle when painted.
    pub clip: InspectRect,
    /// Draw order index.
    pub z: usize,
}

/// A text draw call recorded from the canvas.
#[derive(Clone, Debug)]
pub struct UiTextRun {
    /// Drawn UTF-8 text.
    pub text: String,
    /// Bounding box of the rendered text in physical pixels.
    pub rect: InspectRect,
    /// Font size in pixels.
    pub font_size: f32,
    /// Text RGBA color.
    pub rgba: [u8; 4],
    /// Active clip rectangle when drawn.
    pub clip: InspectRect,
    /// Draw order index.
    pub z: usize,
}

/// Semantic metadata attached to an interactive element.
#[derive(Clone, Debug, Default)]
pub struct UiElementMeta {
    /// Control role.
    pub role: UiRole,
    /// Human-readable label shown or implied for the control.
    pub label: String,
    /// Current value (e.g. `"On"`, `"Deck"`, `"100%"`, search query).
    pub value: Option<String>,
    /// Region id owning this element.
    pub region: Option<String>,
    /// Optional logical group key (e.g., `"tab"`, `"game"`, `"osk"`, `"settings_row"`).
    pub group: Option<String>,
    /// Whether this element currently holds keyboard/gamepad focus.
    pub focused: bool,
    /// Whether this element is currently selected/active.
    pub selected: bool,
    /// Toggle/checkbox state when applicable.
    pub checked: Option<bool>,
    /// Whether this element is disabled.
    pub disabled: bool,
    /// Whether this element is reachable via gamepad navigation.
    pub pad_focusable: bool,
}

/// A recorded interactive element in a [`UiSnapshot`].
#[derive(Clone, Debug)]
pub struct UiElement {
    /// Short reference id for agent commands (e.g., `"@e1"`).
    pub id: String,
    /// Original hit rectangle in physical pixels.
    pub rect: InspectRect,
    /// Clip rectangle active when recorded.
    pub clip: InspectRect,
    /// Visible portion inside viewport and clip.
    pub visible_rect: InspectRect,
    /// Fraction of `rect` visible inside viewport and clip (`0.0..=1.0`).
    pub visible_ratio: f32,
    /// Whether covered by a later overlay region (`Modal` / `Osk`).
    pub occluded: bool,
    /// Draw order index.
    pub z: usize,
    /// Semantic metadata.
    pub meta: UiElementMeta,
}

/// High-level state of the active view reported alongside a snapshot.
#[derive(Clone, Debug, Default)]
pub struct UiStateSummary {
    /// `"frontend"`, `"in_game"`, or `"in_game_menu"`.
    pub mode: String,
    /// Active visual shell style (e.g., `"deck"`, `"kart"`, `"folio"`, `"forge01"`).
    pub shell: Option<String>,
    /// Active library layout preset (e.g., `"list"`, `"tiles"`, `"showcase"`, `"compact"`).
    pub layout: Option<String>,
    /// Whether mobile handheld mode is active.
    pub mobile_mode: bool,
    /// Stack of active screens / modals (e.g., `["home", "setup:Appearance"]`).
    pub screen_stack: Vec<String>,
    /// Current focus zone name (e.g., `"games"`, `"top_bar"`, `"details"`).
    pub focus_zone: Option<String>,
    /// Active transient toast / status message, if any.
    pub toast: Option<String>,
    /// Whether physical keyboard text typing mode is active.
    pub typing: bool,
    /// Whether an on-screen keyboard is open.
    pub osk_open: bool,
    /// Whether the view is capturing raw key/gamepad input for binding.
    pub capturing_input: bool,
    /// Extra view-specific metadata (e.g. game counts, active tab, theme).
    pub extra: Value,
}

/// An automatically detected structural, layout, or accessibility issue.
#[derive(Clone, Debug)]
pub struct UiLint {
    /// Stable diagnostic code (e.g., `"text_clipped"`, `"modal_cutoff"`, `"osk_collision"`).
    pub code: &'static str,
    /// `"error"` or `"warn"`.
    pub severity: &'static str,
    /// Human-readable description of the issue.
    pub message: String,
    /// Related element id (`@eN`), if applicable.
    pub element_id: Option<String>,
    /// Bounding rectangle of the offending region/element/text.
    pub rect: InspectRect,
}

impl UiLint {
    /// Serializes this lint to JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "severity": self.severity,
            "message": self.message,
            "element_id": self.element_id,
            "rect": self.rect.to_json(),
        })
    }
}

/// A large unused rectangle discovered in the usable viewport.
#[derive(Clone, Debug)]
pub struct DeadZone {
    /// Rectangle in physical pixels.
    pub rect: InspectRect,
    /// Percentage of usable viewport area covered by this empty box.
    pub pct_of_usable: f32,
    /// Spatial location hint (e.g., `"right"`, `"bottom-left"`, `"center"`).
    pub hint: String,
}

/// Screen real-estate utilization summary for a [`UiSnapshot`].
#[derive(Clone, Debug)]
pub struct RealEstateReport {
    /// Physical viewport size `(width, height)`.
    pub viewport: (u32, u32),
    /// Safe usable rectangle after subtracting device safe-area insets.
    pub usable_rect: InspectRect,
    /// Percentage of usable area occupied by navigation chrome.
    pub chrome_pct: f32,
    /// Percentage of usable area occupied by main content regions.
    pub content_pct: f32,
    /// Percentage of usable area occupied by modals.
    pub modal_pct: f32,
    /// Percentage of usable area occupied by an on-screen keyboard.
    pub osk_pct: f32,
    /// Percentage of usable area not covered by any content, chrome, modal, or OSK.
    pub unused_pct: f32,
    /// Top largest contiguous unused rectangles (`>= 6%` of usable area).
    pub dead_zones: Vec<DeadZone>,
    /// Total interactive controls recorded.
    pub element_count: usize,
    /// Controls with `visible_ratio >= 0.5` and not occluded.
    pub visible_element_count: usize,
    /// Controls partially or fully clipped (`visible_ratio < 0.95`).
    pub clipped_element_count: usize,
    /// Smallest visible text size in density-independent pixels (`dp`).
    pub min_font_dp: Option<f32>,
    /// Smallest visible control dimension (`min(w, h) / scale`) in `dp`.
    pub min_touch_target_dp: Option<f32>,
}

impl RealEstateReport {
    /// Serializes this report to JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let r1 = |v: f32| (f64::from(v) * 10.0).round() / 10.0;
        json!({
            "viewport": [self.viewport.0, self.viewport.1],
            "usable_rect": self.usable_rect.to_json(),
            "coverage": {
                "chrome_pct": r1(self.chrome_pct),
                "content_pct": r1(self.content_pct),
                "modal_pct": r1(self.modal_pct),
                "osk_pct": r1(self.osk_pct),
                "unused_pct": r1(self.unused_pct),
            },
            "dead_zones": self.dead_zones.iter().map(|d| json!({
                "rect": d.rect.to_json(),
                "pct": r1(d.pct_of_usable),
                "hint": d.hint,
            })).collect::<Vec<_>>(),
            "density": {
                "elements": self.element_count,
                "visible_elements": self.visible_element_count,
                "clipped_elements": self.clipped_element_count,
                "min_font_dp": self.min_font_dp.map(r1),
                "min_touch_target_dp": self.min_touch_target_dp.map(r1),
            },
        })
    }
}

/// Collector passed to [`crate::shell::View::inspect`] or [`crate::shell::GameMenu::inspect`].
#[derive(Debug, Default)]
pub struct UiRecorder {
    state: UiStateSummary,
    regions: Vec<UiRegion>,
    paints: Vec<UiPaintRect>,
    texts: Vec<UiTextRun>,
    elements: Vec<(InspectRect, InspectRect, usize, UiElementMeta)>,
    next_z: usize,
}

impl UiRecorder {
    /// Creates an empty recorder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the high-level view state summary.
    pub fn set_state(&mut self, state: UiStateSummary) {
        self.state = state;
    }

    /// Mutable access to the view state summary.
    pub fn state_mut(&mut self) -> &mut UiStateSummary {
        &mut self.state
    }

    /// Records a semantic layout region.
    pub fn push_region(
        &mut self,
        kind: UiRegionKind,
        id: impl Into<String>,
        label: impl Into<String>,
        rect: InspectRect,
    ) {
        let z = self.alloc_z();
        self.regions.push(UiRegion { kind, id: id.into(), label: label.into(), rect, z });
    }

    /// Records a painted rectangle (typically called automatically by `Canvas`).
    pub fn push_paint(&mut self, rect: InspectRect, rgba: [u8; 4], clip: InspectRect) {
        if rect.w <= 0.0 || rect.h <= 0.0 || rgba[3] == 0 {
            return;
        }
        let z = self.alloc_z();
        self.paints.push(UiPaintRect { rect, rgba, clip, z });
    }

    /// Records a drawn text run (typically called automatically by `Text`).
    pub fn push_text(
        &mut self,
        text: impl Into<String>,
        rect: InspectRect,
        font_size: f32,
        rgba: [u8; 4],
        clip: InspectRect,
    ) {
        let text = text.into();
        if text.trim().is_empty() || rgba[3] == 0 {
            return;
        }
        let z = self.alloc_z();
        self.texts.push(UiTextRun { text, rect, font_size, rgba, clip, z });
    }

    /// Records an interactive element with semantic metadata.
    pub fn push_element(&mut self, rect: InspectRect, clip: InspectRect, meta: UiElementMeta) {
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let z = self.alloc_z();
        self.elements.push((rect, clip, z, meta));
    }

    /// Finalizes the recording into an analyzed [`UiSnapshot`].
    #[must_use]
    pub fn finish(self, viewport: (u32, u32), display: DisplayMetrics) -> UiSnapshot {
        let vp_rect = InspectRect::new(0.0, 0.0, viewport.0 as f32, viewport.1 as f32);
        let [il, it, ir, ib] = display.insets;
        let usable_rect = InspectRect::new(
            il.max(0.0),
            it.max(0.0),
            (vp_rect.w - il - ir).max(0.0),
            (vp_rect.h - it - ib).max(0.0),
        );

        let regions = self.regions;
        let paints = self.paints;
        let texts = self.texts;

        // Build elements with visibility and overlay-occlusion checks.
        let mut elements = Vec::with_capacity(self.elements.len());
        for (idx, (rect, clip, z, mut meta)) in self.elements.into_iter().enumerate() {
            let effective_clip =
                if clip.w > 0.0 && clip.h > 0.0 { clip.intersect(vp_rect) } else { vp_rect };
            let visible_rect = rect.intersect(effective_clip);
            let area = rect.area();
            let visible_ratio =
                if area > 0.0 { (visible_rect.area() / area).clamp(0.0, 1.0) } else { 0.0 };

            // Infer owning region if not explicitly supplied.
            if meta.region.is_none() {
                let (cx, cy) = rect.center();
                meta.region =
                    regions.iter().rev().find(|r| r.rect.contains(cx, cy)).map(|r| r.id.clone());
            }

            // An element is occluded if a later-drawn overlay region covers > 50% of its visible rect
            // and this element does not belong to that overlay region.
            let occluded = visible_rect.area() > 0.0
                && regions.iter().any(|r| {
                    r.kind.is_overlay()
                        && r.z > z
                        && meta.region.as_deref() != Some(r.id.as_str())
                        && visible_rect.intersection_area(r.rect) / visible_rect.area() > 0.5
                });

            elements.push(UiElement {
                id: format!("@e{}", idx + 1),
                rect,
                clip: effective_clip,
                visible_rect,
                visible_ratio,
                occluded,
                z,
                meta,
            });
        }

        let real_estate = compute_real_estate(
            viewport,
            usable_rect,
            display,
            &regions,
            &paints,
            &texts,
            &elements,
        );
        let lints = compute_lints(
            vp_rect,
            usable_rect,
            display,
            &self.state,
            &regions,
            &paints,
            &texts,
            &elements,
        );

        UiSnapshot {
            viewport,
            display,
            state: self.state,
            regions,
            paints,
            texts,
            elements,
            real_estate,
            lints,
        }
    }

    fn alloc_z(&mut self) -> usize {
        let z = self.next_z;
        self.next_z += 1;
        z
    }
}

/// Complete analyzed snapshot of one rendered UI frame.
#[derive(Clone, Debug)]
pub struct UiSnapshot {
    /// Physical window dimensions `(width, height)`.
    pub viewport: (u32, u32),
    /// Host display metrics used for this frame.
    pub display: DisplayMetrics,
    /// Active screen, shell, focus zone, and input state.
    pub state: UiStateSummary,
    /// Recorded semantic layout regions.
    pub regions: Vec<UiRegion>,
    /// Recorded painted rectangles.
    pub paints: Vec<UiPaintRect>,
    /// Recorded text draw calls.
    pub texts: Vec<UiTextRun>,
    /// Recorded interactive elements (`@e1`, `@e2`, ...).
    pub elements: Vec<UiElement>,
    /// Real-estate utilization and dead-zone report.
    pub real_estate: RealEstateReport,
    /// Automatically detected structural and accessibility lints.
    pub lints: Vec<UiLint>,
}

impl UiSnapshot {
    /// Returns the currently focused element, if any.
    #[must_use]
    pub fn focused(&self) -> Option<&UiElement> {
        self.elements.iter().find(|e| e.meta.focused)
    }

    /// Looks up an element by ref id (`"@e5"` or `"e5"`).
    #[must_use]
    pub fn find_ref(&self, id: &str) -> Option<&UiElement> {
        let norm = id.trim();
        self.elements
            .iter()
            .find(|e| e.id == norm || e.id.strip_prefix('@').is_some_and(|raw| raw == norm))
    }

    /// Renders a compact ASCII block layout map of the screen (`cols` x `rows`), showing safe-area
    /// inset bands (`#`), unused space (`.`), semantic region borders, `@eN` tags, and focus (`*`).
    #[must_use]
    pub fn render_ascii(&self, cols: usize, rows: usize) -> String {
        let cols = cols.clamp(32, 160);
        let rows = rows.clamp(12, 64);
        let vw = self.viewport.0.max(1) as f32;
        let vh = self.viewport.1.max(1) as f32;

        let mut grid = vec![vec!['.'; cols]; rows];

        let to_col = |x: f32| -> usize {
            ((x / vw) * cols as f32).floor().clamp(0.0, (cols - 1) as f32) as usize
        };
        let to_row = |y: f32| -> usize {
            ((y / vh) * rows as f32).floor().clamp(0.0, (rows - 1) as f32) as usize
        };

        // Mark safe-area inset bands with `#`.
        let [il, it, ir, ib] = self.display.insets;
        if il > 0.0 {
            let c1 = to_col(il);
            for row in &mut grid {
                for cell in row.iter_mut().take(c1 + 1) {
                    *cell = '#';
                }
            }
        }
        if ir > 0.0 {
            let c0 = to_col((vw - ir).max(0.0));
            for row in &mut grid {
                for cell in row.iter_mut().skip(c0) {
                    *cell = '#';
                }
            }
        }
        if it > 0.0 {
            let r1 = to_row(it);
            for row in grid.iter_mut().take(r1 + 1) {
                row.fill('#');
            }
        }
        if ib > 0.0 {
            let r0 = to_row((vh - ib).max(0.0));
            for row in grid.iter_mut().skip(r0) {
                row.fill('#');
            }
        }

        // Draw semantic region boxes in layer order: chrome/content first, overlays (Modal/OSK) on top.
        let mut sorted_regions: Vec<&UiRegion> = self.regions.iter().collect();
        sorted_regions.sort_by_key(|r| {
            let layer = match r.kind {
                UiRegionKind::Osk => 3,
                UiRegionKind::Modal | UiRegionKind::GameMenu => 2,
                k if k.is_chrome() => 0,
                _ => 1,
            };
            (layer, r.z)
        });
        for region in sorted_regions {
            if region.rect.area() <= 0.0 {
                continue;
            }
            let c0 = to_col(region.rect.x);
            let c1 = to_col((region.rect.right() - 1.0).max(region.rect.x));
            let r0 = to_row(region.rect.y);
            let r1 = to_row((region.rect.bottom() - 1.0).max(region.rect.y));

            // Clear interior of region so active space reads distinct from `.` dead space.
            for row in grid.iter_mut().take(r1 + 1).skip(r0) {
                for cell in row.iter_mut().take(c1 + 1).skip(c0) {
                    *cell = ' ';
                }
            }
            // Box border.
            for c in c0..=c1 {
                grid[r0][c] = '-';
                grid[r1][c] = '-';
            }
            for row in grid.iter_mut().take(r1 + 1).skip(r0) {
                row[c0] = '|';
                row[c1] = '|';
            }
            grid[r0][c0] = '+';
            grid[r0][c1] = '+';
            grid[r1][c0] = '+';
            grid[r1][c1] = '+';

            // Stamp short region title on top border.
            if c1 > c0 + 3 {
                let tag = format!(" {} ", region.id.to_ascii_uppercase());
                write_str(&mut grid[r0], c0 + 2, c1, &tag);
            }
        }

        // Stamp visible, non-occluded interactive elements with their `@eN` ref and short label.
        for el in &self.elements {
            if !el.meta.role.is_control() || el.visible_ratio < 0.25 || el.occluded {
                continue;
            }
            let r = el.visible_rect;
            let c0 = to_col(r.x);
            let c1 = to_col((r.right() - 1.0).max(r.x));
            let r0 = to_row(r.y);
            let r1 = to_row((r.bottom() - 1.0).max(r.y));

            // Clear small interior for card/button controls outside explicit regions.
            if r1 > r0 && c1 > c0 + 2 {
                for row in grid.iter_mut().take(r1).skip(r0 + 1) {
                    for cell in row.iter_mut().take(c1).skip(c0 + 1) {
                        if *cell == '.' {
                            *cell = ' ';
                        }
                    }
                }
            }

            let mid_r = (r0 + r1) / 2;
            let avail = (c1 + 1).saturating_sub(c0);
            if avail < 2 {
                continue;
            }
            let prefix = if el.meta.focused {
                format!("*{}*", el.id)
            } else if el.meta.selected {
                format!("[{}]", el.id)
            } else {
                el.id.clone()
            };
            let text = if avail > prefix.len() + 3 && !el.meta.label.is_empty() {
                format!("{prefix} {}", el.meta.label)
            } else {
                prefix
            };
            write_str(&mut grid[mid_r], c0, (c1 + 1).min(cols), &text);
        }

        let mut out = String::with_capacity((cols + 1) * (rows + 3));
        out.push_str(&format!(
            "VIEW: {} | shell={} layout={} size={}x{} scale={:.2} touch={} mobile={}\n",
            self.state.mode,
            self.state.shell.as_deref().unwrap_or("-"),
            self.state.layout.as_deref().unwrap_or("-"),
            self.viewport.0,
            self.viewport.1,
            self.display.scale,
            self.display.touch,
            self.state.mobile_mode,
        ));
        let focus_desc = self.focused().map_or_else(
            || "none".to_owned(),
            |f| format!("{} ({} {:?})", f.id, f.meta.role.as_str(), f.meta.label),
        );
        out.push_str(&format!(
            "STACK: [{}] | FOCUS: {} | UNUSED: {:.1}% | LINTS: {}\n",
            self.state.screen_stack.join(" > "),
            focus_desc,
            self.real_estate.unused_pct,
            self.lints.len(),
        ));
        for row in grid {
            for ch in row {
                out.push(ch);
            }
            out.push('\n');
        }
        out
    }

    /// Serializes the snapshot to JSON for agent consumption.
    #[must_use]
    pub fn to_json(&self, grid: Option<(usize, usize)>, include_text: bool) -> Value {
        let focus_val = self.focused().map(element_to_json);
        let elements: Vec<Value> = self
            .elements
            .iter()
            .filter(|e| e.meta.role != UiRole::Backdrop)
            .map(element_to_json)
            .collect();
        let regions: Vec<Value> = self
            .regions
            .iter()
            .map(|r| {
                json!({
                    "kind": r.kind.as_str(),
                    "id": r.id,
                    "label": r.label,
                    "rect": r.rect.to_json(),
                })
            })
            .collect();
        let mut obj = json!({
            "viewport": {
                "width": self.viewport.0,
                "height": self.viewport.1,
                "scale": self.display.scale,
                "insets": self.display.insets,
                "touch": self.display.touch,
                "dark_mode": self.display.dark_mode,
            },
            "state": {
                "mode": self.state.mode,
                "shell": self.state.shell,
                "layout": self.state.layout,
                "mobile_mode": self.state.mobile_mode,
                "screen_stack": self.state.screen_stack,
                "focus_zone": self.state.focus_zone,
                "toast": self.state.toast,
                "typing": self.state.typing,
                "osk_open": self.state.osk_open,
                "capturing_input": self.state.capturing_input,
                "extra": self.state.extra,
            },
            "focus": focus_val,
            "regions": regions,
            "elements": elements,
            "real_estate": self.real_estate.to_json(),
            "lints": self.lints.iter().map(UiLint::to_json).collect::<Vec<_>>(),
        });
        if let Some((cols, rows)) = grid {
            obj["ascii_grid"] = Value::String(self.render_ascii(cols, rows));
        }
        if include_text {
            obj["texts"] = Value::Array(
                self.texts
                    .iter()
                    .map(|t| {
                        json!({
                            "text": t.text,
                            "rect": t.rect.to_json(),
                            "size": (f64::from(t.font_size) * 10.0).round() / 10.0,
                            "rgba": t.rgba,
                        })
                    })
                    .collect(),
            );
        }
        obj
    }

    /// Paints debug annotations (safe-area inset tint, region outlines, hitboxes, focus highlight,
    /// lint borders, and tiny `@eN` labels) onto an RGBA framebuffer for `render_png(..., annotate)`.
    pub fn overlay_debug_rgba(&self, rgba: &mut [u8], size: (u32, u32)) {
        let (w, h) = (size.0 as i32, size.1 as i32);
        if rgba.len() < (w * h * 4) as usize || w <= 0 || h <= 0 {
            return;
        }

        // Safe-area inset bands (translucent magenta).
        let [il, it, ir, ib] = self.display.insets;
        if il > 0.0 {
            fill_rgba(rgba, (w, h), (0, 0, il as i32, h), [255, 0, 200, 56]);
        }
        if ir > 0.0 {
            fill_rgba(rgba, (w, h), (w - ir as i32, 0, ir as i32, h), [255, 0, 200, 56]);
        }
        if it > 0.0 {
            fill_rgba(rgba, (w, h), (0, 0, w, it as i32), [255, 0, 200, 56]);
        }
        if ib > 0.0 {
            fill_rgba(rgba, (w, h), (0, h - ib as i32, w, ib as i32), [255, 0, 200, 56]);
        }

        // Region borders (cyan).
        for region in &self.regions {
            stroke_rect(rgba, w, h, region.rect, 1, [0, 220, 255, 190]);
        }

        // Element boxes (green normal, yellow thick focused, gray occluded).
        for el in &self.elements {
            if el.meta.role == UiRole::Backdrop {
                continue;
            }
            let (col, thick) = if el.meta.focused {
                ([255, 230, 0, 255], 3)
            } else if el.occluded {
                ([160, 160, 160, 140], 1)
            } else {
                ([60, 240, 120, 200], 1)
            };
            stroke_rect(rgba, w, h, el.rect, thick, col);
            let tag = el.id.strip_prefix('@').unwrap_or(&el.id);
            let lx = (el.rect.x as i32 + 2).clamp(0, (w - 1).max(0));
            let ly = (el.rect.y as i32 + 2).clamp(0, (h - 1).max(0));
            let bg_w = (tag.len() as i32 * 4 + 3).min(w - lx);
            fill_rgba(rgba, (w, h), (lx, ly, bg_w, 7), [10, 14, 20, 210]);
            draw_tiny_label(rgba, w, h, lx + 1, ly + 1, tag, col);
        }

        // Lint markers (red).
        for lint in &self.lints {
            let col =
                if lint.severity == "error" { [255, 50, 60, 240] } else { [255, 150, 30, 230] };
            stroke_rect(rgba, w, h, lint.rect, 2, col);
        }
    }
}

/// Geometric comparison of focus before and after a directional navigation press.
#[derive(Clone, Debug)]
pub struct FocusDelta {
    /// Element id focused before the action (`None` if nothing focused).
    pub before_id: Option<String>,
    /// Element label focused before the action.
    pub before_label: Option<String>,
    /// Element id focused after the action.
    pub after_id: Option<String>,
    /// Element label focused after the action.
    pub after_label: Option<String>,
    /// Horizontal center delta (`after.cx - before.cx`).
    pub dx: f32,
    /// Vertical center delta (`after.cy - before.cy`).
    pub dy: f32,
    /// Classification relative to a directional press (`aligned`, `perpendicular`, `reversed`,
    /// `wrapped`, `unchanged`, `gained`, `lost`, `moved`).
    pub direction_match: &'static str,
    /// If focus stayed unchanged on a directional press, the nearest interactive candidate in that
    /// direction (helps immediately spot dead-end gamepad navigation).
    pub nearby_candidate: Option<(String, String, f32)>,
}

impl FocusDelta {
    /// Computes the focus delta between `before` and `after` for an optional directional button.
    #[must_use]
    pub fn compute(before: &UiSnapshot, after: &UiSnapshot, dir_button: Option<Button>) -> Self {
        let bf = before.focused();
        let af = after.focused();
        let (dx, dy) = match (bf, af) {
            (Some(b), Some(a)) => {
                let (bx, by) = b.rect.center();
                let (ax, ay) = a.rect.center();
                (ax - bx, ay - by)
            }
            _ => (0.0, 0.0),
        };

        let same = match (bf, af) {
            (Some(b), Some(a)) => {
                b.meta.label == a.meta.label
                    && b.meta.role == a.meta.role
                    && (b.rect.x - a.rect.x).abs() < 2.0
                    && (b.rect.y - a.rect.y).abs() < 2.0
            }
            (None, None) => true,
            _ => false,
        };

        let direction_match = match (bf, af, dir_button) {
            (None, None, _) => "unchanged",
            (None, Some(_), _) => "gained",
            (Some(_), None, _) => "lost",
            (Some(_), Some(_), _) if same => "unchanged",
            (Some(_), Some(_), None) => "moved",
            (Some(_), Some(_), Some(btn)) => classify_direction(btn, dx, dy, before.viewport),
        };

        let nearby_candidate = if direction_match == "unchanged" {
            match (bf, dir_button) {
                (Some(cur), Some(btn)) => find_nearest_in_direction(after, cur, btn),
                _ => None,
            }
        } else {
            None
        };

        Self {
            before_id: bf.map(|e| e.id.clone()),
            before_label: bf.map(|e| e.meta.label.clone()),
            after_id: af.map(|e| e.id.clone()),
            after_label: af.map(|e| e.meta.label.clone()),
            dx,
            dy,
            direction_match,
            nearby_candidate,
        }
    }

    /// Serializes this delta to JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let r1 = |v: f32| (f64::from(v) * 10.0).round() / 10.0;
        json!({
            "before_id": self.before_id,
            "before_label": self.before_label,
            "after_id": self.after_id,
            "after_label": self.after_label,
            "dx": r1(self.dx),
            "dy": r1(self.dy),
            "direction_match": self.direction_match,
            "nearby_candidate": self.nearby_candidate.as_ref().map(|(id, label, dist)| json!({
                "id": id,
                "label": label,
                "distance_px": r1(*dist),
            })),
        })
    }
}

fn classify_direction(btn: Button, dx: f32, dy: f32, viewport: (u32, u32)) -> &'static str {
    let vw = viewport.0.max(1) as f32;
    let vh = viewport.1.max(1) as f32;
    let (primary, cross, span) = match btn {
        Button::Right => (dx, dy, vw),
        Button::Left => (-dx, dy, vw),
        Button::Down => (dy, dx, vh),
        Button::Up => (-dy, dx, vh),
        _ => return "moved",
    };
    if primary > 2.0 && primary >= cross.abs() * 0.4 {
        "aligned"
    } else if primary < -span * 0.45 && cross.abs() < span * 0.25 {
        "wrapped"
    } else if primary < -2.0 && primary.abs() >= cross.abs() * 0.4 {
        "reversed"
    } else {
        "perpendicular"
    }
}

fn find_nearest_in_direction(
    snap: &UiSnapshot,
    cur: &UiElement,
    btn: Button,
) -> Option<(String, String, f32)> {
    let (cx, cy) = cur.rect.center();
    let mut best: Option<(String, String, f32)> = None;
    for el in &snap.elements {
        if !el.meta.role.is_control() || el.occluded || el.visible_ratio < 0.25 || el.meta.focused {
            continue;
        }
        let (ex, ey) = el.rect.center();
        let dx = ex - cx;
        let dy = ey - cy;
        let (along, cross) = match btn {
            Button::Right => (dx, dy.abs()),
            Button::Left => (-dx, dy.abs()),
            Button::Down => (dy, dx.abs()),
            Button::Up => (-dy, dx.abs()),
            _ => return None,
        };
        if along <= 8.0 || cross > along * 2.5 + 48.0 {
            continue;
        }
        let score = along + cross * 1.5;
        if best.as_ref().is_none_or(|(_, _, d)| score < *d) {
            best = Some((el.id.clone(), el.meta.label.clone(), dx.hypot(dy)));
        }
    }
    best
}

fn element_to_json(el: &UiElement) -> Value {
    let mut flags = Vec::new();
    if el.meta.focused {
        flags.push("focused");
    }
    if el.meta.selected {
        flags.push("selected");
    }
    if let Some(checked) = el.meta.checked {
        flags.push(if checked { "checked" } else { "unchecked" });
    }
    if el.meta.disabled {
        flags.push("disabled");
    }
    if el.meta.pad_focusable {
        flags.push("pad_focusable");
    }
    if el.visible_ratio < 0.95 {
        flags.push("clipped");
    }
    if el.occluded {
        flags.push("occluded");
    }
    json!({
        "id": el.id,
        "role": el.meta.role.as_str(),
        "label": el.meta.label,
        "value": el.meta.value,
        "region": el.meta.region,
        "group": el.meta.group,
        "rect": el.rect.to_json(),
        "visible_ratio": (f64::from(el.visible_ratio) * 100.0).round() / 100.0,
        "flags": flags,
    })
}

fn compute_real_estate(
    viewport: (u32, u32),
    usable: InspectRect,
    display: DisplayMetrics,
    regions: &[UiRegion],
    paints: &[UiPaintRect],
    texts: &[UiTextRun],
    elements: &[UiElement],
) -> RealEstateReport {
    // Coarse 40x24 cell occupancy bitmap over the usable viewport for fast coverage + dead-zone search.
    const GW: usize = 40;
    const GH: usize = 24;
    const EMPTY: u8 = 0;
    const CHROME: u8 = 1;
    const CONTENT: u8 = 2;
    const MODAL: u8 = 3;
    const OSK: u8 = 4;

    let mut cells = [[EMPTY; GW]; GH];
    let stamp = |cells: &mut [[u8; GW]; GH], rect: InspectRect, kind: u8| {
        if usable.w <= 0.0 || usable.h <= 0.0 {
            return;
        }
        let inter = rect.intersect(usable);
        if inter.area() <= 0.0 {
            return;
        }
        let c0 = (((inter.x - usable.x) / usable.w) * GW as f32).floor().clamp(0.0, (GW - 1) as f32)
            as usize;
        let c1 = (((inter.right() - usable.x) / usable.w) * GW as f32).ceil().clamp(0.0, GW as f32)
            as usize;
        let r0 = (((inter.y - usable.y) / usable.h) * GH as f32).floor().clamp(0.0, (GH - 1) as f32)
            as usize;
        let r1 = (((inter.bottom() - usable.y) / usable.h) * GH as f32).ceil().clamp(0.0, GH as f32)
            as usize;
        for row in cells.iter_mut().take(r1).skip(r0) {
            for cell in row.iter_mut().take(c1).skip(c0) {
                *cell = kind;
            }
        }
    };

    if !regions.is_empty() {
        // Stamp chrome & content first, then elements/text, then Modal & OSK on top so overlays
        // are accurately accounted for in `modal_pct` and `osk_pct`.
        for r in regions.iter().filter(|r| r.kind.is_chrome()) {
            stamp(&mut cells, r.rect, CHROME);
        }
        for r in regions.iter().filter(|r| !r.kind.is_chrome() && !r.kind.is_overlay()) {
            stamp(&mut cells, r.rect, CONTENT);
        }
    } else {
        // Fallback when a view hasn't emitted explicit regions: use elements, text, and non-full-screen panels.
        let vp_area = (viewport.0 as f32 * viewport.1 as f32).max(1.0);
        for p in paints {
            if p.rect.area() / vp_area < 0.85 {
                stamp(&mut cells, p.rect, CONTENT);
            }
        }
    }
    for el in elements {
        if el.meta.role.is_control() && !el.occluded && el.meta.region.as_deref() != Some("osk") {
            stamp(&mut cells, el.visible_rect, CONTENT);
        }
    }
    for t in texts {
        stamp(&mut cells, t.rect.intersect(t.clip), CONTENT);
    }
    for r in
        regions.iter().filter(|r| matches!(r.kind, UiRegionKind::Modal | UiRegionKind::GameMenu))
    {
        stamp(&mut cells, r.rect, MODAL);
    }
    for r in regions.iter().filter(|r| r.kind == UiRegionKind::Osk) {
        stamp(&mut cells, r.rect, OSK);
    }

    let total = (GW * GH) as f32;
    let mut counts = [0usize; 5];
    for row in &cells {
        for &c in row {
            counts[c as usize] += 1;
        }
    }
    let pct = |n: usize| (n as f32 / total) * 100.0;

    // Extract top 3 largest empty rectangles (`>= 6%` of usable area).
    let mut empty_mask = [[false; GW]; GH];
    for r in 0..GH {
        for c in 0..GW {
            empty_mask[r][c] = cells[r][c] == EMPTY;
        }
    }
    let mut dead_zones = Vec::new();
    for _ in 0..3 {
        let Some((r0, c0, r1, c1, area_cells)) = largest_empty_rect(&empty_mask) else {
            break;
        };
        let z_pct = (area_cells as f32 / total) * 100.0;
        if z_pct < 6.0 {
            break;
        }
        for row in empty_mask.iter_mut().take(r1 + 1).skip(r0) {
            for cell in row.iter_mut().take(c1 + 1).skip(c0) {
                *cell = false;
            }
        }
        let rect = InspectRect::new(
            usable.x + (c0 as f32 / GW as f32) * usable.w,
            usable.y + (r0 as f32 / GH as f32) * usable.h,
            ((c1 - c0 + 1) as f32 / GW as f32) * usable.w,
            ((r1 - r0 + 1) as f32 / GH as f32) * usable.h,
        );
        dead_zones.push(DeadZone { rect, pct_of_usable: z_pct, hint: zone_hint(rect, usable) });
    }

    let scale = display.scale.max(0.5);
    let controls: Vec<&UiElement> = elements.iter().filter(|e| e.meta.role.is_control()).collect();
    let visible_element_count =
        controls.iter().filter(|e| e.visible_ratio >= 0.5 && !e.occluded).count();
    let clipped_element_count = controls.iter().filter(|e| e.visible_ratio < 0.95).count();
    let min_font_dp =
        texts.iter().filter(|t| t.font_size > 1.0).map(|t| t.font_size / scale).reduce(f32::min);
    let min_touch_target_dp = controls
        .iter()
        .filter(|e| e.visible_ratio >= 0.5 && !e.occluded)
        .map(|e| e.rect.w.min(e.rect.h) / scale)
        .reduce(f32::min);

    RealEstateReport {
        viewport,
        usable_rect: usable,
        chrome_pct: pct(counts[CHROME as usize]),
        content_pct: pct(counts[CONTENT as usize]),
        modal_pct: pct(counts[MODAL as usize]),
        osk_pct: pct(counts[OSK as usize]),
        unused_pct: pct(counts[EMPTY as usize]),
        dead_zones,
        element_count: controls.len(),
        visible_element_count,
        clipped_element_count,
        min_font_dp,
        min_touch_target_dp,
    }
}

fn largest_empty_rect<const GW: usize, const GH: usize>(
    mask: &[[bool; GW]; GH],
) -> Option<(usize, usize, usize, usize, usize)> {
    let mut heights = [0usize; GW];
    let mut best: Option<(usize, usize, usize, usize, usize)> = None;
    for (r, row) in mask.iter().enumerate() {
        for c in 0..GW {
            heights[c] = if row[c] { heights[c] + 1 } else { 0 };
        }
        // Largest rectangle in histogram `heights`.
        for c0 in 0..GW {
            let mut min_h = heights[c0];
            if min_h == 0 {
                continue;
            }
            for (c1, &h) in heights.iter().enumerate().skip(c0) {
                min_h = min_h.min(h);
                if min_h == 0 {
                    break;
                }
                let area = min_h * (c1 - c0 + 1);
                if best.is_none_or(|(_, _, _, _, b)| area > b) {
                    best = Some((r + 1 - min_h, c0, r, c1, area));
                }
            }
        }
    }
    best
}

fn zone_hint(rect: InspectRect, usable: InspectRect) -> String {
    let (cx, cy) = rect.center();
    let nx = if usable.w > 0.0 { (cx - usable.x) / usable.w } else { 0.5 };
    let ny = if usable.h > 0.0 { (cy - usable.y) / usable.h } else { 0.5 };
    let v = if ny < 0.35 {
        "top"
    } else if ny > 0.65 {
        "bottom"
    } else {
        "middle"
    };
    let h = if nx < 0.35 {
        "left"
    } else if nx > 0.65 {
        "right"
    } else {
        "center"
    };
    if v == "middle" && h == "center" { "center".to_owned() } else { format!("{v}-{h}") }
}

#[allow(clippy::too_many_arguments)]
fn compute_lints(
    vp: InspectRect,
    usable: InspectRect,
    display: DisplayMetrics,
    state: &UiStateSummary,
    regions: &[UiRegion],
    paints: &[UiPaintRect],
    texts: &[UiTextRun],
    elements: &[UiElement],
) -> Vec<UiLint> {
    let mut lints = Vec::new();
    let eps = 2.0;

    // 1. Modal or OSK cutoff outside usable viewport.
    for r in regions {
        if matches!(r.kind, UiRegionKind::Modal | UiRegionKind::Osk)
            && (r.rect.x < usable.x - eps
                || r.rect.y < usable.y - eps
                || r.rect.right() > usable.right() + eps
                || r.rect.bottom() > usable.bottom() + eps)
        {
            lints.push(UiLint {
                code: "modal_cutoff",
                severity: "error",
                message: format!(
                    "{} '{}' extends outside usable viewport",
                    r.kind.as_str(),
                    r.label
                ),
                element_id: None,
                rect: r.rect,
            });
        }
    }

    // 2. OSK colliding with SearchBar or focused Input.
    for osk in regions.iter().filter(|r| r.kind == UiRegionKind::Osk) {
        for sb in regions.iter().filter(|r| r.kind == UiRegionKind::SearchBar) {
            if osk.rect.intersection_area(sb.rect) > 16.0 {
                lints.push(UiLint {
                    code: "osk_collision",
                    severity: "error",
                    message: "On-screen keyboard overlaps the search bar".to_owned(),
                    element_id: None,
                    rect: osk.rect.intersect(sb.rect),
                });
            }
        }
        for el in elements.iter().filter(|e| e.meta.role == UiRole::Input && e.meta.focused) {
            if osk.rect.intersection_area(el.rect) > 16.0 {
                lints.push(UiLint {
                    code: "osk_collision",
                    severity: "error",
                    message: format!(
                        "On-screen keyboard overlaps focused input '{}'",
                        el.meta.label
                    ),
                    element_id: Some(el.id.clone()),
                    rect: osk.rect.intersect(el.rect),
                });
            }
        }
    }

    // 3. Focus occluded or scrolled offscreen.
    if let Some(f) = elements.iter().find(|e| e.meta.focused) {
        if f.occluded {
            lints.push(UiLint {
                code: "focus_occluded",
                severity: "error",
                message: format!(
                    "Focused element {} ('{}') is occluded by an overlay",
                    f.id, f.meta.label
                ),
                element_id: Some(f.id.clone()),
                rect: f.rect,
            });
        }
        if f.visible_ratio < 0.5 {
            lints.push(UiLint {
                code: "focus_offscreen",
                severity: "error",
                message: format!(
                    "Focused element {} ('{}') is mostly offscreen ({:.0}% visible)",
                    f.id,
                    f.meta.label,
                    f.visible_ratio * 100.0
                ),
                element_id: Some(f.id.clone()),
                rect: f.rect,
            });
        }
    }

    // 4. Touch target size and safe-area inset collisions.
    let touch_mode = display.touch || state.mobile_mode;
    let scale = display.scale.max(0.5);
    let has_insets = display.insets.iter().any(|&v| v > 0.5);
    for el in elements {
        if !el.meta.role.is_control() || el.occluded || el.visible_ratio < 0.5 {
            continue;
        }
        if touch_mode {
            let min_dp = el.rect.w.min(el.rect.h) / scale;
            if min_dp < 36.0 {
                lints.push(UiLint {
                    code: "small_touch_target",
                    severity: "warn",
                    message: format!(
                        "{} ('{}') is {:.0}dp (below 36dp touch minimum)",
                        el.id, el.meta.label, min_dp
                    ),
                    element_id: Some(el.id.clone()),
                    rect: el.rect,
                });
            }
        }
        if has_insets
            && el.visible_rect.area() > 0.0
            && el.visible_rect.intersection_area(usable) / el.visible_rect.area() < 0.8
        {
            lints.push(UiLint {
                code: "insets_collision",
                severity: "warn",
                message: format!(
                    "{} ('{}') overlaps device safe-area insets",
                    el.id, el.meta.label
                ),
                element_id: Some(el.id.clone()),
                rect: el.rect,
            });
        }
    }

    // 5. Overlapping sibling interactive controls in the same region (cap at 12 warnings).
    let controls: Vec<&UiElement> = elements
        .iter()
        .filter(|e| e.meta.role.is_control() && !e.occluded && e.visible_ratio >= 0.5)
        .collect();
    let mut overlap_count = 0usize;
    'outer: for i in 0..controls.len() {
        for j in (i + 1)..controls.len() {
            let (a, b) = (controls[i], controls[j]);
            if a.meta.region != b.meta.region {
                continue;
            }
            let inter = a.visible_rect.intersection_area(b.visible_rect);
            let min_area = a.visible_rect.area().min(b.visible_rect.area());
            if min_area > 0.0 && inter / min_area > 0.25 {
                lints.push(UiLint {
                    code: "hit_overlap",
                    severity: "warn",
                    message: format!(
                        "{} ('{}') overlaps {} ('{}')",
                        a.id, a.meta.label, b.id, b.meta.label
                    ),
                    element_id: Some(a.id.clone()),
                    rect: a.visible_rect.intersect(b.visible_rect),
                });
                overlap_count += 1;
                if overlap_count >= 12 {
                    break 'outer;
                }
            }
        }
    }

    // 6. Clipped text and low-contrast text checks (cap each to keep snapshots concise).
    let mut clipped_text_count = 0usize;
    let mut contrast_count = 0usize;
    for t in texts {
        let clip = if t.clip.w > 0.0 && t.clip.h > 0.0 { t.clip.intersect(vp) } else { vp };
        let clipped_x = t.rect.right() > clip.right() + 4.0 || t.rect.x < clip.x - 4.0;
        let clipped_y = t.rect.bottom() > clip.bottom() + 4.0 || t.rect.y < clip.y - 4.0;
        let intentional_ellipsis = t.text.ends_with("..") || t.text.ends_with('\u{2026}');
        if (clipped_x || clipped_y) && !intentional_ellipsis && clipped_text_count < 8 {
            lints.push(UiLint {
                code: "text_clipped",
                severity: "warn",
                message: format!("Text {:?} clipped outside its bounds", truncate(&t.text, 28)),
                element_id: None,
                rect: t.rect,
            });
            clipped_text_count += 1;
        }

        if contrast_count < 6 && t.font_size >= 9.0 && t.rgba[3] >= 180 {
            let (cx, cy) = t.rect.center();
            if let Some(bg) = sample_bg_color(paints, cx, cy, t.z) {
                let ratio = contrast_ratio(t.rgba, bg);
                if ratio < 2.6 {
                    lints.push(UiLint {
                        code: "low_contrast",
                        severity: "warn",
                        message: format!(
                            "Text {:?} has low contrast ({ratio:.1}:1)",
                            truncate(&t.text, 24)
                        ),
                        element_id: None,
                        rect: t.rect,
                    });
                    contrast_count += 1;
                }
            }
        }
    }

    lints
}

fn sample_bg_color(paints: &[UiPaintRect], x: f32, y: f32, before_z: usize) -> Option<[u8; 4]> {
    let mut rgb: Option<[f32; 3]> = None;
    for p in paints {
        if p.z >= before_z {
            break;
        }
        if !p.rect.contains(x, y) || (p.clip.w > 0.0 && !p.clip.contains(x, y)) {
            continue;
        }
        let a = f32::from(p.rgba[3]) / 255.0;
        let src = [f32::from(p.rgba[0]), f32::from(p.rgba[1]), f32::from(p.rgba[2])];
        rgb = Some(match rgb {
            Some(dst) => [
                src[0] * a + dst[0] * (1.0 - a),
                src[1] * a + dst[1] * (1.0 - a),
                src[2] * a + dst[2] * (1.0 - a),
            ],
            None => src,
        });
    }
    rgb.map(|c| [c[0] as u8, c[1] as u8, c[2] as u8, 255])
}

fn rel_luminance(rgba: [u8; 4]) -> f32 {
    let chan = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * chan(rgba[0]) + 0.7152 * chan(rgba[1]) + 0.0722 * chan(rgba[2])
}

fn contrast_ratio(fg: [u8; 4], bg: [u8; 4]) -> f32 {
    let l1 = rel_luminance(fg);
    let l2 = rel_luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push_str("..");
    }
    out
}

fn write_str(row: &mut [char], start: usize, end: usize, text: &str) {
    let limit = end.min(row.len());
    for (i, ch) in text.chars().enumerate() {
        let col = start + i;
        if col >= limit {
            break;
        }
        row[col] = if ch.is_ascii_graphic() || ch == ' ' { ch } else { '?' };
    }
}

fn blend_px(rgba: &mut [u8], w: i32, h: i32, x: i32, y: i32, col: [u8; 4]) {
    if x < 0 || y < 0 || x >= w || y >= h || col[3] == 0 {
        return;
    }
    let idx = ((y * w + x) * 4) as usize;
    let a = u32::from(col[3]);
    let inv = 255 - a;
    rgba[idx] = ((u32::from(col[0]) * a + u32::from(rgba[idx]) * inv) / 255) as u8;
    rgba[idx + 1] = ((u32::from(col[1]) * a + u32::from(rgba[idx + 1]) * inv) / 255) as u8;
    rgba[idx + 2] = ((u32::from(col[2]) * a + u32::from(rgba[idx + 2]) * inv) / 255) as u8;
    rgba[idx + 3] = 255;
}

fn fill_rgba(
    rgba: &mut [u8],
    (w, h): (i32, i32),
    (x, y, rw, rh): (i32, i32, i32, i32),
    col: [u8; 4],
) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + rw).min(w);
    let y1 = (y + rh).min(h);
    for py in y0..y1 {
        for px in x0..x1 {
            blend_px(rgba, w, h, px, py, col);
        }
    }
}

fn stroke_rect(rgba: &mut [u8], w: i32, h: i32, r: InspectRect, thick: i32, col: [u8; 4]) {
    let x = r.x.round() as i32;
    let y = r.y.round() as i32;
    let rw = r.w.round() as i32;
    let rh = r.h.round() as i32;
    if rw <= 0 || rh <= 0 {
        return;
    }
    fill_rgba(rgba, (w, h), (x, y, rw, thick), col);
    fill_rgba(rgba, (w, h), (x, y + rh - thick, rw, thick), col);
    fill_rgba(rgba, (w, h), (x, y, thick, rh), col);
    fill_rgba(rgba, (w, h), (x + rw - thick, y, thick, rh), col);
}

/// 3x5 pixel bitmap font for tiny annotated PNG ref tags (`e12`, `0-9`, `e`).
fn draw_tiny_label(rgba: &mut [u8], w: i32, h: i32, x: i32, y: i32, text: &str, col: [u8; 4]) {
    for (i, ch) in text.bytes().enumerate() {
        let glyph: [u8; 5] = match ch {
            b'0' => [0b111, 0b101, 0b101, 0b101, 0b111],
            b'1' => [0b010, 0b110, 0b010, 0b010, 0b111],
            b'2' => [0b111, 0b001, 0b111, 0b100, 0b111],
            b'3' => [0b111, 0b001, 0b111, 0b001, 0b111],
            b'4' => [0b101, 0b101, 0b111, 0b001, 0b001],
            b'5' => [0b111, 0b100, 0b111, 0b001, 0b111],
            b'6' => [0b111, 0b100, 0b111, 0b101, 0b111],
            b'7' => [0b111, 0b001, 0b001, 0b010, 0b010],
            b'8' => [0b111, 0b101, 0b111, 0b101, 0b111],
            b'9' => [0b111, 0b101, 0b111, 0b001, 0b111],
            b'e' | b'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
            _ => [0b000, 0b010, 0b000, 0b010, 0b000],
        };
        let gx = x + i as i32 * 4;
        for (row, bits) in glyph.iter().enumerate() {
            for col_bit in 0..3 {
                if (bits >> (2 - col_bit)) & 1 != 0 {
                    blend_px(rgba, w, h, gx + col_bit, y + row as i32, col);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_estate_and_dead_zones() {
        let mut rec = UiRecorder::new();
        rec.set_state(UiStateSummary {
            mode: "frontend".into(),
            shell: Some("deck".into()),
            layout: Some("list".into()),
            screen_stack: vec!["home".into()],
            ..UiStateSummary::default()
        });
        rec.push_region(
            UiRegionKind::TopBar,
            "top_bar",
            "Top",
            InspectRect::new(0.0, 0.0, 1280.0, 60.0),
        );
        rec.push_region(
            UiRegionKind::Library,
            "library",
            "Games",
            InspectRect::new(20.0, 80.0, 400.0, 620.0),
        );
        rec.push_element(
            InspectRect::new(30.0, 100.0, 380.0, 48.0),
            InspectRect::new(0.0, 0.0, 1280.0, 720.0),
            UiElementMeta {
                role: UiRole::Row,
                label: "Super Mario Bros.".into(),
                focused: true,
                pad_focusable: true,
                ..UiElementMeta::default()
            },
        );
        let snap = rec.finish((1280, 720), DisplayMetrics::default());
        assert!(snap.real_estate.unused_pct > 40.0);
        assert!(!snap.real_estate.dead_zones.is_empty());
        assert!(snap.real_estate.dead_zones[0].hint.contains("right"));
        let ascii = snap.render_ascii(80, 24);
        assert!(ascii.contains("*@e1*"));
        assert!(ascii.contains("TOP_BAR"));
    }

    #[test]
    fn detects_lints_and_directional_deltas() {
        let mut rec = UiRecorder::new();
        rec.set_state(UiStateSummary {
            mode: "frontend".into(),
            mobile_mode: true,
            screen_stack: vec!["home".into()],
            ..UiStateSummary::default()
        });
        rec.push_region(
            UiRegionKind::SearchBar,
            "search",
            "Search",
            InspectRect::new(10.0, 600.0, 370.0, 46.0),
        );
        rec.push_region(
            UiRegionKind::Osk,
            "osk",
            "Keyboard",
            InspectRect::new(0.0, 620.0, 390.0, 260.0),
        );
        rec.push_element(
            InspectRect::new(20.0, 100.0, 24.0, 24.0),
            InspectRect::new(0.0, 0.0, 390.0, 844.0),
            UiElementMeta {
                role: UiRole::Button,
                label: "Tiny".into(),
                focused: true,
                ..UiElementMeta::default()
            },
        );
        rec.push_element(
            InspectRect::new(200.0, 100.0, 100.0, 48.0),
            InspectRect::new(0.0, 0.0, 390.0, 844.0),
            UiElementMeta {
                role: UiRole::Button,
                label: "Play".into(),
                ..UiElementMeta::default()
            },
        );
        let snap = rec.finish(
            (390, 844),
            DisplayMetrics {
                scale: 1.0,
                insets: [0.0, 44.0, 0.0, 34.0],
                touch: true,
                dark_mode: None,
            },
        );
        let codes: Vec<&str> = snap.lints.iter().map(|l| l.code).collect();
        assert!(codes.contains(&"modal_cutoff"), "expected modal_cutoff: {codes:?}");
        assert!(codes.contains(&"osk_collision"), "expected osk_collision: {codes:?}");
        assert!(codes.contains(&"small_touch_target"), "expected small_touch_target: {codes:?}");

        // Pressing Right when focus stays on Tiny should point out Play as nearby candidate.
        let delta = FocusDelta::compute(&snap, &snap, Some(Button::Right));
        assert_eq!(delta.direction_match, "unchanged");
        assert_eq!(delta.nearby_candidate.as_ref().map(|c| c.1.as_str()), Some("Play"));
    }
}
