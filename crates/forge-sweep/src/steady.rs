//! Whether a core does what [`Machine`] asks of it: the same each time from power on with the same
//! buttons, and the same from a state that is loaded into a console that was just turned on. The
//! sweep's measurements and the state hashes in its notes rely on both.

use crate::notes::hash;
use crate::play::{Buttons, Machine};

/// What [`steady`] found of a game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Steady {
    /// What was not the same, from its first second. Nothing, if all of it was.
    pub wrong: Vec<String>,
    /// The hash of the state at the end of the first run, as in a run's notes.
    pub last: Option<u64>,
}

impl Steady {
    /// Whether everything was the same.
    #[must_use]
    pub fn is_steady(&self) -> bool {
        self.wrong.is_empty()
    }
}

impl std::fmt::Display for Steady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.wrong[..], self.last) {
            ([], Some(last)) => {
                write!(f, "the same each time and from its state, last state {last:016x}")
            }
            ([], None) => write!(f, "the same each time and from its state"),
            (wrong, _) => write!(f, "{}", wrong.join("; ")),
        }
    }
}

/// What is held in each frame: nothing for four seconds, then Start and the first button in turn,
/// and in the second half right, with the other buttons now and then. Every button is pressed at
/// some time, and its state differs from a run without them.
fn script(frame: u64, frames: u64) -> Buttons {
    let Some(time) = frame.checked_sub(241) else { return Buttons::default() };
    let (turn, at) = (time / 100, time % 100);
    let second_half = frame > frames / 2;
    Buttons {
        start: !second_half && at < 10 && turn.is_multiple_of(2),
        yes: at < 10 && (second_half || turn % 2 == 1),
        no: second_half && (50..60).contains(&at),
        right: second_half && turn % 4 != 3,
        left: second_half && turn % 4 == 3 && at >= 20,
        up: (30..40).contains(&at),
        down: (70..80).contains(&at),
    }
}

/// Runs frames `from + 1..=frames` with [`script`] (with the console's Start as it is), and gives
/// the hash of the state after every `every` frames, and the state after frame `keep`.
fn run(
    machine: &mut dyn Machine,
    from: u64,
    frames: u64,
    every: u64,
    keep: u64,
) -> Result<(Vec<u64>, Vec<u8>), String> {
    let start_button = machine.start_button();
    let (mut states, mut kept) = (Vec::new(), Vec::new());
    for frame in from + 1..=frames {
        machine.run_frame(start_button.instead(script(frame, frames)))?;
        if frame.is_multiple_of(every) {
            states.push(hash(&machine.save_state()));
        }
        if frame == keep {
            kept = machine.save_state();
        }
    }
    Ok((states, kept))
}

/// Whether a game does the same each time, for `seconds` of the console's (at least 2): it is run
/// twice from power on with the same buttons, and once more from a state saved halfway, which is
/// loaded into a console that `start` just turned on. The hash of the state is compared after every
/// second, and a state that was loaded has to be saved as it was.
///
/// # Errors
/// Why it could not be checked: the game does not start, it stopped, or its own state cannot be
/// loaded.
pub fn steady(
    start: &dyn Fn() -> Result<Box<dyn Machine>, String>,
    seconds: u64,
) -> Result<Steady, String> {
    let seconds = seconds.max(2);
    let start = || start().map_err(|why| format!("it does not start: {why}"));
    let mut first = start()?;
    let every = (first.rate().round() as u64).max(1);
    let (frames, half) = (seconds * every, seconds / 2 * every);
    let (states, saved) = run(&mut *first, 0, frames, every, half)?;
    let mut wrong = Vec::new();
    let differs = |a: &[u64], b: &[u64], from: u64| {
        let at = a.iter().zip(b).position(|(a, b)| a != b);
        at.or((a.len() != b.len()).then_some(a.len().min(b.len()))).map(|at| at as u64 + from + 1)
    };
    // Again from power on, with the same buttons
    let (again, _) = run(&mut *start()?, 0, frames, every, 0)?;
    if let Some(second) = differs(&states, &again, 0) {
        wrong.push(format!("a second run differs from second {second}"));
    }
    // A state saved halfway, loaded into a console that was just turned on
    let mut loaded = start()?;
    loaded.load_state(&saved).map_err(|why| format!("its own state cannot be loaded: {why}"))?;
    if loaded.save_state() != saved {
        wrong.push("a state that was loaded is not saved as it was".into());
    }
    let (after, _) = run(&mut *loaded, half, frames, every, 0)?;
    let skip = usize::try_from(seconds / 2).unwrap_or(usize::MAX).min(states.len());
    if let Some(second) = differs(&states[skip..], &after, seconds / 2) {
        let saved_at = seconds / 2;
        wrong.push(format!("from the state saved at second {saved_at}, second {second} differs"));
    }
    Ok(Steady { wrong, last: states.last().copied() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::{Picture, StartButton};

    #[test]
    fn the_script_presses_every_button_and_nothing_at_first() {
        let frames = 1200;
        assert!((1..=240).all(|frame| script(frame, frames) == Buttons::default()));
        let all = (1..=frames).map(|frame| script(frame, frames)).fold([false; 7], |all, b| {
            let now = [b.start, b.yes, b.no, b.right, b.left, b.up, b.down];
            std::array::from_fn(|i| all[i] | now[i])
        });
        assert_eq!(all, [true; 7]);
    }

    /// Counts its frames and what was held, and is as unsteady as it is told to be.
    #[derive(Clone, Copy, Default)]
    struct Counts {
        frames: u32,
        held: u32,
        /// Its state is not all that it goes on from: it differs once a state was loaded.
        loses_on_load: bool,
        loaded: bool,
        /// It saves a byte that it does not load: whether a state was loaded.
        saves_more: bool,
        /// Its Start pauses it, and is counted.
        pause: bool,
        starts: u32,
    }

    impl Machine for Counts {
        fn rate(&self) -> f64 {
            60.0
        }
        fn run_frame(&mut self, held: Buttons) -> Result<(), String> {
            self.frames += 1;
            self.held += u32::from(held.yes) + 2 * u32::from(held.right);
            self.starts += u32::from(held.start);
            if self.loses_on_load && self.loaded {
                self.held += 1;
            }
            Ok(())
        }
        fn picture(&self) -> Picture {
            Picture::default()
        }
        fn save_state(&mut self) -> Vec<u8> {
            let mut state = [self.frames, self.held, self.starts].map(u32::to_le_bytes).concat();
            if self.saves_more {
                state.push(u8::from(self.loaded));
            }
            state
        }
        fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
            let word = |n: usize| {
                let bytes = state.get(n * 4..n * 4 + 4).ok_or("too short")?;
                Ok::<_, String>(u32::from_le_bytes(bytes.try_into().map_err(|_| "too short")?))
            };
            (self.frames, self.held, self.starts) = (word(0)?, word(1)?, word(2)?);
            self.loaded = true;
            Ok(())
        }
        fn start_button(&self) -> StartButton {
            if self.pause { StartButton::Pause } else { StartButton::Start }
        }
    }

    fn check(counts: Counts) -> Result<Steady, String> {
        steady(&move || Ok(Box::new(counts) as Box<dyn Machine>), 10)
    }

    #[test]
    fn a_core_that_does_the_same_each_time_is_steady() {
        let found = check(Counts::default()).unwrap();
        assert!(found.is_steady() && found.last.is_some(), "{found}");
    }

    #[test]
    fn a_core_whose_state_is_not_all_that_it_goes_on_from_is_found() {
        let found = check(Counts { loses_on_load: true, ..Counts::default() }).unwrap();
        assert_eq!(found.wrong, ["from the state saved at second 5, second 6 differs"]);
        let found = check(Counts { saves_more: true, ..Counts::default() }).unwrap();
        assert_eq!(found.wrong[0], "a state that was loaded is not saved as it was");
    }

    #[test]
    fn a_core_that_does_not_start_cannot_be_checked() {
        let failed = steady(&|| Err("no game".into()), 10).unwrap_err();
        assert_eq!(failed, "it does not start: no game");
    }

    #[test]
    fn a_pause_button_is_never_pressed() {
        let mut counts = Counts { pause: true, ..Counts::default() };
        run(&mut counts, 0, 1200, 60, 0).unwrap();
        let mut start = Counts::default();
        run(&mut start, 0, 1200, 60, 0).unwrap();
        assert_eq!((counts.starts, counts.held > start.held), (0, true));
        assert!(start.starts > 0);
    }
}
