//! What time it is for the player, for cartridges and consoles with a clock.

#[cfg(not(target_family = "wasm"))]
use jiff::{Zoned, civil::DateTime, tz::Offset};
#[cfg(target_family = "wasm")]
use std::ops::{Add, AddAssign, Sub, SubAssign};
#[cfg(target_family = "wasm")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_family = "wasm")]
use std::time::Duration;

/// Default wall-clock time on WebAssembly when the host has not set one: 2000-01-01 00:00:00.
#[cfg(target_family = "wasm")]
static WASM_LOCAL_TIME: AtomicU64 = AtomicU64::new(946_684_800);

/// Default UTC epoch time in seconds on WebAssembly when the host has not set one.
#[cfg(target_family = "wasm")]
static WASM_UNIX_SECS: AtomicU64 = AtomicU64::new(946_684_800);

/// Monotonic clock in microseconds on WebAssembly, updated by the host (e.g. `performance.now()`).
#[cfg(target_family = "wasm")]
static WASM_NOW_US: AtomicU64 = AtomicU64::new(0);

/// Sets the local clock time (seconds since 1970-01-01 00:00:00, without a time zone) on
/// WebAssembly, where there is no host clock API in `std`.
#[cfg(target_family = "wasm")]
pub fn set_local_time(seconds: u64) {
    WASM_LOCAL_TIME.store(seconds, Ordering::Relaxed);
}

/// Sets the UTC Unix timestamp in whole seconds on WebAssembly.
#[cfg(target_family = "wasm")]
pub fn set_unix_secs(seconds: u64) {
    WASM_UNIX_SECS.store(seconds, Ordering::Relaxed);
}

/// Returns the current UTC Unix timestamp in whole seconds.
#[must_use]
pub fn unix_secs() -> u64 {
    #[cfg(not(target_family = "wasm"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
    #[cfg(target_family = "wasm")]
    {
        WASM_UNIX_SECS.load(Ordering::Relaxed)
    }
}

/// Updates the monotonic clock on WebAssembly from a millisecond timestamp such as
/// `performance.now()`. Values never move backwards.
#[cfg(target_family = "wasm")]
pub fn set_now_ms(ms: f64) {
    if !ms.is_finite() || ms < 0.0 {
        return;
    }
    let us = (ms * 1000.0) as u64;
    let _ = WASM_NOW_US.fetch_max(us, Ordering::Relaxed);
}

/// Monotonic instant used for animations, debouncing, and idle wake deadlines.
#[cfg(not(target_family = "wasm"))]
pub use std::time::Instant;

/// Monotonic instant backed by host-provided microseconds on WebAssembly (`std::time::Instant`
/// panics on `wasm32-unknown-unknown`).
#[cfg(target_family = "wasm")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(u64);

#[cfg(target_family = "wasm")]
impl Instant {
    /// Returns the current monotonic instant from [`set_now_ms`].
    #[must_use]
    pub fn now() -> Self {
        Self(WASM_NOW_US.load(Ordering::Relaxed))
    }

    /// Returns the duration elapsed since `earlier`, saturating at zero if `earlier` is later.
    #[must_use]
    pub fn duration_since(self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }

    /// Returns the duration elapsed since `earlier`, saturating at zero if `earlier` is later.
    #[must_use]
    pub fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_micros(self.0.saturating_sub(earlier.0))
    }

    /// Returns the duration elapsed since this instant was created.
    #[must_use]
    pub fn elapsed(self) -> Duration {
        Self::now().saturating_duration_since(self)
    }

    /// Returns `Some(t)` where `t` is `self + duration`, or `None` on overflow.
    #[must_use]
    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        let us = u64::try_from(duration.as_micros()).ok()?;
        self.0.checked_add(us).map(Self)
    }

    /// Returns `Some(t)` where `t` is `self - duration`, or `None` on underflow.
    #[must_use]
    pub fn checked_sub(self, duration: Duration) -> Option<Self> {
        let us = u64::try_from(duration.as_micros()).ok()?;
        self.0.checked_sub(us).map(Self)
    }

    /// Returns the duration between `self` and `earlier`, or `None` if `earlier > self`.
    #[must_use]
    pub fn checked_duration_since(self, earlier: Self) -> Option<Duration> {
        self.0.checked_sub(earlier.0).map(Duration::from_micros)
    }
}

#[cfg(target_family = "wasm")]
impl Add<Duration> for Instant {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self {
        let us = u64::try_from(rhs.as_micros()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(us))
    }
}

#[cfg(target_family = "wasm")]
impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, rhs: Duration) {
        *self = *self + rhs;
    }
}

#[cfg(target_family = "wasm")]
impl Sub<Duration> for Instant {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self {
        let us = u64::try_from(rhs.as_micros()).unwrap_or(u64::MAX);
        Self(self.0.saturating_sub(us))
    }
}

#[cfg(target_family = "wasm")]
impl SubAssign<Duration> for Instant {
    fn sub_assign(&mut self, rhs: Duration) {
        *self = *self - rhs;
    }
}

#[cfg(target_family = "wasm")]
impl Sub<Instant> for Instant {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Duration {
        self.saturating_duration_since(rhs)
    }
}

/// Whole seconds from 1970-01-01 00:00:00 to what the player's clock shows, **without a time zone.**
/// It is what a console's clock would be set to. It jumps when summer time begins and ends, and is
/// 0 when the clock is before 1970.
///
/// Only an app reads it. A core gets it as a setting, so that its runs can be repeated.
#[must_use]
pub fn local_time() -> u64 {
    #[cfg(not(target_family = "wasm"))]
    {
        seconds(Zoned::now().datetime())
    }
    #[cfg(target_family = "wasm")]
    {
        WASM_LOCAL_TIME.load(Ordering::Relaxed)
    }
}

/// As if the clock were in UTC.
#[cfg(not(target_family = "wasm"))]
fn seconds(shown: DateTime) -> u64 {
    let time = Offset::UTC.to_timestamp(shown).map_or(0, |time| time.as_second());
    time.try_into().unwrap_or(0)
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use jiff::civil::date;
    use jiff::tz::{Offset, TimeZone};

    use super::*;

    #[test]
    fn the_time_is_what_the_clock_shows() {
        let shown = |year, hour| date(year, 1, 1).at(hour, 0, 5, 999_999_999);
        assert_eq!(seconds(shown(1970, 1)), 3605);
        assert_eq!(seconds(shown(2000, 0)), 946_684_805);
        assert_eq!(seconds(shown(1969, 0)), 0);
        // It is the same wherever the clock shows it.
        for hours in [-11, 0, 9] {
            let zone = TimeZone::fixed(Offset::constant(hours));
            let time = shown(2000, 0).to_zoned(zone).unwrap();
            assert_eq!(seconds(time.datetime()), 946_684_805);
        }
        assert!(local_time() > 1_600_000_000);
    }

    /// What the computer's own `date` shows, on systems that have it.
    #[test]
    #[cfg(unix)]
    fn the_time_zone_is_the_computers() {
        let shown = std::process::Command::new("date").arg("+%Y %m %d %H %M %S").output().unwrap();
        let shown = String::from_utf8(shown.stdout).unwrap();
        let parts: Vec<i16> = shown.split_whitespace().map(|part| part.parse().unwrap()).collect();
        let [year, month, day, hour, minute, second] = parts[..] else { panic!("{shown}") };
        let shown =
            date(year, month as i8, day as i8).at(hour as i8, minute as i8, second as i8, 0);
        assert!(local_time().abs_diff(seconds(shown)) <= 2, "{shown}");
    }
}
