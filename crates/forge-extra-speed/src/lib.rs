//! Shared CPU and system speed extras for emuforge cores.
//!
//! Provides live-toggleable speed and overclocking controls shared across
//! consoles (`ngemu`, `mdemu`, `snesemu`, `nesemu`, `pcemu`, `gbaemu`,
//! `n64emu`, and others):
//!
//! - [`NoLag`]: injects extra main CPU cycles during VBlank while keeping
//!   active visible scanlines at stock clock speed, and optionally lifts
//!   per-scanline sprite caps.
//! - [`PercentOverclock`]: scales CPU cycle budgets by a percentage from
//!   `100%` (stock) up to `400%`.
//! - [`ScanlineOverclock`] and [`Timing`]: adds extra non-visible scanlines
//!   before or after NMI so games have more frame time without disturbing
//!   active raster timing.
//! - [`CountPerOp`]: configures N64-style R4300i cycles-per-instruction
//!   counter factor (`Auto`, `1`, `2`, `3`, `4`).
//! - [`TurboProfile`] and [`HardwareSpeedProfile`]: resolved cycle and sprite
//!   limits consumed directly by emulator cores.
//!
//! Every mode defaults to stock hardware behavior and acts as a zero-cost
//! no-op unless the player opts in.

#![forbid(unsafe_code)]

/// Default setting key for CPU speed in `settings.txt`, CLI, and libretro options.
pub const SETTING_NAME: &str = "cpu_speed";

/// Default human-readable menu label for CPU speed.
pub const SETTING_LABEL: &str = "CPU Speed";

/// Menu choices for [`NoLag`] (`0` = stock hardware, `1` = No Lag).
pub const NO_LAG_CHOICES: [&str; 2] = ["Accurate", "No Lag"];

/// Menu choices for [`PercentOverclock`].
pub const PERCENT_CHOICES: [&str; 6] = ["100% (Stock)", "125%", "150%", "200%", "300%", "400%"];

/// Menu choices for [`ScanlineOverclock`].
pub const SCANLINE_CHOICES: [&str; 5] = ["Off (Stock)", "Low", "Medium", "High", "Very High"];

/// Menu choices for [`Timing`] (when extra scanlines are inserted).
pub const TIMING_CHOICES: [&str; 2] = ["Before NMI", "After NMI"];

/// Menu choices for [`CountPerOp`] (N64 counter factor).
pub const COUNT_PER_OP_CHOICES: [&str; 5] = ["Auto", "1 (Fastest)", "2 (Stock)", "3", "4"];

/// Live-toggleable No Lag mode.
///
/// When enabled, adds an extra frame's worth of CPU cycles during VBlank while
/// keeping active visible scanlines at exact stock clock speed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum NoLag {
    /// Exact stock hardware timing (default).
    #[default]
    Accurate,
    /// Injects extra VBlank CPU cycles and allows lifting sprite limits.
    NoLag,
}

impl NoLag {
    /// Menu choices matching [`Self::from_index`] and [`Self::to_index`].
    pub const CHOICES: [&str; 2] = NO_LAG_CHOICES;

    /// Converts a menu index into a [`NoLag`] mode (unknown values default to [`Self::Accurate`]).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::NoLag,
            _ => Self::Accurate,
        }
    }

    /// Converts a boolean toggle (`false` = stock, `true` = No Lag) into a [`NoLag`] mode.
    #[inline]
    #[must_use]
    pub const fn from_bool(enabled: bool) -> Self {
        if enabled { Self::NoLag } else { Self::Accurate }
    }

    /// Returns the menu index for this mode (`0` or `1`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::Accurate => 0,
            Self::NoLag => 1,
        }
    }

    /// Returns `true` when set to stock hardware timing.
    #[inline]
    #[must_use]
    pub const fn is_stock(self) -> bool {
        matches!(self, Self::Accurate)
    }

    /// Returns `true` when No Lag mode is enabled.
    #[inline]
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::NoLag)
    }

    /// Returns the extra CPU cycles to inject during VBlank (`0` on stock hardware).
    #[inline]
    #[must_use]
    pub const fn vblank_extra_cycles(self, stock_frame_cycles: u64) -> u64 {
        match self {
            Self::Accurate => 0,
            Self::NoLag => stock_frame_cycles,
        }
    }
}

/// Percentage-based CPU overclock setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PercentOverclock {
    /// 100% stock hardware clock (default).
    #[default]
    Stock100,
    /// 125% clock speed.
    Pct125,
    /// 150% clock speed.
    Pct150,
    /// 200% clock speed.
    Pct200,
    /// 300% clock speed.
    Pct300,
    /// 400% clock speed.
    Pct400,
}

impl PercentOverclock {
    /// Menu choices matching [`Self::from_index`] and [`Self::to_index`].
    pub const CHOICES: [&str; 6] = PERCENT_CHOICES;

    /// Converts a menu index into a [`PercentOverclock`] (unknown values default to stock).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Pct125,
            2 => Self::Pct150,
            3 => Self::Pct200,
            4 => Self::Pct300,
            5 => Self::Pct400,
            _ => Self::Stock100,
        }
    }

    /// Returns the menu index for this setting (`0..=5`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::Stock100 => 0,
            Self::Pct125 => 1,
            Self::Pct150 => 2,
            Self::Pct200 => 3,
            Self::Pct300 => 4,
            Self::Pct400 => 5,
        }
    }

    /// Returns the percentage multiplier (`100`, `125`, `150`, `200`, `300`, or `400`).
    #[inline]
    #[must_use]
    pub const fn percent(self) -> u32 {
        match self {
            Self::Stock100 => 100,
            Self::Pct125 => 125,
            Self::Pct150 => 150,
            Self::Pct200 => 200,
            Self::Pct300 => 300,
            Self::Pct400 => 400,
        }
    }

    /// Returns `true` when set to `100%` stock hardware speed.
    #[inline]
    #[must_use]
    pub const fn is_stock(self) -> bool {
        matches!(self, Self::Stock100)
    }

    /// Scales a stock cycle count by the selected percentage.
    ///
    /// Returns `stock` directly when set to [`Self::Stock100`], and saturates
    /// at [`u64::MAX`] on overflow.
    #[inline]
    #[must_use]
    pub const fn scale_cycles(self, stock: u64) -> u64 {
        if self.is_stock() {
            return stock;
        }
        let scaled = (stock as u128 * self.percent() as u128) / 100;
        if scaled > u64::MAX as u128 { u64::MAX } else { scaled as u64 }
    }

    /// Returns only the additional cycles above `stock_frame_cycles` (`0` when stock).
    ///
    /// Useful for cores that prefer injecting overclock headroom during VBlank
    /// rather than scaling every active scanline.
    #[inline]
    #[must_use]
    pub const fn extra_vblank_cycles(self, stock_frame_cycles: u64) -> u64 {
        if self.is_stock() {
            return 0;
        }
        self.scale_cycles(stock_frame_cycles).saturating_sub(stock_frame_cycles)
    }
}

/// Extra non-visible scanlines added per frame to reduce slowdown without
/// changing active visible scanline timing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ScanlineOverclock {
    /// No extra scanlines (stock hardware, default).
    #[default]
    Off,
    /// Low overclock (+50 extra scanlines per frame).
    Low,
    /// Medium overclock (+100 extra scanlines per frame).
    Medium,
    /// High overclock (+200 extra scanlines per frame).
    High,
    /// Very high overclock (+400 extra scanlines per frame).
    VeryHigh,
}

impl ScanlineOverclock {
    /// Menu choices matching [`Self::from_index`] and [`Self::to_index`].
    pub const CHOICES: [&str; 5] = SCANLINE_CHOICES;

    /// Converts a menu index into a [`ScanlineOverclock`] (unknown values default to [`Self::Off`]).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Low,
            2 => Self::Medium,
            3 => Self::High,
            4 => Self::VeryHigh,
            _ => Self::Off,
        }
    }

    /// Returns the menu index for this setting (`0..=4`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Low => 1,
            Self::Medium => 2,
            Self::High => 3,
            Self::VeryHigh => 4,
        }
    }

    /// Returns `true` when scanline overclocking is disabled (stock hardware).
    #[inline]
    #[must_use]
    pub const fn is_stock(self) -> bool {
        matches!(self, Self::Off)
    }

    /// Returns the number of extra non-visible scanlines to insert per frame.
    #[inline]
    #[must_use]
    pub const fn extra_scanlines(self) -> u16 {
        match self {
            Self::Off => 0,
            Self::Low => 50,
            Self::Medium => 100,
            Self::High => 200,
            Self::VeryHigh => 400,
        }
    }

    /// Returns the extra CPU cycles represented by [`Self::extra_scanlines`].
    #[inline]
    #[must_use]
    pub const fn extra_cycles(self, cycles_per_line: u64) -> u64 {
        if self.is_stock() {
            return 0;
        }
        (self.extra_scanlines() as u64).saturating_mul(cycles_per_line)
    }
}

/// Where extra scanlines from [`ScanlineOverclock`] are inserted relative to NMI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Timing {
    /// Insert extra scanlines before NMI fires (default; safest for most games).
    #[default]
    BeforeNmi,
    /// Insert extra scanlines after NMI completes (before active rendering resumes).
    AfterNmi,
}

impl Timing {
    /// Menu choices matching [`Self::from_index`] and [`Self::to_index`].
    pub const CHOICES: [&str; 2] = TIMING_CHOICES;

    /// Converts a menu index into a [`Timing`] (unknown values default to [`Self::BeforeNmi`]).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::AfterNmi,
            _ => Self::BeforeNmi,
        }
    }

    /// Returns the menu index for this timing (`0` or `1`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::BeforeNmi => 0,
            Self::AfterNmi => 1,
        }
    }
}

/// N64-style counter factor (cycles per instruction, `CountPerOp`).
///
/// Lower values execute more CPU instructions per VI refresh (faster CPU, less
/// slowdown); `2` is the standard stock R4300i default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CountPerOp {
    /// Use the core or per-game default (default).
    #[default]
    Auto,
    /// 1 cycle per op (fastest, 2x effective throughput vs stock `2`).
    One,
    /// 2 cycles per op (stock N64 default).
    Two,
    /// 3 cycles per op (underclock).
    Three,
    /// 4 cycles per op (heavy underclock).
    Four,
}

impl CountPerOp {
    /// Menu choices matching [`Self::from_index`] and [`Self::to_index`].
    pub const CHOICES: [&str; 5] = COUNT_PER_OP_CHOICES;

    /// Converts a menu index into a [`CountPerOp`] (unknown values default to [`Self::Auto`]).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::One,
            2 => Self::Two,
            3 => Self::Three,
            4 => Self::Four,
            _ => Self::Auto,
        }
    }

    /// Returns the menu index for this setting (`0..=4`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::One => 1,
            Self::Two => 2,
            Self::Three => 3,
            Self::Four => 4,
        }
    }

    /// Returns the explicit counter factor, or `None` when set to [`Self::Auto`].
    #[inline]
    #[must_use]
    pub const fn value(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::One => Some(1),
            Self::Two => Some(2),
            Self::Three => Some(3),
            Self::Four => Some(4),
        }
    }

    /// Resolves the active counter factor, falling back to `default_stock` when [`Self::Auto`].
    #[inline]
    #[must_use]
    pub const fn resolve(self, default_stock: u32) -> u32 {
        match self.value() {
            Some(v) => v,
            None => default_stock,
        }
    }

    /// Returns `true` when set to [`Self::Auto`] (no user override).
    #[inline]
    #[must_use]
    pub const fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    /// Returns `true` when set to stock N64 behavior (`Auto` or `2`).
    #[inline]
    #[must_use]
    pub const fn is_stock(self) -> bool {
        matches!(self, Self::Auto | Self::Two)
    }
}

/// Resolved hardware limits for 68000-based No Lag profiles (matching `ngemu`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurboProfile {
    /// Main 68000 CPU cycles per active scanline (e.g. `768` at stock 12 MHz on Neo Geo).
    pub m68k_cycles_per_line: u64,
    /// Extra main CPU cycles injected during VBlank (`0` on stock hardware).
    pub extra_vblank_cycles: u64,
    /// Maximum sprites per scanline to apply.
    pub max_sprites_per_line: usize,
}

impl TurboProfile {
    /// Resolves a [`TurboProfile`] from a [`NoLag`] mode and stock hardware constants.
    #[inline]
    #[must_use]
    pub const fn from_no_lag(
        mode: NoLag,
        stock_cycles_per_line: u64,
        stock_cycles_per_frame: u64,
        stock_sprites_per_line: usize,
        max_sprites: usize,
    ) -> Self {
        let generic = HardwareSpeedProfile::from_no_lag(
            mode,
            stock_cycles_per_line,
            stock_cycles_per_frame,
            stock_sprites_per_line,
            max_sprites,
        );
        Self {
            m68k_cycles_per_line: generic.cycles_per_line,
            extra_vblank_cycles: generic.extra_vblank_cycles,
            max_sprites_per_line: generic.max_sprites_per_line,
        }
    }

    /// Converts this 68000 profile into a generic [`HardwareSpeedProfile`].
    #[inline]
    #[must_use]
    pub const fn into_hardware_profile(self) -> HardwareSpeedProfile {
        HardwareSpeedProfile {
            cycles_per_line: self.m68k_cycles_per_line,
            extra_vblank_cycles: self.extra_vblank_cycles,
            max_sprites_per_line: self.max_sprites_per_line,
        }
    }
}

impl From<HardwareSpeedProfile> for TurboProfile {
    #[inline]
    fn from(p: HardwareSpeedProfile) -> Self {
        Self {
            m68k_cycles_per_line: p.cycles_per_line,
            extra_vblank_cycles: p.extra_vblank_cycles,
            max_sprites_per_line: p.max_sprites_per_line,
        }
    }
}

impl From<TurboProfile> for HardwareSpeedProfile {
    #[inline]
    fn from(p: TurboProfile) -> Self {
        p.into_hardware_profile()
    }
}

/// Generic resolved hardware speed limits usable by any console core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareSpeedProfile {
    /// Main CPU cycles per active scanline.
    pub cycles_per_line: u64,
    /// Extra main CPU cycles injected during VBlank (`0` on stock hardware).
    pub extra_vblank_cycles: u64,
    /// Maximum sprites per scanline to apply.
    pub max_sprites_per_line: usize,
}

impl HardwareSpeedProfile {
    /// Constructs an exact stock hardware profile with zero extra VBlank cycles.
    #[inline]
    #[must_use]
    pub const fn stock(cycles_per_line: u64, sprites_per_line: usize) -> Self {
        Self { cycles_per_line, extra_vblank_cycles: 0, max_sprites_per_line: sprites_per_line }
    }

    /// Resolves a profile for [`NoLag`] mode.
    ///
    /// Keeps active scanlines at `stock_cycles_per_line`, injects
    /// `stock_cycles_per_frame` extra cycles during VBlank when enabled, and
    /// raises `max_sprites_per_line` from `stock_sprites_per_line` to
    /// `max_sprites`.
    #[inline]
    #[must_use]
    pub const fn from_no_lag(
        mode: NoLag,
        stock_cycles_per_line: u64,
        stock_cycles_per_frame: u64,
        stock_sprites_per_line: usize,
        max_sprites: usize,
    ) -> Self {
        match mode {
            NoLag::Accurate => Self::stock(stock_cycles_per_line, stock_sprites_per_line),
            NoLag::NoLag => Self {
                cycles_per_line: stock_cycles_per_line,
                extra_vblank_cycles: stock_cycles_per_frame,
                max_sprites_per_line: max_sprites,
            },
        }
    }

    /// Resolves a profile for [`PercentOverclock`].
    ///
    /// Scales `cycles_per_line` directly when `vblank_only` is `false`, or
    /// keeps active scanlines at stock speed and places the additional cycles
    /// in `extra_vblank_cycles` when `vblank_only` is `true`.
    #[inline]
    #[must_use]
    pub const fn from_percent(
        overclock: PercentOverclock,
        stock_cycles_per_line: u64,
        stock_cycles_per_frame: u64,
        stock_sprites_per_line: usize,
        vblank_only: bool,
    ) -> Self {
        if overclock.is_stock() {
            return Self::stock(stock_cycles_per_line, stock_sprites_per_line);
        }
        if vblank_only {
            Self {
                cycles_per_line: stock_cycles_per_line,
                extra_vblank_cycles: overclock.extra_vblank_cycles(stock_cycles_per_frame),
                max_sprites_per_line: stock_sprites_per_line,
            }
        } else {
            Self {
                cycles_per_line: overclock.scale_cycles(stock_cycles_per_line),
                extra_vblank_cycles: 0,
                max_sprites_per_line: stock_sprites_per_line,
            }
        }
    }

    /// Resolves a profile for [`ScanlineOverclock`].
    ///
    /// Keeps active scanlines at `stock_cycles_per_line` and converts extra
    /// scanlines into `extra_vblank_cycles`.
    #[inline]
    #[must_use]
    pub const fn from_scanlines(
        overclock: ScanlineOverclock,
        stock_cycles_per_line: u64,
        stock_sprites_per_line: usize,
    ) -> Self {
        Self {
            cycles_per_line: stock_cycles_per_line,
            extra_vblank_cycles: overclock.extra_cycles(stock_cycles_per_line),
            max_sprites_per_line: stock_sprites_per_line,
        }
    }
}

/// Convenience helper matching `ngemu/extras/turbo`'s signature using a boolean flag.
#[inline]
#[must_use]
pub const fn profile(
    no_lag: bool,
    stock_cycles_per_line: u64,
    stock_cycles_per_frame: u64,
    stock_sprites_per_line: usize,
    max_sprites: usize,
) -> TurboProfile {
    TurboProfile::from_no_lag(
        NoLag::from_bool(no_lag),
        stock_cycles_per_line,
        stock_cycles_per_frame,
        stock_sprites_per_line,
        max_sprites,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_lag_stock_returns_zero_extra_cycles() {
        let mode = NoLag::default();
        assert_eq!(mode, NoLag::Accurate);
        assert!(mode.is_stock());
        assert!(!mode.is_enabled());
        assert_eq!(mode.vblank_extra_cycles(202_752), 0);
        assert_eq!(NoLag::from_index(0), NoLag::Accurate);
        assert_eq!(NoLag::from_index(99), NoLag::Accurate);
        assert_eq!(NoLag::Accurate.to_index(), 0);
    }

    #[test]
    fn no_lag_enabled_injects_full_frame_cycles() {
        let mode = NoLag::from_index(1);
        assert_eq!(mode, NoLag::NoLag);
        assert!(!mode.is_stock());
        assert!(mode.is_enabled());
        assert_eq!(mode.vblank_extra_cycles(202_752), 202_752);
        assert_eq!(mode.to_index(), 1);
    }

    #[test]
    fn turbo_profile_matches_ngemu_stock_and_no_lag() {
        let stock = profile(false, 768, 202_752, 96, 381);
        assert_eq!(stock.m68k_cycles_per_line, 768);
        assert_eq!(stock.extra_vblank_cycles, 0);
        assert_eq!(stock.max_sprites_per_line, 96);

        let turbo = profile(true, 768, 202_752, 96, 381);
        assert_eq!(turbo.m68k_cycles_per_line, 768);
        assert_eq!(turbo.extra_vblank_cycles, 202_752);
        assert_eq!(turbo.max_sprites_per_line, 381);

        let generic: HardwareSpeedProfile = turbo.into();
        assert_eq!(generic.cycles_per_line, 768);
        assert_eq!(generic.extra_vblank_cycles, 202_752);
        assert_eq!(generic.max_sprites_per_line, 381);
        assert_eq!(TurboProfile::from(generic), turbo);
    }

    #[test]
    fn percent_overclock_stock_is_exact_identity() {
        let stock = PercentOverclock::default();
        assert!(stock.is_stock());
        assert_eq!(stock.percent(), 100);
        assert_eq!(stock.scale_cycles(0), 0);
        assert_eq!(stock.scale_cycles(1), 1);
        assert_eq!(stock.scale_cycles(123_456_789), 123_456_789);
        assert_eq!(stock.scale_cycles(u64::MAX), u64::MAX);
        assert_eq!(stock.extra_vblank_cycles(202_752), 0);
    }

    #[test]
    fn percent_overclock_scales_accurately_and_saturates() {
        assert_eq!(PercentOverclock::Pct125.scale_cycles(400), 500);
        assert_eq!(PercentOverclock::Pct150.scale_cycles(400), 600);
        assert_eq!(PercentOverclock::Pct200.scale_cycles(400), 800);
        assert_eq!(PercentOverclock::Pct300.scale_cycles(400), 1200);
        assert_eq!(PercentOverclock::Pct400.scale_cycles(400), 1600);
        assert_eq!(PercentOverclock::Pct400.scale_cycles(u64::MAX), u64::MAX);
        assert_eq!(PercentOverclock::Pct150.extra_vblank_cycles(1000), 500);

        for i in 0..PERCENT_CHOICES.len() {
            assert_eq!(PercentOverclock::from_index(i).to_index(), i);
        }
        assert_eq!(PercentOverclock::from_index(99), PercentOverclock::Stock100);
    }

    #[test]
    fn scanline_overclock_and_timing() {
        assert!(ScanlineOverclock::default().is_stock());
        assert_eq!(ScanlineOverclock::Off.extra_scanlines(), 0);
        assert_eq!(ScanlineOverclock::Off.extra_cycles(488), 0);
        assert_eq!(ScanlineOverclock::Low.extra_scanlines(), 50);
        assert_eq!(ScanlineOverclock::Medium.extra_scanlines(), 100);
        assert_eq!(ScanlineOverclock::High.extra_scanlines(), 200);
        assert_eq!(ScanlineOverclock::VeryHigh.extra_scanlines(), 400);
        assert_eq!(ScanlineOverclock::Medium.extra_cycles(455), 45_500);

        for i in 0..SCANLINE_CHOICES.len() {
            assert_eq!(ScanlineOverclock::from_index(i).to_index(), i);
        }

        assert_eq!(Timing::default(), Timing::BeforeNmi);
        assert_eq!(Timing::from_index(0), Timing::BeforeNmi);
        assert_eq!(Timing::from_index(1), Timing::AfterNmi);
        assert_eq!(Timing::from_index(42), Timing::BeforeNmi);
        assert_eq!(Timing::AfterNmi.to_index(), 1);
    }

    #[test]
    fn count_per_op_values_and_defaults() {
        assert_eq!(CountPerOp::default(), CountPerOp::Auto);
        assert!(CountPerOp::Auto.is_auto());
        assert!(CountPerOp::Auto.is_stock());
        assert_eq!(CountPerOp::Auto.value(), None);
        assert_eq!(CountPerOp::Auto.resolve(2), 2);

        assert_eq!(CountPerOp::One.value(), Some(1));
        assert!(!CountPerOp::One.is_stock());
        assert_eq!(CountPerOp::Two.value(), Some(2));
        assert!(CountPerOp::Two.is_stock());
        assert_eq!(CountPerOp::Three.value(), Some(3));
        assert_eq!(CountPerOp::Four.value(), Some(4));

        for i in 0..COUNT_PER_OP_CHOICES.len() {
            assert_eq!(CountPerOp::from_index(i).to_index(), i);
        }
    }

    #[test]
    fn hardware_speed_profile_builders() {
        let stock =
            HardwareSpeedProfile::from_percent(PercentOverclock::Stock100, 488, 127_856, 20, false);
        assert_eq!(stock, HardwareSpeedProfile::stock(488, 20));

        let inline_200 =
            HardwareSpeedProfile::from_percent(PercentOverclock::Pct200, 488, 127_856, 20, false);
        assert_eq!(inline_200.cycles_per_line, 976);
        assert_eq!(inline_200.extra_vblank_cycles, 0);
        assert_eq!(inline_200.max_sprites_per_line, 20);

        let vblank_200 =
            HardwareSpeedProfile::from_percent(PercentOverclock::Pct200, 488, 127_856, 20, true);
        assert_eq!(vblank_200.cycles_per_line, 488);
        assert_eq!(vblank_200.extra_vblank_cycles, 127_856);

        let scan_off = HardwareSpeedProfile::from_scanlines(ScanlineOverclock::Off, 114, 8);
        assert_eq!(scan_off.extra_vblank_cycles, 0);
        assert_eq!(scan_off.cycles_per_line, 114);

        let scan_low = HardwareSpeedProfile::from_scanlines(ScanlineOverclock::Low, 114, 8);
        assert_eq!(scan_low.cycles_per_line, 114);
        assert_eq!(scan_low.extra_vblank_cycles, 5_700);
    }
}
