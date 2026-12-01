//! What time it is for the player, for cartridges and consoles with a clock.

use jiff::{Zoned, civil::DateTime, tz::Offset};

/// Whole seconds from 1970-01-01 00:00:00 to what the player's clock shows, **without a time zone.**
/// It is what a console's clock would be set to. It jumps when summer time begins and ends, and is
/// 0 when the clock is before 1970.
///
/// Only an app reads it. A core gets it as a setting, so that its runs can be repeated.
#[must_use]
pub fn local_time() -> u64 {
    seconds(Zoned::now().datetime())
}

/// As if the clock were in UTC.
fn seconds(shown: DateTime) -> u64 {
    let time = Offset::UTC.to_timestamp(shown).map_or(0, |time| time.as_second());
    time.try_into().unwrap_or(0)
}

#[cfg(test)]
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
