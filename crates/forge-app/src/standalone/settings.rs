//! The app's settings, with the console's own: one list of data, which the menu and the settings
//! file are made from.

use std::path::Path;

use forge_menu::{Files, Item, Row, Values};

use super::Emulator;

/// A setting of the console's own.
#[derive(Clone, Copy, Debug)]
pub struct Setting {
    /// Its name in the file.
    pub name: &'static str,
    /// Its name in the menu.
    pub label: &'static str,
    /// What it can be.
    pub values: Values,
    /// What it is at first.
    pub default: i32,
    /// Whether it waits until the game is reset, as the console cannot change it while it runs.
    pub at_reset: bool,
    /// **Whether it is shown at the top of the controls,** and not on the main page: what is plugged into a controller, for
    /// example. It is kept in the settings file like the others.
    pub on_controls: bool,
    /// **The name of a setting that this one excludes** (its own console's, or the app's, such as `rumble`), or "". Only one of
    /// the two is on at a time: turning either on turns the other off.
    pub excludes: &'static str,
    /// **Whether this setting is kept per game** (`games/<id>.txt`) instead of globally in
    /// `settings.txt`: useful for per-title choices such as CRT overlays or accessories.
    pub per_game: bool,
}

/// **The most files that a setting of files offers** in standalone mode, after its own choices
/// (libretro applies its own 127-value option cap in `forge-libretro`).
pub const MOST_FILES: usize = 1024;

/// **The emulator with the files of each setting of files found,** in its folder of `data_dir`,
/// which is made if it is not there: the files that are not hidden, by name, at most
/// [`MOST_FILES`]. A setting whose files were found already stays as it is, and an emulator
/// without such a setting is given back as it is. The app finds them each time it opens a game,
/// and the list stays as it is while the game runs. What is made is kept for the whole run.
#[must_use]
pub fn find_files(emulator: &'static Emulator, data_dir: &Path) -> &'static Emulator {
    let wanted = |values: Values| matches!(values, Values::Files(files) if !Path::new(files.folder).is_absolute());
    if !emulator.settings.iter().any(|setting| wanted(setting.values)) {
        return emulator;
    }
    let settings = emulator.settings.iter().map(|setting| match setting.values {
        Values::Files(files) if wanted(setting.values) => {
            Setting { values: Values::Files(found(files, data_dir)), ..*setting }
        }
        _ => *setting,
    });
    let settings: &'static [Setting] = settings.collect::<Vec<_>>().leak();
    Box::leak(Box::new(Emulator { settings, ..*emulator }))
}

/// The files in a setting's folder of `data_dir`.
fn found(files: Files, data_dir: &Path) -> Files {
    let folder = data_dir.join(files.folder);
    if let Err(e) = std::fs::create_dir_all(&folder) {
        log::warn!(target: "app", "cannot make {}: {e}", folder.display());
    }
    let entries = std::fs::read_dir(&folder).into_iter().flatten().flatten();
    // A link to a file is a file
    let files_only =
        entries.filter(|entry| std::fs::metadata(entry.path()).is_ok_and(|m| m.is_file()));
    let mut names: Vec<String> = files_only
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort_by_key(|name| (name.to_lowercase(), name.clone()));
    if names.len() > MOST_FILES {
        log::warn!(target: "app", "{} has {} files: the first {MOST_FILES} are offered", folder.display(), names.len());
        names.truncate(MOST_FILES);
    }
    let found: Vec<&'static str> = names.into_iter().map(|name| &*name.leak()).collect();
    let folder = folder.to_string_lossy().into_owned().leak();
    Files { folder, found: found.leak(), ..files }
}

pub const FULLSCREEN: usize = 0;
pub const SHAPE: usize = 1;
pub const INTEGER: usize = 2;
pub const VSYNC: usize = 3;
pub const SHOW_FPS: usize = 4;
pub const VOLUME: usize = 5;
/// The console's own come after these.
pub const OWN: usize = 6;

/// The aspect's choice "Console": the console's own shape.
pub const CONSOLE_SHAPE: i32 = 1;

pub const RESET: usize = 0;
pub const QUIT: usize = 1;

const fn setting(name: &'static str, label: &'static str, values: Values, default: i32) -> Setting {
    Setting {
        name,
        label,
        values,
        default,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    }
}

/// What every app has.
const ALL: [Setting; OWN] = [
    setting("fullscreen", "Fullscreen", Values::Toggle, 0),
    // "Console" is the console's own shape (Console::square), which was called "Square" before.
    // A console with a screen of its own has it at first (`defaults`).
    setting("aspect", "Aspect", Values::Choice(&["4:3", "Console", "Stretch", "16:9"]), 0),
    // The picture's height a whole multiple of the console's lines, so that each is as high as
    // the others; its width follows the aspect (`place::place_integer`).
    setting("integer_scale", "Integer scaling", Values::Toggle, 0),
    // A console's rate is not quite a screen's, so the game keeps the time by itself.
    setting("vsync", "VSync", Values::Toggle, 0),
    setting("show_fps", "Show FPS", Values::Toggle, 0),
    setting("volume", "Volume", Values::Range(0, 100, 5, "%"), 100),
];

/// The settings' values, by their numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings(pub Vec<i32>);

/// The names of the settings that a settings file has.
pub fn named(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| line.split_once('=')).map(|(name, _)| name.trim())
}

/// **The standard name of a console's setting that chooses its CPU,** which `--cpu` sets for one
/// run. Its values are its choices' names, in any case.
pub const CPU: &str = "cpu";

/// The value of the console's own setting [`CPU`] that `--cpu` names, and where it is.
pub fn cpu(own: &[Setting], name: &str) -> Result<(usize, i32), String> {
    let found = own.iter().enumerate().find(|(_, s)| s.name == CPU);
    let Some((i, Setting { values: Values::Choice(names), .. })) = found else {
        return Err("this console has no choice of CPU (--cpu)".into());
    };
    match names.iter().position(|n| n.eq_ignore_ascii_case(name)) {
        Some(value) => Ok((OWN + i, value as i32)),
        None => {
            let names: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
            Err(format!("--cpu is one of: {}", names.join(", ")))
        }
    }
}

/// What every app has after the console's own, when the console has what it is for.
const LATE: [Setting; 1] = [setting("rumble", "Rumble", Values::Toggle, 1)];

/// Where rumble is: after the console's own.
pub fn rumble(own: &[Setting]) -> usize {
    OWN + own.len()
}

/// All of the settings, with the console's own.
pub fn all(own: &[Setting]) -> impl Iterator<Item = &Setting> {
    ALL.iter().chain(own).chain(&LATE)
}

/// **What each setting is at first** for an emulator: its default, but the aspect of a console
/// with a screen of its own ([`Emulator::own_screen`]) is "Console". Every host starts from these.
pub fn defaults(emulator: &Emulator) -> Vec<i32> {
    let mut values: Vec<i32> = all(emulator.settings).map(|setting| setting.default).collect();
    if emulator.own_screen {
        values[SHAPE] = CONSOLE_SHAPE;
    }
    values
}

/// Whether a setting is there for a console, which rumbles or not.
fn is_there(own: &[Setting], setting: usize, rumbles: bool) -> bool {
    setting != rumble(own) || rumbles
}

/// **Standard settings of a console, by their names, that the menu shows first,** right after
/// Resume, as xbemu does: the render scale of a console that draws in 3D.
pub const FIRST: [&str; 1] = ["render_scale"];

/// Whether a console setting is shown for the current game. App settings are always shown.
fn is_shown(own: &[Setting], setting: usize, shows: &impl Fn(usize) -> bool) -> bool {
    !(OWN..rumble(own)).contains(&setting) || shows(setting - OWN)
}

/// The menu's rows. Rumble is there only for a console that rumbles, and a console's own settings
/// only when `shows` says they apply to this game. A console's settings that are in [`FIRST`] come
/// first, and the others after the app's.
pub fn menu(own: &[Setting], rumbles: bool, shows: impl Fn(usize) -> bool) -> Vec<Item> {
    let mut rows = vec![("Resume", Row::Resume)];
    let settings = all(own)
        .enumerate()
        .filter(|&(i, s)| is_there(own, i, rumbles) && is_shown(own, i, &shows) && !s.on_controls);
    let (first, rest): (Vec<_>, Vec<_>) = settings.partition(|(_, s)| FIRST.contains(&s.name));
    let settings = first.into_iter().chain(rest);
    rows.extend(settings.map(|(i, s)| (s.label, Row::Setting(i, s.values))));
    rows.extend([
        ("Controls", Row::Controls),
        ("Save states", Row::Slots),
        ("Reset game", Row::Ask(RESET, "Reset the game?")),
        ("Quit", Row::Ask(QUIT, "Quit?")),
    ]);
    rows
}

/// The rows at the top of the controls: the console's settings that are shown there
/// ([`Setting::on_controls`]) and apply to this game.
pub fn controls_rows(own: &[Setting], shows: impl Fn(usize) -> bool) -> Vec<Item> {
    all(own)
        .enumerate()
        .filter(|&(i, s)| s.on_controls && is_shown(own, i, &shows))
        .map(|(i, s)| (s.label, Row::Setting(i, s.values)))
        .collect()
}

/// The settings that turning this one on turns off: those that it excludes, and those that exclude it.
pub fn excluded(own: &[Setting], setting: usize) -> Vec<usize> {
    let Some(this) = all(own).nth(setting) else { return Vec::new() };
    all(own)
        .enumerate()
        .filter(|&(i, other)| {
            i != setting && (other.name == this.excludes || other.excludes == this.name)
        })
        .map(|(i, _)| i)
        .collect()
}

fn format_setting(setting: &Setting, value: i32) -> String {
    match setting.values {
        // By its name, so that new choices can be put anywhere.
        Values::Choice(_) | Values::Files(_) => {
            format!("{} = {}\n", setting.name, setting.values.show(value))
        }
        _ => format!("{} = {value}\n", setting.name),
    }
}

impl Settings {
    /// Reads an emulator's global settings file (`settings.txt`). Per-game settings are ignored
    /// here and stay at their defaults until [`Settings::read_game`] reads `games/<id>.txt`.
    pub fn read(emulator: &Emulator, text: &str) -> Self {
        let mut settings = Self(defaults(emulator));
        settings.apply_text(emulator.settings, text, false);
        settings
    }

    /// Reads per-game settings (`games/<id>.txt`) into `self`, leaving global settings untouched.
    pub fn read_game(&mut self, own: &[Setting], text: &str) {
        self.apply_text(own, text, true);
    }

    fn apply_text(&mut self, own: &[Setting], text: &str, per_game: bool) {
        for (name, value) in text.lines().filter_map(|line| line.split_once('=')) {
            let (name, value) = (name.trim(), value.trim());
            let number = || value.parse::<i32>().ok();
            for (i, setting) in
                all(own).enumerate().filter(|(_, s)| s.name == name && s.per_game == per_game)
            {
                let read = match setting.values {
                    Values::Toggle => number().filter(|n| (0..=1).contains(n)),
                    Values::Choice(_) | Values::Files(_) => {
                        let value = if i == SHAPE && value == "Square" { "Console" } else { value };
                        let names = setting.values.names().unwrap_or_default();
                        names.iter().position(|n| *n == value).map(|n| n as i32)
                    }
                    Values::Range(first, last, ..) => {
                        number().filter(|n| (first..=last).contains(n))
                    }
                };
                self.0[i] = read.unwrap_or(self.0[i]);
            }
        }
    }

    /// Global settings as a file (`settings.txt`). Rumble is in it only for a console that
    /// rumbles; per-game settings go to [`Settings::write_game`].
    pub fn write(&self, own: &[Setting], rumbles: bool) -> String {
        all(own)
            .zip(&self.0)
            .enumerate()
            .filter(|&(i, (s, _))| is_there(own, i, rumbles) && !s.per_game)
            .map(|(_, (setting, &value))| format_setting(setting, value))
            .collect()
    }

    /// Per-game settings as a file (`games/<id>.txt`).
    pub fn write_game(&self, own: &[Setting]) -> String {
        all(own)
            .zip(&self.0)
            .filter(|(s, _)| s.per_game)
            .map(|(setting, &value)| format_setting(setting, value))
            .collect()
    }

    /// The picture's width for its height, when dots that are as wide as they are high make it
    /// `square`. `None` is the window's shape.
    #[cfg(test)]
    pub fn shape(&self, square: f64) -> Option<f64> {
        self.shape_for(square, None)
    }

    /// The picture's width for its height, honoring a console-requested display aspect
    /// (`preferred`, such as an active 16:9 widescreen mode) unless the player forced `Stretch`
    /// or `16:9`.
    pub fn shape_for(&self, square: f64, preferred: Option<f64>) -> Option<f64> {
        match self.0[SHAPE] {
            0 => Some(preferred.unwrap_or(4.0 / 3.0)),
            1 => Some(preferred.unwrap_or(square)),
            3 => Some(16.0 / 9.0),
            _ => None,
        }
    }

    pub fn is_on(&self, setting: usize) -> bool {
        self.0[setting] != 0
    }

    /// The console's own.
    pub fn own(&self, own: &[Setting]) -> &[i32] {
        &self.0[OWN..OWN + own.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN_SETTINGS: [Setting; 1] = [Setting {
        name: "region",
        label: "Region",
        values: Values::Choice(&["Auto", "Europe"]),
        default: 0,
        at_reset: true,
        on_controls: false,
        excludes: "",
        per_game: false,
    }];

    /// An emulator of a console that is shown on a television, with [`OWN_SETTINGS`].
    const EMULATOR: Emulator = Emulator {
        name: "test",
        version: "1",
        commit: None,
        files: &["bin"],
        buttons: &[],
        own_screen: false,
        settings: &OWN_SETTINGS,
        help: "",
        load: |_, _| Err("never".into()),
    };

    /// The same console with a screen of its own.
    const HANDHELD: Emulator = Emulator { own_screen: true, ..EMULATOR };

    #[test]
    fn a_setting_that_excludes_rumble_and_rumble_turn_each_other_off() {
        let own = [Setting { name: "pak", excludes: "rumble", ..OWN_SETTINGS[0] }, OWN_SETTINGS[0]];
        let (pak, rumble) = (OWN, rumble(&own));
        assert_eq!(excluded(&own, pak), [rumble]);
        assert_eq!(excluded(&own, rumble), [pak]);
        assert!(excluded(&own, OWN + 1).is_empty());
    }

    #[test]
    fn a_setting_on_the_controls_page_is_not_on_the_main_page() {
        let own = [Setting { on_controls: true, ..OWN_SETTINGS[0] }];
        let main = menu(&own, false, |_| true);
        assert!(main.iter().all(|(label, _)| *label != "Region"));
        assert_eq!(controls_rows(&own, |_| true), [("Region", Row::Setting(OWN, own[0].values))]);
        assert!(controls_rows(&own, |_| false).is_empty());
    }

    #[test]
    fn a_hidden_setting_is_not_in_the_menu_but_stays_in_the_settings_file() {
        let own = [
            OWN_SETTINGS[0],
            Setting { name: "ram-cartridge", label: "RAM cartridge", ..OWN_SETTINGS[0] },
        ];
        let shown = menu(&own, false, |i| i == 0);
        assert!(shown.iter().any(|(label, _)| *label == "Region"));
        assert!(shown.iter().all(|(label, _)| *label != "RAM cartridge"));
        let settings = Settings(vec![0, 0, 0, 0, 0, 100, 0, 1, 0]);
        let text = settings.write(&own, false);
        assert!(text.contains("ram-cartridge = "));
    }

    #[test]
    fn settings_are_the_same_after_they_are_written_and_read() {
        let settings = Settings(vec![1, 2, 1, 1, 1, 35, 1, 0]);
        assert_eq!(Settings::read(&EMULATOR, &settings.write(&OWN_SETTINGS, true)), settings);
        assert_eq!(settings.own(&OWN_SETTINGS), [1]);
        // Without rumble, it is not written, and its default is read
        let text = settings.write(&OWN_SETTINGS, false);
        assert!(!text.contains("rumble"));
        assert_eq!(Settings::read(&EMULATOR, &text).0[7], 1);
    }

    #[test]
    fn what_cannot_be_is_the_default() {
        let text = "volume = 900\naspect=Square\nodd\nfullscreen = yes\nnew = 4\nregion = 1";
        let read = Settings::read(&EMULATOR, text);
        assert_eq!(
            read,
            Settings(vec![0, 1, 0, 0, 0, 100, 0, 1]),
            "a choice's number is not its name"
        );
    }

    #[test]
    fn every_setting_is_in_the_menu_and_rumble_only_where_there_is_some() {
        let menu = menu(&OWN_SETTINGS, true, |_| true);
        for (i, setting) in all(&OWN_SETTINGS).enumerate() {
            assert!(menu.contains(&(setting.label, Row::Setting(i, setting.values))));
        }
        assert_eq!(menu[menu.len() - 5].0, "Rumble", "before the controls");
        let without = super::menu(&OWN_SETTINGS, false, |_| true);
        assert_eq!(without.len() + 1, menu.len());
        assert!(!without.iter().any(|(label, _)| *label == "Rumble"));
    }

    #[test]
    fn a_file_from_before_rumble_is_read_as_it_was() {
        // What forge wrote at 226274a
        let text = "fullscreen = 1\naspect = Square\nvsync = 0\nshow_fps = 1\nvolume = 40\nregion = Europe\n";
        let read = Settings::read(&EMULATOR, text);
        assert_eq!(read, Settings(vec![1, 1, 0, 0, 1, 40, 1, 1]));
        // Integer scaling came later: it is written with its default.
        let written =
            text.replace("Square", "Console").replace("vsync", "integer_scale = 0\nvsync");
        assert_eq!(read.write(&OWN_SETTINGS, false), written);
        assert_eq!(named(text).collect::<Vec<_>>()[..2], ["fullscreen", "aspect"]);
    }

    #[test]
    fn a_console_with_a_screen_of_its_own_is_shown_in_its_own_shape_at_first() {
        assert_eq!(defaults(&HANDHELD)[SHAPE], CONSOLE_SHAPE);
        assert_eq!(Settings::read(&HANDHELD, "").0[SHAPE], CONSOLE_SHAPE);
        assert_eq!(HANDHELD.first_shape(1.25), 1.25);
        // Only the aspect differs.
        let (mut handheld, tv) = (defaults(&HANDHELD), defaults(&EMULATOR));
        handheld[SHAPE] = tv[SHAPE];
        assert_eq!(handheld, tv);
    }

    #[test]
    fn a_console_on_a_television_is_shown_at_four_by_three_at_first() {
        assert_eq!(defaults(&EMULATOR)[SHAPE], 0);
        assert_eq!(Settings::read(&EMULATOR, "").0[SHAPE], 0);
        assert_eq!(EMULATOR.first_shape(1.25), 4.0 / 3.0);
    }

    #[test]
    fn an_aspect_that_the_player_saved_stays_as_it_is_on_any_screen() {
        for emulator in [&EMULATOR, &HANDHELD] {
            assert_eq!(Settings::read(emulator, "aspect = 4:3\n").0[SHAPE], 0);
            assert_eq!(Settings::read(emulator, "aspect = Stretch\n").0[SHAPE], 2);
            assert_eq!(Settings::read(emulator, "aspect = Console\n").0[SHAPE], CONSOLE_SHAPE);
        }
    }

    #[test]
    fn the_shapes_are_four_by_three_the_console_s_the_window_s_and_sixteen_by_nine() {
        let shape = |n| Settings(vec![0, n, 0, 0, 100]).shape(1.25);
        assert_eq!([0, 1, 2, 3].map(shape), [Some(4.0 / 3.0), Some(1.25), None, Some(16.0 / 9.0)]);
    }

    #[test]
    fn cpu_names_a_choice_of_the_console_s_cpu_setting_in_any_case() {
        let own = [
            OWN_SETTINGS[0],
            Setting { name: CPU, values: Values::Choice(&["Auto", "KVM"]), ..OWN_SETTINGS[0] },
        ];
        assert_eq!(cpu(&own, "kvm"), Ok((OWN + 1, 1)));
        assert_eq!(cpu(&own, "x").unwrap_err(), "--cpu is one of: auto, kvm");
        assert!(cpu(&OWN_SETTINGS, "kvm").is_err());
    }
}
