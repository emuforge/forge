//! **Both ways at once:** a test console becomes a libretro core ([`forge_libretro::export!`]),
//! and the host plays that core as one of ours. What comes out must be what the console does
//! when it is used directly: its pictures, its sound, its states, its saves and its settings,
//! and the RetroPad reaches its buttons by position.

use std::path::{Path, PathBuf};

use forge_app::screen::Screen;
use forge_app::standalone::{
    Axis, Button, Console, Core, Emulator, Input, Opens, PLAYERS, Setting, Start, Values,
};
use forge_libretro::host::Found;
use forge_libretro::info::Info;

/// A console that shows what it was given.
struct Test {
    frame: u32,
    held: u32,
    axis: i16,
    invert: bool,
    level: i32,
    battery: Vec<u8>,
    sound: Vec<i16>,
}

static BUTTONS: [Button; 3] = [
    Button { name: "a", pad: "east" },
    Button { name: "b", pad: "south" },
    Button { name: "start", pad: "start" },
];

static SETTINGS: [Setting; 2] = [
    Setting {
        name: "invert",
        label: "Invert",
        values: Values::Toggle,
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    },
    Setting {
        name: "level",
        label: "Level",
        values: Values::Range(0, 100, 10, "%"),
        default: 50,
        at_reset: true,
        on_controls: false,
        excludes: "",
        per_game: false,
    },
];

static AXES: [Axis; 1] = [Axis { names: ["left", "right"], pad: "left_x", keys: i16::MAX }];

fn load(game: &[u8], start: &Start) -> Result<Box<dyn Console>, String> {
    // Its id is made from what `data` gives.
    let battery = start.battery(&[7])?.unwrap_or_else(|| vec![0; 8]);
    Ok(Box::new(Test {
        frame: u32::from(game[0]),
        held: 0,
        axis: 0,
        invert: start[0] != 0,
        level: start[1],
        battery,
        sound: Vec::new(),
    }))
}

static EMULATOR: Emulator = Emulator {
    name: "testemu",
    version: "1.0",
    commit: None,
    files: &["tst"],
    buttons: &BUTTONS,
    // So that its own shape, and not 4:3, goes through libretro.
    own_screen: true,
    settings: &SETTINGS,
    help: "",
    load,
};

static CORE: Core = Core { emulator: &EMULATOR, opens: Opens::Files };

forge_libretro::export!(CORE);

impl Console for Test {
    fn data(&self) -> Vec<u8> {
        vec![7]
    }

    fn about(&self) -> (&'static str, String) {
        ("Test", String::new())
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        self.frame += 1;
        self.held = input[0].buttons;
        self.axis = input[0].axes[0];
        if self.held & 4 != 0 {
            self.battery[0] = self.battery[0].wrapping_add(1);
        }
        self.sound =
            (0..1470).map(|i| (self.frame as i16).wrapping_mul(31).wrapping_add(i)).collect();
        Ok(())
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        let dots = screen.pixels(3, 2);
        let invert = if self.invert { 255 } else { 0 };
        let level = self.level as u8;
        for (n, dot) in dots.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let [low, high] = self.axis.to_le_bytes();
            *dot = match n {
                0 => [self.frame as u8, (self.frame >> 8) as u8, self.held as u8, 255],
                1 => [low, high, invert, 255],
                _ => [level, n as u8, 9, 255],
            };
        }
        Ok(())
    }

    fn square(&self) -> f64 {
        1.5
    }

    fn sound(&self) -> &[i16] {
        &self.sound
    }

    fn sound_rate(&self) -> f64 {
        44_100.0
    }

    fn frame_rate(&self) -> f64 {
        60.0
    }

    fn axes(&self) -> &'static [Axis] {
        &AXES
    }

    fn set(&mut self, setting: usize, value: i32) {
        if setting == 0 {
            self.invert = value != 0;
        }
    }

    fn save(&mut self) -> Result<Vec<u8>, String> {
        let mut state = self.frame.to_le_bytes().to_vec();
        state.push(u8::from(self.invert));
        Ok(state)
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        let frame = state.get(..4).ok_or("short")?;
        self.frame = u32::from_le_bytes(frame.try_into().map_err(|_| "short")?);
        self.invert = state.get(4) == Some(&1);
        Ok(())
    }

    fn battery(&self) -> Option<&[u8]> {
        Some(&self.battery)
    }
}

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("forge-libretro-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// What a console shows after a frame: its picture, and its sound.
fn frame(console: &mut dyn Console, input: &[Input; PLAYERS]) -> (Vec<u8>, Vec<i16>) {
    console.step(input).unwrap();
    let (mut memory, mut scratch) = (Vec::new(), Vec::new());
    let mut screen = Screen::in_memory(&mut memory, &mut scratch);
    console.present(&mut screen).unwrap();
    assert!(screen.pixels_put().is_some(), "a new picture each frame");
    (memory, console.sound().to_vec())
}

const NOTHING: [Input; PLAYERS] = [Input { buttons: 0, axes: [0; 4], pressure: [0; 16] }; PLAYERS];

/// The RetroPad's A, which is on the right: the standard pad's `east`.
fn retropad(id: u32) -> [Input; PLAYERS] {
    let mut input = NOTHING;
    input[0].buttons = 1 << id;
    input
}

#[test]
fn a_core_of_ours_through_libretro_is_the_core_itself() {
    let data = folder("data");
    let game = data.join("game.tst");
    std::fs::write(&game, [100]).unwrap();
    let found: &'static Found =
        Box::leak(Box::new(Found::linked(forge_libretro::table!(), "testemu", Info::default())));
    let core = found.core().unwrap();
    let emulator = core.emulator;
    assert_eq!(emulator.name, "testemu_libretro");
    assert_eq!(emulator.files, ["tst", "zip"], "it takes a game out of a ZIP");
    assert_eq!(emulator.buttons.len(), 16, "the RetroPad's");
    let names: Vec<&str> = emulator.settings.iter().map(|s| s.name).collect();
    assert_eq!(names, ["testemu_invert", "testemu_level"]);
    assert!(matches!(emulator.settings[0].values, Values::Toggle));
    let Values::Choice(levels) = emulator.settings[1].values else { panic!("a choice") };
    assert_eq!(levels[5], "50%");
    assert_eq!(emulator.settings[1].default, 5);
    assert!(emulator.settings[1].label.contains("after a reset"));

    // The same frames as the console used directly, with the same settings.
    let host_data = data.join("host");
    let start = Start::in_folder(&[0, 5], &host_data);
    let Opens::Loaded(loader) = core.opens else { panic!("opened by path") };
    let mut through = loader.load(&game, &start).unwrap();
    assert_eq!(through.frame_rate(), 60.0);
    assert_eq!(through.square(), 1.5, "a console with a screen of its own is in its own shape");
    assert_eq!(through.sound_rate(), 44_100.0);
    let mut direct = load(&[100], &Start::for_tests(&[0, 50])).unwrap();
    for _ in 0..5 {
        assert_eq!(frame(&mut *through, &NOTHING), frame(&mut *direct, &NOTHING));
    }

    // The RetroPad's A is `east`, its B `south`, and its start is start.
    let mut shown = |input| frame(&mut *through, &input).0[2];
    assert_eq!(shown(retropad(8)), 0b001, "A is the console's a, on the right");
    assert_eq!(shown(retropad(0)), 0b010, "B is the console's b, at the bottom");
    assert_eq!(shown(retropad(1)), 0, "Y is nothing of this console's");
    // The left stick, past the dead zone, is the console's axis.
    let mut stick = NOTHING;
    stick[0].axes[0] = 20_000;
    let picture = frame(&mut *through, &stick).0;
    let axis = i16::from_le_bytes([picture[4], picture[5]]);
    assert!(axis > 15_000 && axis < 20_000, "{axis}");

    // A state goes back to where it was.
    let state = through.save().unwrap();
    let after: Vec<_> = (0..3).map(|_| frame(&mut *through, &NOTHING)).collect();
    through.load_state(&state).unwrap();
    let again: Vec<_> = (0..3).map(|_| frame(&mut *through, &NOTHING)).collect();
    assert_eq!(after, again);

    // A setting that applies at once does, through the core options.
    through.set(0, 1);
    assert_eq!(frame(&mut *through, &NOTHING).0[6], 255);

    // The game's own save is kept in the front end's save folder, under the emulator's name.
    for _ in 0..3 {
        frame(&mut *through, &retropad(3));
    }
    drop(through);
    let id = forge_app::files::game_id(&[7]);
    let save = host_data.join("saves").join("testemu").join("saves").join(format!("{id}.sav"));
    assert_eq!(std::fs::read(&save).unwrap()[0], 3, "{}", save.display());

    // Loaded again, it has its save, and a second session ends the first.
    let mut first = loader.load(&game, &start).unwrap();
    frame(&mut *first, &NOTHING);
    let mut second = loader.load(&game, &start).unwrap();
    assert!(first.step(&NOTHING).is_err(), "only one libretro core runs at a time");
    frame(&mut *second, &retropad(3));
    drop(first);
    frame(&mut *second, &NOTHING);
    drop(second);
    assert_eq!(std::fs::read(&save).unwrap()[0], 4);
    std::fs::remove_dir_all(&data).unwrap();
}

#[test]
fn a_library_that_is_not_there_is_an_error() {
    // The platform's own name for a library: x_libretro.so, .dylib or .dll.
    let path = format!("/nonexistent/x_libretro{}", std::env::consts::DLL_SUFFIX);
    let found: &'static Found = Box::leak(Box::new(Found::new(Path::new(&path).into())));
    assert!(found.core().err().unwrap().contains("cannot load"));
    assert_eq!(found.name(), "x");
}
