//! The command line.

use std::ffi::OsString;
use std::path::PathBuf;

use log::LevelFilter;

use super::Emulator;

/// What `--help` says. `discs` is whether a game can be one.
pub fn usage(emulator: &Emulator, discs: bool) -> String {
    format!(
        "\
usage: {name} GAME [options]

  GAME                a game: a {files} file, or a .zip with one in it{discs}
  --fullscreen        start in fullscreen, and keep the setting
  --volume N          0 to 100, for this run
  --state STATE       start from a savestate: a slot's number (0 to 9) or a file
  --data-dir DIR      where saves, states, screenshots and settings are
  --log LEVEL         off, error, warn, info (default), debug or trace
  --frames N          end after N frames
  --screenshot-at N   save a screenshot after N frames
  --screenshot-dir DIR  where screenshots are (default: in the data folder)
  --version, --help

An option's value can also be written as --name=value.

{help}
The menu changes them, and has all the settings. Each player can have a gamepad.
  F1, Escape, guide   the menu           F2, F4   save and load a state
  Tab (hold)          fast forward       F6, F7   choose the state's slot
  F9                  the console's reset button, where it has one
  F11, Alt+Enter, double click: fullscreen         F12: screenshot
States and the game's own saves are kept. Before a state with another save is
loaded, the save is copied beside itself (saves/*.before-state-*.sav).
The status at the end is 0, 1 when the game did not start, 2 when the command
line is wrong, or 3 when the game stopped with an error.
",
        name = emulator.name,
        files = emulator.files.iter().map(|f| format!(".{f}")).collect::<Vec<_>>().join(", "),
        discs = if discs {
            ".\n                      A disc is a .cue file, with its files beside it, a .chd file,\n                      or a .zip with one of them"
        } else {
            ""
        },
        help = emulator.help.trim_end(),
    )
}

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub game: PathBuf,
    pub fullscreen: bool,
    pub volume: Option<u8>,
    pub data_dir: Option<PathBuf>,
    pub frames: Option<u64>,
    pub screenshot_at: Option<u64>,
    pub screenshot_dir: Option<PathBuf>,
    pub state: Option<String>,
    pub log: LevelFilter,
}

/// The version, and the commit in a build that was told it.
pub fn version(emulator: &Emulator) -> String {
    match emulator.commit {
        Some(commit) if !commit.is_empty() => {
            format!("{} {} ({commit})", emulator.name, emulator.version)
        }
        _ => format!("{} {}", emulator.name, emulator.version),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Run(Options),
    Help,
    Version,
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let (mut game, mut plain) = (None, false);
    let mut o = Options {
        game: PathBuf::new(),
        fullscreen: false,
        volume: None,
        data_dir: None,
        frames: None,
        screenshot_at: None,
        screenshot_dir: None,
        state: None,
        log: LevelFilter::Info,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_str().filter(|text| !plain && text.starts_with('-')).unwrap_or("");
        let (name, mut inside) = match text.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(OsString::from(value))),
            None => (text.to_owned(), None),
        };
        let had_value = inside.is_some();
        let mut value =
            || inside.take().or_else(|| args.next()).ok_or(format!("{name} needs a value"));
        match name.as_str() {
            "--fullscreen" | "--" | "-h" | "--help" | "-V" | "--version" if had_value => {
                return Err(format!("{name} has no value"));
            }
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--fullscreen" => o.fullscreen = true,
            "--data-dir" => o.data_dir = Some(value()?.into()),
            "--volume" => {
                o.volume = Some(number(&name, &value()?)?);
                if o.volume > Some(100) {
                    return Err("--volume is from 0 to 100".into());
                }
            }
            "--frames" => o.frames = Some(number(&name, &value()?)?),
            "--screenshot-at" => o.screenshot_at = Some(number(&name, &value()?)?),
            "--screenshot-dir" => o.screenshot_dir = Some(value()?.into()),
            "--state" => {
                let state = value()?.into_string();
                o.state = Some(state.map_err(|_| "--state cannot be read")?);
            }
            "--log" => o.log = number(&name, &value()?).map_err(|_| "there is no such --log")?,
            "--" => plain = true,
            n if n.starts_with('-') => return Err(format!("there is no option {n}")),
            _ if game.is_some() => return Err("only one game can be given".into()),
            _ => game = Some(PathBuf::from(arg)),
        }
    }
    o.game = game.ok_or("which game?")?;
    Ok(Command::Run(o))
}

fn number<T: std::str::FromStr>(name: &str, value: &OsString) -> Result<T, String> {
    value.to_str().and_then(|v| v.parse().ok()).ok_or(format!("{name} needs a number"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn a_game_and_its_options_can_be_in_any_order() {
        let Ok(Command::Run(o)) = run(&["--volume", "30", "a b.zip", "--fullscreen"]) else {
            panic!()
        };
        assert_eq!((o.game, o.volume, o.fullscreen), ("a b.zip".into(), Some(30), true));
    }

    #[test]
    fn what_is_wrong_is_an_error() {
        for args in [
            &[][..],
            &["a", "b"],
            &["a", "--x"],
            &["a", "--volume", "101"],
            &["a", "--frames"],
            &["a", "--fullscreen=1"],
            &["a", "--frames="],
        ] {
            assert!(run(args).is_err(), "{args:?}");
        }
        assert!(run(&["--", "--odd=1.bin"]).is_ok());
        assert!(run(&["a=b.bin", "--frames=5", "--screenshot-at", "3"]).is_ok());
        let Ok(Command::Run(o)) = run(&["a", "--state=3", "--log", "debug"]) else { panic!() };
        assert_eq!((o.state.as_deref(), o.log), (Some("3"), LevelFilter::Debug));
        assert!(run(&["a", "--log", "loud"]).is_err());
    }
}
