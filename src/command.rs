//! What a live session can be asked to do.
//!
//! The list is closed and no command takes a path, so a list of commands
//! from someone else cannot write outside the session's own folder.

/// The longest a command may run the title, in milliseconds.
pub const LONGEST_MS: u64 = 120_000;

/// One thing a session does. The title is paused between requests, so the
/// time taken to choose the next one does not pass for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Holds buttons (`a+up`), then runs with none held.
    Press {
        /// The buttons, by the adapter's names; none for `none`.
        buttons: Vec<String>,
        /// How long they are held.
        hold_ms: u64,
        /// How long the title then runs.
        run_ms: u64,
    },
    /// Runs the title.
    Wait(u64),
    /// Runs until the picture has kept still for `still_ms`, at most
    /// `max_ms`. A fade can keep still too: look before acting on it.
    Settle {
        /// The longest to run.
        max_ms: u64,
        /// How long the picture keeps still.
        still_ms: u64,
    },
    /// Saves a state under a name in the session's folder.
    Save(String),
    /// Loads the state of that name.
    Load(String),
    /// Learns the screen that is shown as a point of the session's route
    /// ([`crate::route`]), under this name.
    Mark(String),
    /// Measures whether input changes the picture ([`crate::picture::Control`]).
    Prove(u64),
    /// Ends the session.
    Quit,
}

/// Parses commands separated by `;`.
///
/// # Errors
/// A command that cannot be read, named; none is to be run then.
pub fn parse(line: &str) -> Result<Vec<Command>, String> {
    line.split(';').map(str::trim).filter(|c| !c.is_empty()).map(parse_one).collect()
}

fn parse_one(text: &str) -> Result<Command, String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let bad = || format!("cannot read the command '{}'", text.escape_debug());
    let ms = |at: usize, default: u64| match words.get(at) {
        None => Ok(default),
        Some(w) => w.parse().ok().filter(|ms| *ms <= LONGEST_MS).ok_or_else(bad),
    };
    let name = || {
        let name = words.get(1).copied().unwrap_or("quick");
        let plain = name.len() <= 32 && name.bytes().all(|b| b.is_ascii_alphanumeric());
        if plain { Ok(name.to_owned()) } else { Err(bad()) }
    };
    let (command, most) = match *words.first().ok_or_else(bad)? {
        "press" => {
            let spec = *words.get(1).ok_or_else(bad)?;
            let buttons = spec.split('+').filter(|b| *b != "none").map(str::to_owned).collect();
            (Command::Press { buttons, hold_ms: ms(2, 130)?, run_ms: ms(3, 400)? }, 4)
        }
        "wait" => (Command::Wait(ms(1, 1000)?), 2),
        "settle" => (Command::Settle { max_ms: ms(1, 15_000)?, still_ms: ms(2, 1500)? }, 3),
        "save" => (Command::Save(name()?), 2),
        "load" => (Command::Load(name()?), 2),
        "mark" => (Command::Mark(name()?), 2),
        "prove" => (Command::Prove(ms(1, 1500)?), 2),
        "quit" => (Command::Quit, 1),
        _ => return Err(bad()),
    };
    if words.len() > most { Err(bad()) } else { Ok(command) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_read_in_order_with_their_defaults() {
        let buttons = vec!["a".to_owned(), "up".to_owned()];
        assert_eq!(
            parse("press a+up 200; wait 50 ;save one;quit"),
            Ok(vec![
                Command::Press { buttons, hold_ms: 200, run_ms: 400 },
                Command::Wait(50),
                Command::Save("one".into()),
                Command::Quit,
            ])
        );
    }

    #[test]
    fn a_state_name_cannot_be_a_path() {
        for text in ["save ../x", "mark ../x", "load /etc/passwd", "save a.b", "load C:\\x"] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn one_bad_command_refuses_the_whole_line() {
        for text in ["wait 1; jump", "wait 120001", "wait x", "press", "quit now"] {
            assert!(parse(text).is_err(), "{text}");
        }
    }
}
