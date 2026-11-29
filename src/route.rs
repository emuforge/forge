//! The way to a point in a title, recorded once and replayed with nobody
//! looking.
//!
//! A route gets a title to a point where it can be left alone. It does not
//! play: it waits for the screens it knows and presses what is next, so a
//! slow host takes longer and gets to the same place. It is data, with a
//! closed list of steps and no paths, and holds no picture of the title but
//! the few hundred greys of each screen.

use serde::{Deserialize, Serialize};

use crate::command::LONGEST_MS;
use crate::picture::Screen;

/// The version of the format this code writes and reads.
pub const SCHEMA: u32 = 1;

/// The most steps a route has.
const MOST_STEPS: usize = 500;
/// The longest wait for a screen: a slow host's introduction.
const LONGEST_SCREEN_MS: u64 = 15 * 60 * 1000;
/// How long a screen has to stay before what follows it is done: a title
/// can show a screen before it takes input.
pub const STAYS_MS: u64 = 2000;
/// Time a screen is waited for beyond three times what it took.
const SPARE_MS: u64 = 20_000;

/// One step of a route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Step {
    /// Waits for a screen. The route fails if it does not come.
    Screen {
        /// What the screen is.
        name: String,
        /// The screen.
        screen: Screen,
        /// The longest to wait.
        within_ms: u64,
    },
    /// Holds buttons.
    Press {
        /// The buttons, by the adapter's names.
        buttons: Vec<String>,
        /// How long they are held.
        hold_ms: u64,
    },
    /// Runs the title.
    Wait {
        /// For how long.
        ms: u64,
    },
}

/// A route, from a console with nothing saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// [`SCHEMA`].
    pub schema: u32,
    /// The title's id.
    pub id: String,
    /// The release it was recorded on.
    pub release: String,
    /// What is done, in order.
    pub steps: Vec<Step>,
}

impl Route {
    /// The screens' names, in order.
    pub fn screens(&self) -> impl Iterator<Item = &str> {
        self.steps.iter().filter_map(|step| match step {
            Step::Screen { name, .. } => Some(name.as_str()),
            Step::Press { .. } | Step::Wait { .. } => None,
        })
    }

    /// Checks the route's bounds.
    ///
    /// # Errors
    /// What is wrong with it.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != SCHEMA {
            return Err("schema: not a version this build reads".into());
        }
        let word = |s: &str| {
            (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        };
        if !word(&self.id) || !word(&self.release) {
            return Err("id and release are plain words".into());
        }
        if self.steps.len() > MOST_STEPS {
            return Err("too many steps".into());
        }
        if !matches!(self.steps.last(), Some(Step::Screen { .. })) {
            return Err("a route ends with the screen it leads to".into());
        }
        for (i, step) in self.steps.iter().enumerate() {
            match step {
                Step::Screen { name, screen, within_ms } => screen.check().and_then(|()| {
                    let fine = word(name) && *within_ms <= LONGEST_SCREEN_MS;
                    if fine { Ok(()) } else { Err("a bad name or time".into()) }
                }),
                Step::Press { buttons, hold_ms } => {
                    let fine = *hold_ms <= LONGEST_MS
                        && buttons.len() <= 16
                        && buttons.iter().all(|b| word(b));
                    if fine { Ok(()) } else { Err("bad buttons or time".into()) }
                }
                Step::Wait { ms } if *ms > LONGEST_MS => Err("too long a wait".into()),
                Step::Wait { .. } => Ok(()),
            }
            .map_err(|why| format!("step {}: {why}", i + 1))?;
        }
        Ok(())
    }
}

/// Records a route as a live session goes.
#[derive(Clone, Debug, Default)]
pub struct Recorder {
    steps: Vec<Step>,
}

impl Recorder {
    /// Buttons were held, and the title then ran.
    pub fn press(&mut self, buttons: &[String], hold_ms: u64, run_ms: u64) {
        self.steps.push(Step::Press { buttons: buttons.to_vec(), hold_ms });
        self.wait(run_ms);
    }

    /// The title ran.
    pub fn wait(&mut self, ms: u64) {
        if ms > 0 {
            self.steps.push(Step::Wait { ms });
        }
    }

    /// A screen was marked. The waits before it become the time it may
    /// take: the screen is what is waited for.
    pub fn mark(&mut self, name: &str, screen: Screen) {
        let mut took = 0;
        while let Some(Step::Wait { ms }) = self.steps.last() {
            took += ms;
            self.steps.pop();
        }
        let within_ms = (3 * took + SPARE_MS).min(LONGEST_SCREEN_MS);
        self.steps.push(Step::Screen { name: name.to_owned(), screen, within_ms });
    }

    /// The route to the last screen marked; `None` when none was.
    #[must_use]
    pub fn route(&self, id: &str, release: &str) -> Option<Route> {
        let last = self.steps.iter().rposition(|s| matches!(s, Step::Screen { .. }))?;
        Some(Route {
            schema: SCHEMA,
            id: id.to_owned(),
            release: release.to_owned(),
            steps: self.steps[..=last].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picture::Print;

    fn screen() -> Screen {
        let rgba: Vec<u8> = (0..64).map(|i| i * 3).collect();
        let print = Print::from_rgba(4, 4, &rgba).unwrap();
        Screen::learn(&[print.clone(), print.clone(), print]).unwrap()
    }

    fn recorded() -> Route {
        let mut r = Recorder::default();
        r.wait(9000);
        r.wait(1000);
        r.mark("title", screen());
        r.press(&["start".into()], 130, 2000);
        r.mark("game", screen());
        r.press(&["a".into()], 130, 400);
        r.route("00000001", "1-0").unwrap()
    }

    #[test]
    fn a_marked_screen_replaces_the_waits_before_it_and_ends_the_route() {
        let route = recorded();
        assert_eq!(route.validate(), Ok(()));
        assert_eq!(route.screens().collect::<Vec<_>>(), ["title", "game"]);
        assert_eq!(route.steps.len(), 3);
        let Step::Screen { within_ms, .. } = &route.steps[0] else { panic!("{route:?}") };
        assert!(*within_ms > 10_000, "a slower host has more time than this one took");
    }

    #[test]
    fn a_route_reads_back_as_it_was_written_and_takes_no_other_step() {
        let text = serde_json::to_string(&recorded()).unwrap();
        assert_eq!(serde_json::from_str::<Route>(&text).unwrap(), recorded());
        let other = text.replace("\"do\":\"press\"", "\"do\":\"run\"");
        assert!(serde_json::from_str::<Route>(&other).is_err());
    }

    #[test]
    fn a_route_without_a_screen_at_its_end_or_out_of_bounds_is_refused() {
        assert_eq!(Recorder::default().route("1", "1"), None);
        let mut route = recorded();
        route.steps.push(Step::Wait { ms: 1 });
        assert!(route.validate().is_err());
        let mut route = recorded();
        route.steps.insert(0, Step::Wait { ms: LONGEST_MS + 1 });
        assert!(route.validate().is_err());
        let mut route = recorded();
        route.id = "../x".into();
        assert!(route.validate().is_err());
    }
}
