//! The command line.

use std::ffi::OsString;
use std::path::PathBuf;

use log::LevelFilter;

use super::Emulator;
use super::settings::CPU;

/// What a game can be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Games {
    /// A file that is read whole, or one in a `.zip`.
    Files,
    /// That, or a disc.
    Discs,
    /// A file that the console opens itself, such as a disc image of a DVD.
    Paths,
}

/// What the names of a game's files end in (without the dot), for the window that picks one
/// ([`crate::picker`]): the emulator's own, a `.zip` with one, and discs where it has them.
pub fn game_kinds(emulator: &Emulator, games: Games) -> Vec<String> {
    let mut kinds: Vec<String> = emulator.files.iter().map(|f| (*f).to_owned()).collect();
    let mut push = |ext: &str| {
        if !kinds.iter().any(|k| k.eq_ignore_ascii_case(ext)) {
            kinds.push(ext.to_owned());
        }
    };
    match games {
        Games::Files => push("zip"),
        Games::Discs => {
            for ext in ["zip", "cue", "chd", "m3u"] {
                push(ext);
            }
        }
        Games::Paths => {}
    }
    kinds
}

/// What `--help` says.
pub fn usage(emulator: &Emulator, games: Games) -> String {
    let files = emulator.files.iter().map(|f| format!(".{f}")).collect::<Vec<_>>().join(", ");
    let game = match games {
        Games::Files => format!("a game: a {files} file, or a .zip with one in it"),
        Games::Discs => format!(
            "a game: a {files} file, or a .zip with one in it.\n                      A disc is a .cue file, with its files beside it, a .chd file,\n                      or a .zip with one of them"
        ),
        Games::Paths => format!("a disc image: a {files} file"),
    };
    let cpu = match emulator.settings.iter().find(|s| s.name == CPU).map(|s| s.values) {
        Some(forge_menu::Values::Choice(names)) => {
            format!(
                "  --cpu NAME          the CPU for this run: {}\n",
                names.join(", ").to_lowercase()
            )
        }
        _ => String::new(),
    };
    format!(
        "\
usage: {name} [GAME] [options]

  GAME                {game}.
                      Without arguments, opens a window to pick a game
  --fullscreen        start in fullscreen, and keep the setting
  --volume N          0 to 100, for this run
{cpu}  --state STATE       start from a savestate: a slot's number (0 to 9) or a file
  --data-dir DIR      where saves, states, screenshots and settings are
  --log LEVEL         off, error, warn, info (default), debug or trace
  --frames N          end after N frames
  --screenshot-at N   save a screenshot after N frames
  --screenshot-dir DIR  where screenshots are (default: in the data folder)
  --env NAME=VALUE    set an environment variable for this run: an emulator's
                      developer switches, also on Android, which has no shell
  --play-record FILE  when the game ends, write what a person's session did to
                      FILE, for a lab to report (`LAB play` gives it)
  --control[=PATH]    let programs control the game through a Unix socket, at
                      PATH or in $XDG_RUNTIME_DIR/emuforge (the log says where)
  --core              a core for a front end, which loads games and controls it
                      with JSON on standard input and output (no game, no menu)
  --install-desktop   add the app to the desktop's menu, with its icon, for windows
                      to show it (in ~/.local/share)
  --install-libretro DIR  put the core's libretro library, which is beside the
                      program, and its .info in a libretro front end's folder of cores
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
        help = emulator.help.trim_end(),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// The console's CPU for this run, by name.
    pub cpu: Option<String>,
    /// Environment variables to set for this run (`--env NAME=VALUE`), before the core starts.
    pub env: Vec<(OsString, OsString)>,
    /// The socket that programs control the game through (`--control[=PATH]`): its path, or
    /// `None` for the usual place.
    pub control: Option<Option<PathBuf>>,
    /// Values of settings for this run, by their places in the list: what a front end gave
    /// with `--core`.
    pub settings: Vec<(usize, i32)>,
    /// Where to write what a person's session did, when it ends (`--play-record FILE`).
    pub play_record: Option<PathBuf>,
    /// When `true`, settings and controls are owned by a front end rather than persisted to
    /// `settings.txt` / `controls.txt` inside the core's data directory.
    pub managed_settings: bool,
    /// Optional initial `controls.txt` text supplied by a front end for this run.
    pub controls: Option<String>,
    /// Optional initial mobile touch layout text supplied by a front end for this run.
    pub touch_layout: Option<String>,
}

impl Options {
    /// Sets [`Options::env`]'s variables. Called once, before the core and its threads start.
    pub fn set_env(&self) {
        for (name, value) in &self.env {
            // SAFETY: called before the emulator starts its threads, and nothing else in the app
            // reads the environment while this runs.
            #[expect(unsafe_code, reason = "std::env::set_var is unsafe where threads may run")]
            unsafe {
                std::env::set_var(name, value);
            }
        }
    }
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
    /// Installs the app's desktop entry and icon (`desktop::install`).
    InstallDesktop,
    /// A core for a front end, which controls it through standard input and output (`--core`).
    /// The options have no game.
    Core(Options),
    /// Puts the core's libretro library and its `.info` in this folder (`libretro::install`).
    InstallLibretro(PathBuf),
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let (mut game, mut plain, mut core) = (None, false, false);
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
        cpu: None,
        env: Vec::new(),
        control: None,
        settings: Vec::new(),
        play_record: None,
        managed_settings: false,
        controls: None,
        touch_layout: None,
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
            "--fullscreen" | "--" | "-h" | "--help" | "-V" | "--version" | "--install-desktop"
                if had_value =>
            {
                return Err(format!("{name} has no value"));
            }
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--core" if had_value => return Err(format!("{name} has no value")),
            "--core" => core = true,
            // Its value is only after `=`, so that a game can come after it.
            "--control" => o.control = Some(inside.take().map(PathBuf::from)),
            "--install-desktop" => return Ok(Command::InstallDesktop),
            "--install-libretro" => return Ok(Command::InstallLibretro(value()?.into())),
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
            "--play-record" => o.play_record = Some(value()?.into()),
            "--state" => {
                let state = value()?.into_string();
                o.state = Some(state.map_err(|_| "--state cannot be read")?);
            }
            "--cpu" => {
                let cpu = value()?.into_string();
                o.cpu = Some(cpu.map_err(|_| "--cpu cannot be read")?);
            }
            "--log" => o.log = number(&name, &value()?).map_err(|_| "there is no such --log")?,
            "--env" => {
                let pair = value()?.into_string().map_err(|_| "--env cannot be read")?;
                match pair.split_once('=') {
                    Some((name, value)) if !name.is_empty() => {
                        o.env.push((name.into(), value.into()))
                    }
                    _ => return Err("--env needs NAME=VALUE".into()),
                }
            }
            "--" => plain = true,
            n if n.starts_with('-') => return Err(format!("there is no option {n}")),
            _ if game.is_some() => return Err("only one game can be given".into()),
            _ => game = Some(PathBuf::from(arg)),
        }
    }
    if core {
        return match game {
            Some(_) => Err("--core takes no game: the front end loads one".into()),
            None => Ok(Command::Core(o)),
        };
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
        let Ok(Command::Run(o)) = run(&["a", "--state=3", "--log", "debug", "--cpu", "kvm"]) else {
            panic!()
        };
        assert_eq!((o.state.as_deref(), o.log), (Some("3"), LevelFilter::Debug));
        assert_eq!(o.cpu.as_deref(), Some("kvm"));
        assert!(run(&["a", "--log", "loud"]).is_err());
        assert_eq!(
            run(&["--install-libretro=cores"]),
            Ok(Command::InstallLibretro("cores".into()))
        );
        assert!(run(&["--install-libretro"]).is_err());
    }

    #[test]
    fn env_takes_name_value_pairs() {
        let Ok(Command::Run(o)) = run(&["a", "--env", "X_ONE=1", "--env=X_TWO=a=b"]) else {
            panic!()
        };
        assert_eq!(o.env, [("X_ONE".into(), "1".into()), ("X_TWO".into(), "a=b".into())]);
        for bad in ["X", "=1"] {
            assert!(run(&["a", "--env", bad]).is_err(), "{bad}");
        }
    }
}
