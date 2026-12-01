//! What time it is for the player, for cartridges and consoles with a clock.

use chrono::{Local, NaiveDateTime};

/// Whole seconds from 1970-01-01 00:00:00 to what the player's clock shows, **without a time zone.**
/// It is what a console's clock would be set to. It jumps when summer time begins and ends, and is
/// 0 when the clock is before 1970.
///
/// Only an app reads it. A core gets it as a setting, so that its runs can be repeated.
#[must_use]
pub fn local_time() -> u64 {
    seconds(Local::now().naive_local())
}

fn seconds(time: NaiveDateTime) -> u64 {
    time.and_utc().timestamp().try_into().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, NaiveDate, TimeZone};

    use super::*;

    #[test]
    fn the_time_is_what_the_clock_shows() {
        let shown = |y, h| NaiveDate::from_ymd_opt(y, 1, 1).unwrap().and_hms_opt(h, 0, 5).unwrap();
        assert_eq!(seconds(shown(1970, 1)), 3605);
        assert_eq!(seconds(shown(2000, 0)), 946_684_805);
        assert_eq!(seconds(shown(1969, 0)), 0);
        // It is the same wherever the clock shows it.
        for hours in [-11, 0, 9] {
            let zone = FixedOffset::east_opt(hours * 3600).unwrap();
            let time = zone.from_local_datetime(&shown(2000, 0)).unwrap();
            assert_eq!(seconds(time.naive_local()), 946_684_805);
        }
        assert!(local_time() > 1_600_000_000);
    }
}
