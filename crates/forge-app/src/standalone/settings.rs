//! The app's settings, with the console's own: one list of data, which the menu and the settings
//! file are made from.

use forge_menu::{Item, Row, Values};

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
}

pub const FULLSCREEN: usize = 0;
pub const SHAPE: usize = 1;
pub const INTEGER: usize = 2;
pub const VSYNC: usize = 3;
pub const SHOW_FPS: usize = 4;
pub const VOLUME: usize = 5;
/// The console's own come after these.
pub const OWN: usize = 6;

pub const RESET: usize = 0;
pub const QUIT: usize = 1;

const fn setting(name: &'static str, label: &'static str, values: Values, default: i32) -> Setting {
    Setting { name, label, values, default, at_reset: false, on_controls: false, excludes: "" }
}

/// What every app has.
const ALL: [Setting; OWN] = [
    setting("fullscreen", "Fullscreen", Values::Toggle, 0),
    // "Console" is the console's own shape (Console::square), which was called "Square" before.
    setting("aspect", "Aspect", Values::Choice(&["4:3", "Console", "Stretch", "16:9"]), 0),
    // The picture's height a whole multiple of the console's lines, so that each is as high as
    // the others; its width follows the aspect (`video::place_integer`).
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

/// Whether a setting is there for a console, which rumbles or not.
fn is_there(own: &[Setting], setting: usize, rumbles: bool) -> bool {
    setting != rumble(own) || rumbles
}

/// **Standard settings of a console, by their names, that the menu shows first,** right after
/// Resume, as xbemu does: the render scale of a console that draws in 3D.
pub const FIRST: [&str; 1] = ["render_scale"];

/// The menu's rows. Rumble is there only for a console that rumbles. A console's settings that
/// are in [`FIRST`] come first, and the others after the app's.
pub fn menu(own: &[Setting], rumbles: bool) -> Vec<Item> {
    let mut rows = vec![("Resume", Row::Resume)];
    let settings =
        all(own).enumerate().filter(|&(i, s)| is_there(own, i, rumbles) && !s.on_controls);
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

/// The rows at the top of the controls: the console's settings that are shown there ([`Setting::on_controls`]).
pub fn controls_rows(own: &[Setting]) -> Vec<Item> {
    all(own)
        .enumerate()
        .filter(|(_, s)| s.on_controls)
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

impl Settings {
    /// Reads a settings file. What it does not have, or what cannot be, has its default.
    pub fn read(own: &[Setting], text: &str) -> Self {
        let mut values: Vec<i32> = all(own).map(|setting| setting.default).collect();
        for (name, value) in text.lines().filter_map(|line| line.split_once('=')) {
            let (name, value) = (name.trim(), value.trim());
            let number = || value.parse::<i32>().ok();
            for (i, setting) in all(own).enumerate().filter(|(_, s)| s.name == name) {
                let read = match setting.values {
                    Values::Toggle => number().filter(|n| (0..=1).contains(n)),
                    Values::Choice(names) => {
                        let value = if i == SHAPE && value == "Square" { "Console" } else { value };
                        names.iter().position(|n| *n == value).map(|n| n as i32)
                    }
                    Values::Range(first, last, ..) => {
                        number().filter(|n| (first..=last).contains(n))
                    }
                };
                values[i] = read.unwrap_or(values[i]);
            }
        }
        Self(values)
    }

    /// The settings as a file. Rumble is in it only for a console that rumbles.
    pub fn write(&self, own: &[Setting], rumbles: bool) -> String {
        all(own)
            .zip(&self.0)
            .enumerate()
            .filter(|&(i, _)| is_there(own, i, rumbles))
            .map(|(_, (setting, &value))| match setting.values {
                // By its name, so that new choices can be put anywhere.
                Values::Choice(_) => {
                    format!("{} = {}\n", setting.name, setting.values.show(value))
                }
                _ => format!("{} = {value}\n", setting.name),
            })
            .collect()
    }

    /// The picture's width for its height, when dots that are as wide as they are high make it
    /// `square`. `None` is the window's shape.
    pub fn shape(&self, square: f64) -> Option<f64> {
        match self.0[SHAPE] {
            0 => Some(4.0 / 3.0),
            1 => Some(square),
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
    }];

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
        let main = menu(&own, false);
        assert!(main.iter().all(|(label, _)| *label != "Region"));
        assert_eq!(controls_rows(&own), [("Region", Row::Setting(OWN, own[0].values))]);
    }

    #[test]
    fn settings_are_the_same_after_they_are_written_and_read() {
        let settings = Settings(vec![1, 2, 1, 1, 1, 35, 1, 0]);
        assert_eq!(Settings::read(&OWN_SETTINGS, &settings.write(&OWN_SETTINGS, true)), settings);
        assert_eq!(settings.own(&OWN_SETTINGS), [1]);
        // Without rumble, it is not written, and its default is read
        let text = settings.write(&OWN_SETTINGS, false);
        assert!(!text.contains("rumble"));
        assert_eq!(Settings::read(&OWN_SETTINGS, &text).0[7], 1);
    }

    #[test]
    fn what_cannot_be_is_the_default() {
        let text = "volume = 900\naspect=Square\nodd\nfullscreen = yes\nnew = 4\nregion = 1";
        let read = Settings::read(&OWN_SETTINGS, text);
        assert_eq!(
            read,
            Settings(vec![0, 1, 0, 0, 0, 100, 0, 1]),
            "a choice's number is not its name"
        );
    }

    #[test]
    fn every_setting_is_in_the_menu_and_rumble_only_where_there_is_some() {
        let menu = menu(&OWN_SETTINGS, true);
        for (i, setting) in all(&OWN_SETTINGS).enumerate() {
            assert!(menu.contains(&(setting.label, Row::Setting(i, setting.values))));
        }
        assert_eq!(menu[menu.len() - 5].0, "Rumble", "before the controls");
        let without = super::menu(&OWN_SETTINGS, false);
        assert_eq!(without.len() + 1, menu.len());
        assert!(!without.iter().any(|(label, _)| *label == "Rumble"));
    }

    #[test]
    fn a_file_from_before_rumble_is_read_as_it_was() {
        // What forge wrote at 226274a
        let text = "fullscreen = 1\naspect = Square\nvsync = 0\nshow_fps = 1\nvolume = 40\nregion = Europe\n";
        let read = Settings::read(&OWN_SETTINGS, text);
        assert_eq!(read, Settings(vec![1, 1, 0, 0, 1, 40, 1, 1]));
        // Integer scaling came later: it is written with its default.
        let written =
            text.replace("Square", "Console").replace("vsync", "integer_scale = 0\nvsync");
        assert_eq!(read.write(&OWN_SETTINGS, false), written);
        assert_eq!(named(text).collect::<Vec<_>>()[..2], ["fullscreen", "aspect"]);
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
