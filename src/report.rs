//! The words results are told in: stages, outcomes and causes.
//!
//! Whether a title can be played is for players to say, and is no stage.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// How far a title got, in order.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    /// No picture.
    Nothing,
    /// It shows a picture. An unattended run says more only when it measured that.
    Picture,
    /// Input changes the picture, as measured ([`Control::proven`]). Nobody has to look. Or a
    /// person who played it says so.
    Responds,
    /// Its game was reached: the measurement, and an agent's or a person's
    /// word that what it was made on is the game and not a menu. Or a person
    /// who played it says so.
    InGame,
    /// It was run to its end: by a movie whose ending an agent or a person saw, or by a person
    /// who played it. It can still have faults.
    Playable,
}

impl Stage {
    /// Every stage, in order.
    pub const ALL: [Self; 5] =
        [Self::Nothing, Self::Picture, Self::Responds, Self::InGame, Self::Playable];

    /// The name used in reports and on the command line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Nothing => "nothing",
            Self::Picture => "picture",
            Self::Responds => "responds",
            Self::InGame => "in-game",
            Self::Playable => "playable",
        }
    }
}

/// How a session ended.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The title was still running when the session was ended.
    Running,
    /// The title asked for another executable, which the emulator does not
    /// support.
    Relaunched,
    /// The title ended by itself.
    Exited,
    /// The emulator stopped the title and said why.
    Fatal,
    /// The title could not be started.
    BootError,
    /// The emulator's process failed.
    Crashed,
    /// The emulator's process did not end and was killed.
    Hung,
}

impl Outcome {
    /// Every outcome.
    pub const ALL: [Self; 7] = [
        Self::Running,
        Self::Relaunched,
        Self::Exited,
        Self::Fatal,
        Self::BootError,
        Self::Crashed,
        Self::Hung,
    ];

    /// The name used in reports and on the command line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Relaunched => "relaunched",
            Self::Exited => "exited",
            Self::Fatal => "fatal",
            Self::BootError => "boot-error",
            Self::Crashed => "crashed",
            Self::Hung => "hung",
        }
    }
}

/// Who drove a session, or vouches for what it reached.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Who {
    /// A fixed pattern of presses, with nobody looking.
    Unattended,
    /// An AI agent.
    Agent,
    /// A person.
    Person,
}

impl Who {
    /// The name used in reports and on the command line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unattended => "unattended",
            Self::Agent => "agent",
            Self::Person => "person",
        }
    }
}

/// Control characters, and the ones that reorder or hide text.
pub(crate) fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

pub(crate) fn is_date(s: &str) -> bool {
    let shape = s.len() == 10
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    let part = |range: std::ops::Range<usize>| s[range].parse::<u32>().unwrap_or(0);
    shape && (1..=12).contains(&part(5..7)) && (1..=31).contains(&part(8..10))
}

/// Whether it is a time of a day, as `HH:MM:SS`.
pub(crate) fn is_time(s: &str) -> bool {
    let shape = s.len() == 8
        && s.bytes()
            .enumerate()
            .all(|(i, b)| if i == 2 || i == 5 { b == b':' } else { b.is_ascii_digit() });
    shape && s[..2] < *"24" && s[3..5] < *"60" && s[6..] < *"60"
}

/// A failure's text made the same for the same cause, and safe to publish:
/// its first line, with every number replaced by `#`, and cut where a host
/// path could begin. Applying it again changes nothing.
#[must_use]
pub fn signature(text: &str) -> String {
    let line = text.lines().next().unwrap_or("");
    let end = [line.find('/'), line.find('\\')].into_iter().flatten().min().unwrap_or(line.len());
    let mut out = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let digits = word.trim_start_matches("0x");
        let number = !digits.is_empty()
            && digits.bytes().any(|b| b.is_ascii_digit())
            && digits.bytes().all(|b| b.is_ascii_hexdigit());
        out.push_str(if number { "#" } else { word });
        word.clear();
    };
    for c in line[..end].chars().filter(|c| !hidden(*c)) {
        if c.is_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out.trim().chars().take(120).collect::<String>().trim_end().to_owned()
}

/// Today's date, UTC, as reports write it.
#[must_use]
pub fn today() -> String {
    now().0
}

/// Today's date as [`today`] has it, and the time (`HH:MM:SS`), both UTC and of the same moment.
#[must_use]
pub fn now() -> (String, String) {
    moment(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// The date and the time, `secs` seconds after 1970 began.
fn moment(secs: u64) -> (String, String) {
    let time = secs % 86_400;
    let time = format!("{:02}:{:02}:{:02}", time / 3600, time / 60 % 60, time % 60);
    (date_of_day(secs / 86_400), time)
}

/// The date `days` after 1970-01-01, counted in years that start in March,
/// so a leap day is a year's last.
fn date_of_day(days: u64) -> String {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{:02}", doy - (153 * mp + 2) / 5 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_is_the_same_for_the_same_cause_and_holds_no_path() {
        let a = signature("seh: unhandled exception c0000005 at 00012345 (eax 1)\nmore");
        assert_eq!(a, signature("seh: unhandled exception c0000005 at 000abcd1 (eax 22)"));
        assert_eq!(a, "seh: unhandled exception # at # (eax #)");
        for text in ["cannot open /home/me/My Games/x.cci: no", "in C:\\Users\\me\\My Games"] {
            let s = signature(text);
            assert!(!s.contains("me") && !s.contains("Games"), "{s}");
            assert_eq!(signature(&s), s);
        }
        let long = signature(&"word ".repeat(100));
        assert_eq!(signature(&long), long);
    }

    #[test]
    fn a_moment_has_its_day_and_its_time() {
        let at = |secs| {
            let (date, time) = moment(secs);
            format!("{date} {time}")
        };
        assert_eq!(at(0), "1970-01-01 00:00:00");
        assert_eq!(at(86_399), "1970-01-01 23:59:59");
        assert_eq!(at(86_400 + 3_661), "1970-01-02 01:01:01");
    }

    #[test]
    fn days_become_dates_across_leap_years() {
        for (day, date) in [(0, "1970-01-01"), (11_016, "2000-02-29"), (11_017, "2000-03-01")] {
            assert_eq!(date_of_day(day), date);
        }
        assert!((0..60_000).all(|day| is_date(&date_of_day(day))));
        assert!((0..60_000).all(|day| date_of_day(day) < date_of_day(day + 1)));
    }

    #[test]
    fn names_are_the_ones_reports_are_written_with() {
        let json = |v: serde_json::Result<String>| v.unwrap().trim_matches('"').to_owned();
        for stage in Stage::ALL {
            assert_eq!(json(serde_json::to_string(&stage)), stage.name());
        }
        for outcome in Outcome::ALL {
            assert_eq!(json(serde_json::to_string(&outcome)), outcome.name());
        }
        for who in [Who::Unattended, Who::Agent, Who::Person] {
            assert_eq!(json(serde_json::to_string(&who)), who.name());
        }
    }
}
