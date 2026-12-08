//! What time it is for the player, for cartridges and consoles with a clock.

#[cfg(not(target_family = "wasm"))]
use jiff::{Zoned, civil::DateTime, tz::Offset};
#[cfg(target_family = "wasm")]
use std::sync::atomic::{AtomicU64, Ordering};

/// Default wall-clock time on WebAssembly when the host has not set one: 2000-01-01 00:00:00.
#[cfg(target_family = "wasm")]
static WASM_LOCAL_TIME: AtomicU64 = AtomicU64::new(946_684_800);

/// Sets the local clock time (seconds since 1970-01-01 00:00:00, without a time zone) on
/// WebAssembly, where there is no host clock API in `std`.
#[cfg(target_family = "wasm")]
pub fn set_local_time(seconds: u64) {
    WASM_LOCAL_TIME.store(seconds, Ordering::Relaxed);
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
