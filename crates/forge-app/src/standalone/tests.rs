//! The app without a window, sound or gamepads: a console that does what its game's data says.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::ffi::OsString;

use super::args::Command;
use super::session::Game;
use super::settings::OWN;
use super::*;
use crate::control;

/// Counts what each thread allocates, so that a test can say that a frame allocates nothing.
struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn count() {
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: it only counts, and leaves the work to the system's allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: as the caller promised.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as the caller promised.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        // SAFETY: as the caller promised.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocations() -> usize {
    ALLOCATIONS.with(Cell::get)
}

/// What the test console was asked, on this thread.
#[derive(Default)]
struct Seen {
    turned_on: usize,
    steps: usize,
    input: [Input; PLAYERS],
    plugs: Vec<(usize, bool)>,
    rumble_reads: usize,
    resets: usize,
    battery_loads: usize,
    /// What a console that runs by itself was told.
    runs: Vec<bool>,
    turned_off: usize,
    /// Whether it has a new picture.
    ready: bool,
    pictures: usize,
}

thread_local! {
    static SEEN: RefCell<Seen> = RefCell::default();
}

fn seen<T>(look: impl FnOnce(&mut Seen) -> T) -> T {
    SEEN.with_borrow_mut(look)
}

static STICK: [Axis; 2] = [
    Axis { names: ["stick_left", "stick_right"], pad: "left_x", keys: 80 * 256 },
    Axis { names: ["stick_down", "stick_up"], pad: "left_y", keys: 80 * 256 },
];

/// A console that does what the words in its game's data say:
/// - `fail`: a frame after the third fails;
/// - `asks`: it asks for its save and the player's own saves for ports 1 and 2, and writes the
///   frame's number into them;
/// - `battery`: it has a save that it does not ask for;
/// - `nosave`: its states are empty;
/// - `reset`: it has a reset button;
/// - `rumble` and `axes`.
struct Test {
    game: Vec<u8>,
    frames: u8,
    battery: Option<Vec<u8>>,
    cards: [Option<Vec<u8>>; 2],
    rgba: Vec<u8>,
}

impl Test {
    fn has(&self, word: &str) -> bool {
        has(&self.game, word)
    }

    fn load(game: &[u8], start: &Start) -> Result<Box<dyn Console>, String> {
        seen(|seen| seen.turned_on += 1);
        let mut test = Self {
            game: game.to_vec(),
            frames: 0,
            battery: None,
            cards: [None, None],
            rgba: vec![9; 4 * 4],
        };
        if test.has("asks") {
            let battery = start.battery(game)?.unwrap_or(vec![0; 4]);
            if battery.len() != 4 {
                return Err(start.wrong_save("it has 4 bytes"));
            }
            test.battery = Some(battery);
            for (port, card) in test.cards.iter_mut().enumerate() {
                *card = Some(start.card(port)?.unwrap_or(vec![0; 8]));
            }
        } else if test.has("battery") {
            test.battery = Some(vec![0; 4]);
        }
        Ok(Box::new(test))
    }
}

fn has(game: &[u8], word: &str) -> bool {
    game.windows(word.len()).any(|w| w == word.as_bytes())
}

impl Console for Test {
    fn data(&self) -> Vec<u8> {
        self.game.clone()
    }

    fn about(&self) -> (&'static str, String) {
        ("Test", String::new())
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        if self.has("fail") && self.frames >= 3 {
            return Err("a fault".into());
        }
        self.frames += 1;
        let frames = self.frames;
        seen(|seen| (seen.steps, seen.input) = (seen.steps + 1, *input));
        if self.has("asks") {
            let saves = self.battery.iter_mut().chain(self.cards.iter_mut().flatten());
            saves.for_each(|save| save[0] = frames);
        }
        Ok(())
    }

    fn draw(&mut self, rgba: &mut Vec<u8>) -> Result<(u32, u32), String> {
        rgba.clone_from(&self.rgba);
        Ok((2, 2))
    }

    fn axes(&self) -> &'static [Axis] {
        if self.has("axes") { &STICK } else { &[] }
    }

    fn rumbles(&self) -> bool {
        self.has("rumble")
    }

    fn rumble(&self, _player: usize) -> f32 {
        seen(|seen| seen.rumble_reads += 1);
        1.0
    }

    fn plug(&mut self, player: usize, plugged: bool) {
        seen(|seen| seen.plugs.push((player, plugged)));
    }

    fn reset(&mut self) -> bool {
        seen(|seen| seen.resets += 1);
        self.has("reset")
    }

    fn square(&self) -> f64 {
        1.0
    }

    fn sound(&self) -> &[i16] {
        &[]
    }

    fn sound_rate(&self) -> f64 {
        48_000.0
    }

    fn frame_rate(&self) -> f64 {
        60.0
    }

    fn set(&mut self, _setting: usize, _value: i32) {}

    fn save(&mut self) -> Result<Vec<u8>, String> {
        if self.has("nosave") {
            return Ok(Vec::new());
        }
        let mut state = vec![self.frames];
        state.extend(self.battery.iter().chain(self.cards.iter().flatten()).flatten());
        Ok(state)
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        let (&frames, mut rest) = state.split_first().ok_or("an empty state")?;
        self.frames = frames;
        for save in self.battery.iter_mut().chain(self.cards.iter_mut().flatten()) {
            let (this, after) = rest.split_at(save.len());
            save.copy_from_slice(this);
            rest = after;
        }
        Ok(())
    }

    fn battery(&self) -> Option<&[u8]> {
        self.battery.as_deref()
    }

    fn load_battery(&mut self, kept: &[u8]) -> bool {
        seen(|seen| seen.battery_loads += 1);
        let fits = kept.len() == 4;
        if fits {
            self.battery = Some(kept.to_vec());
        }
        fits
    }

    fn card(&self, port: usize) -> Option<&[u8]> {
        self.cards.get(port)?.as_deref()
    }
}

static BUTTONS: [Button; 18] = {
    let mut buttons = [Button { name: "", pad: "south" }; 18];
    buttons[0] = Button { name: "a", pad: "south" };
    buttons[17] = Button { name: "c_up", pad: "right_up" };
    let mut i = 1;
    while i < 17 {
        buttons[i] = Button { name: NAMES[i], pad: "none" };
        i += 1;
    }
    buttons
};
const NAMES: [&str; 17] = [
    "", "b1", "b2", "b3", "b4", "b5", "b6", "b7", "b8", "b9", "b10", "b11", "b12", "b13", "b14",
    "b15", "b16",
];

static SETTINGS: [Setting; 1] = [Setting {
    name: "region",
    label: "Region",
    values: Values::Choice(&["Auto", "PAL"]),
    default: 0,
    at_reset: true,
    on_controls: false,
    excludes: "",
    per_game: false,
}];

pub(super) const EMULATOR: Emulator = Emulator {
    name: "test",
    version: "1",
    commit: None,
    files: &["bin"],
    buttons: &BUTTONS,
    own_screen: false,
    settings: &SETTINGS,
    help: "",
    load: Test::load,
};

/// The test console with a screen of its own.
pub(super) const HANDHELD: Emulator = Emulator { own_screen: true, ..EMULATOR };

/// A folder of its own for each test.
fn folder(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("forge-app-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// The app with a game whose data is this, in this folder.
fn app(folder: &Path, game: &str, more: &[&str]) -> Result<App, String> {
    app_of(&EMULATOR, folder, game, more)
}

/// The same with this emulator.
fn app_of(
    emulator: &'static Emulator,
    folder: &Path,
    game: &str,
    more: &[&str],
) -> Result<App, String> {
    let file = folder.join("game.bin");
    std::fs::write(&file, game).unwrap();
    let mut args: Vec<OsString> =
        vec![file.into(), "--data-dir".into(), folder.join("data").into()];
    args.extend(more.iter().map(OsString::from));
    let Ok(Command::Run(options)) = args::parse(args) else { panic!() };
    open(Core { emulator, opens: Opens::Files }, options, Devices::None, MenuBy::Core, None)
}

fn frames(app: &mut App, count: usize) {
    for _ in 0..count {
        app.run_frame();
    }
}

#[test]
fn a_disc_is_opened_each_time_and_only_when_the_console_has_them() {
    static EMULATOR: Emulator = Emulator {
        name: "test",
        version: "1",
        commit: None,
        files: &["bin"],
        buttons: &[],
        own_screen: false,
        settings: &[],
        help: "",
        load: |_, _| Err("a file".into()),
    };
    let folder = folder("disc");
    let sheet = folder.join("a.CUE");
    let text = "FILE \"a.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
    std::fs::write(&sheet, text).unwrap();
    std::fs::write(folder.join("a.bin"), vec![0; 4 * 2352]).unwrap();
    let load: LoadDisc = |disc, _| Err(format!("a disc of {} sectors", disc.sectors()));
    let start = Start::for_tests(&[]);

    let turn_on = |path: &Path, discs| {
        Game::read(path, &EMULATOR, discs)?.turn_on(&EMULATOR, &start).map(|_| ())
    };
    assert_eq!(turn_on(&sheet, Opens::Discs(load)), Err("a disc of 4 sectors".into()));
    assert_eq!(turn_on(&sheet, Opens::Files), Err("a file".into()));
    assert_eq!(turn_on(&folder.join("a.bin"), Opens::Discs(load)), Err("a file".into()));

    // A zip with a disc is one, and a zip with a cartridge is not
    let zip = |name, files: &[(&str, &[u8])]| {
        let path = folder.join(name);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, data) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, data).unwrap();
        }
        zip.finish().unwrap();
        path
    };
    let disc = zip("disc.zip", &[("a.bin", &[0; 5 * 2352]), ("a.cue", text.as_bytes())]);
    assert_eq!(turn_on(&disc, Opens::Discs(load)), Err("a disc of 5 sectors".into()));
    assert_eq!(turn_on(&disc, Opens::Files), Err("a file".into()));
    let cartridge = zip("cartridge.ZIP", &[("a.bin", &[0; 100])]);
    assert_eq!(turn_on(&cartridge, Opens::Discs(load)), Err("a file".into()));

    let game = Game::read(&sheet, &EMULATOR, Opens::Discs(load)).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    let gone = game.turn_on(&EMULATOR, &start).map(|_| ()).unwrap_err();
    assert!(gone.starts_with("cannot read"), "{gone}");

    assert!(args::usage(&EMULATOR, Games::Discs).contains(".chd"));
    assert!(!args::usage(&EMULATOR, Games::Files).contains(".chd"));
}

#[test]
fn a_game_by_its_path_is_opened_by_the_console_each_time() {
    static EMULATOR: Emulator = Emulator {
        name: "test",
        version: "1",
        commit: None,
        files: &["iso"],
        buttons: &[],
        own_screen: false,
        settings: &[],
        help: "",
        load: |_, _| Err("read whole".into()),
    };
    let folder = folder("path");
    let image = folder.join("a.ISO");
    std::fs::write(&image, [0; 16]).unwrap();
    let load: LoadPath = |path, _| Err(format!("opened {}", path.display()));
    let start = Start::for_tests(&[]);
    let game = Game::read(&image, &EMULATOR, Opens::Paths(load)).unwrap();
    let opened = game.turn_on(&EMULATOR, &start).map(|_| ()).unwrap_err();
    assert_eq!(opened, format!("opened {}", image.display()));
    let wrong = Game::read(&folder.join("a.bin"), &EMULATOR, Opens::Paths(load)).err().unwrap();
    assert!(wrong.ends_with("is not a .iso file"), "{wrong}");
    let missing = Game::read(&folder.join("b.iso"), &EMULATOR, Opens::Paths(load)).err().unwrap();
    assert!(missing.starts_with("cannot read"), "{missing}");
    let usage = args::usage(&EMULATOR, Games::Paths);
    assert!(usage.contains("a disc image: a .iso file") && !usage.contains(".zip"), "{usage}");
}

/// A console of the older kind, which has neither form of three methods.
struct Bare;

impl Console for Bare {
    fn data(&self) -> Vec<u8> {
        Vec::new()
    }
    fn about(&self) -> (&'static str, String) {
        ("", String::new())
    }
    fn square(&self) -> f64 {
        1.0
    }
    fn sound(&self) -> &[i16] {
        &[]
    }
    fn sound_rate(&self) -> f64 {
        1.0
    }
    fn frame_rate(&self) -> f64 {
        1.0
    }
    fn set(&mut self, _: usize, _: i32) {}
    fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn battery(&self) -> Option<&[u8]> {
        None
    }
}

/// A console whose games keep nothing but on the player's memory card.
struct Carded(Vec<u8>);

impl Console for Carded {
    fn data(&self) -> Vec<u8> {
        Vec::new()
    }
    fn about(&self) -> (&'static str, String) {
        ("", String::new())
    }
    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        self.0[0] = self.0[0].wrapping_add(input[0].buttons as u8);
        Ok(())
    }
    fn draw(&mut self, rgba: &mut Vec<u8>) -> Result<(u32, u32), String> {
        rgba.resize(4, 0);
        Ok((1, 1))
    }
    fn square(&self) -> f64 {
        1.0
    }
    fn sound(&self) -> &[i16] {
        &[]
    }
    fn sound_rate(&self) -> f64 {
        1.0
    }
    fn frame_rate(&self) -> f64 {
        1.0
    }
    fn set(&mut self, _: usize, _: i32) {}
    fn save(&mut self) -> Result<Vec<u8>, String> {
        Ok(Vec::new())
    }
    fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn battery(&self) -> Option<&[u8]> {
        None
    }
    fn card(&self, port: usize) -> Option<&[u8]> {
        (port == 0).then_some(&self.0)
    }
}

#[test]
fn a_host_keeps_the_memory_card_of_a_console_whose_games_keep_nothing() {
    static CARDED: Emulator = Emulator {
        load: |_, start| Ok(Box::new(Carded(start.card(0)?.unwrap_or_else(|| vec![0; 4])))),
        settings: &[],
        ..EMULATOR
    };
    let core = Core { emulator: &CARDED, opens: Opens::Files };
    let name = format!("game.{}", CARDED.files[0]);
    let mut library =
        crate::library::Library::open_bytes(core, b"x", &name, &serde_json::Map::new()).unwrap();
    // A new card is nothing that a host has to keep.
    assert!(!library.save_data_dirty());
    assert!(library.load_save_data(&[5, 6, 7, 8]));
    assert_eq!(library.save_data(), Some(&[5, 6, 7, 8][..]));
    assert!(!library.save_data_dirty());
    let mut input = [Input::default(); PLAYERS];
    input[0].buttons = 1;
    library.step(&input).unwrap();
    assert!(library.save_data_dirty() && !library.save_data_dirty());
    assert_eq!(library.save_data(), Some(&[6, 6, 7, 8][..]));
}

#[test]
fn a_console_without_either_form_of_a_method_says_which_to_implement_at_its_first_call() {
    let message = |call: fn(&mut Bare)| {
        let panic = std::panic::catch_unwind(|| call(&mut Bare)).unwrap_err();
        panic.downcast_ref::<String>().cloned().unwrap()
    };
    let step = message(|bare| {
        let _ = bare.step(&[Input::default(); PLAYERS]);
    });
    assert!(step.contains("Console::step nor the older Console::run_frame: implement step"));
    let draw = message(|bare| {
        let _ = bare.draw(&mut Vec::new());
    });
    assert!(draw.contains("Console::draw nor the older Console::picture: implement draw"));
    let save = message(|bare| {
        let _ = bare.save();
    });
    assert!(save.contains("Console::save nor the older Console::save_state: implement save"));
    // The app draws the picture when the console is turned on, so it fails then
    static BARE: Emulator = Emulator { load: |_, _| Ok(Box::new(Bare)), ..EMULATOR };
    let folder = folder("bare");
    std::fs::write(folder.join("game.bin"), "").unwrap();
    let args = [folder.join("game.bin").into(), "--data-dir".into(), folder.into()];
    let Ok(Command::Run(options)) = args::parse(args) else { panic!() };
    let opened = std::panic::catch_unwind(|| {
        open(
            Core { emulator: &BARE, opens: Opens::Files },
            options,
            Devices::None,
            MenuBy::Core,
            None,
        )
        .map(|_| ())
    });
    let panic = opened.unwrap_err();
    assert!(panic.downcast_ref::<String>().unwrap().contains("implement draw"));
}

/// A console of the older kind, as the apps before had them.
struct Older {
    held: [u16; PLAYERS],
}

impl Console for Older {
    fn data(&self) -> Vec<u8> {
        Vec::new()
    }
    fn about(&self) -> (&'static str, String) {
        ("", String::new())
    }
    fn run_frame(&mut self, held: [u16; PLAYERS]) {
        self.held = held;
    }
    fn picture(&self, rgba: &mut Vec<u8>) -> (u32, u32) {
        rgba.clear();
        rgba.extend([1, 2, 3, 4]);
        (1, 1)
    }
    fn square(&self) -> f64 {
        1.0
    }
    fn sound(&self) -> &[i16] {
        &[]
    }
    fn sound_rate(&self) -> f64 {
        1.0
    }
    fn frame_rate(&self) -> f64 {
        1.0
    }
    fn set(&mut self, _: usize, _: i32) {}
    fn save_state(&mut self) -> Vec<u8> {
        vec![7]
    }
    fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn battery(&self) -> Option<&[u8]> {
        None
    }
    fn load_battery(&mut self, _: &[u8]) -> bool {
        true
    }
}

#[test]
fn a_console_of_the_older_kind_works_through_the_new_methods() {
    let mut older = Older { held: [0; PLAYERS] };
    let input = Input { buttons: 0x0001_8005, axes: [5; AXES], ..Input::default() };
    older.step(&[input, Input::default(), input, Input::default()]).unwrap();
    assert_eq!(older.held, [0x8005, 0, 0x8005, 0]);
    let mut rgba = Vec::new();
    assert_eq!((older.draw(&mut rgba), rgba), (Ok((1, 1)), vec![1, 2, 3, 4]));
    assert_eq!(older.save(), Ok(vec![7]));
    // And the settings that it was given before are what it is given now
    fn load(_game: &[u8], settings: &[i32]) -> i32 {
        settings[1]
    }
    let new: Load = |game, settings| {
        assert_eq!(load(game, settings), 5);
        Ok(Box::new(Older { held: [0; PLAYERS] }))
    };
    assert!(new(&[], &Start::for_tests(&[4, 5])).is_ok());
}

#[test]
fn a_frame_allocates_nothing_and_does_nothing_for_what_the_console_does_not_have() {
    let folder = folder("lean");
    let counted = allocations();
    drop(std::hint::black_box(vec![1]));
    assert_eq!(allocations(), counted + 1, "the allocator counts");
    for (game, keys) in [("plain", &[][..]), ("axes rumble", &[KeyCode::KeyD, KeyCode::KeyZ][..])] {
        let mut app = app(&folder, game, &[]).unwrap();
        app.keys = keys.to_vec();
        frames(&mut app, 3);
        seen(|seen| *seen = Seen::default());
        let before = allocations();
        frames(&mut app, 2 * KEEP_EVERY as usize);
        assert_eq!(allocations() - before, 0, "{game}");
        seen(|seen| {
            assert_eq!(seen.steps, 2 * KEEP_EVERY as usize);
            assert_eq!((seen.rumble_reads, seen.plugs.len(), seen.resets), (0, 0, 0), "{game}");
        });
    }
}

#[test]
fn keys_move_the_console_s_stick_and_a_stick_held_in_the_menu_is_hidden_until_let_go() {
    let folder = folder("stick");
    let mut app = app(&folder, "axes", &[]).unwrap();
    app.keys = vec![KeyCode::KeyD, KeyCode::KeyW, KeyCode::KeyI, KeyCode::ArrowUp];
    frames(&mut app, 1);
    let input = seen(|seen| seen.input);
    assert_eq!(input[0].axes, [80 * 256, 80 * 256, 0, 0]);
    assert_eq!(input[0].buttons, 1 << 17, "c up is a stick's direction, and up is no button");
    app.hide = true;
    app.keys = vec![KeyCode::KeyD];
    frames(&mut app, 1);
    assert_eq!(seen(|seen| seen.input[0].axes), [0; AXES], "it was held when the menu closed");
    app.keys = vec![KeyCode::KeyA];
    frames(&mut app, 1);
    assert_eq!(seen(|seen| seen.input[0].axes)[0], -80 * 256, "the other way is not hidden");
}

#[test]
fn every_player_is_told_whether_they_are_plugged_in_before_the_first_frame() {
    let folder = folder("plug");
    seen(|seen| seen.plugs.clear());
    let mut app = app(&folder, "plain", &[]).unwrap();
    let plugs = seen(|seen| std::mem::take(&mut seen.plugs));
    assert_eq!(plugs, [(0, true), (1, false), (2, false), (3, false)]);
    app.plug(false);
    assert!(seen(|seen| seen.plugs.is_empty()), "nothing changed");
    app.session.plugged[2] = true;
    app.plug(false);
    assert_eq!(seen(|seen| std::mem::take(&mut seen.plugs)), [(2, false)]);
}

#[test]
fn an_error_stops_the_frames_writes_no_state_and_a_state_from_before_goes_on() {
    let folder = folder("stop");
    let mut app = app(&folder, "fail", &[]).unwrap();
    frames(&mut app, 2);
    app.slot = 1;
    app.save_state();
    seen(|seen| seen.steps = 0);
    frames(&mut app, 10);
    assert_eq!(seen(|seen| seen.steps), 1, "it stopped at the fourth frame");
    assert_eq!(app.session.stopped.as_deref(), Some("a fault"));
    assert!(app.menu.is_open() && !app.quit && app.status() == STOPPED);
    app.slot = 2;
    app.save_state();
    assert!(!app.session.slots.is_used(2), "no state is written");
    app.slot = 1;
    app.load_state();
    assert_eq!((app.session.stopped.as_ref(), app.status()), (None, 0));
    seen(|seen| seen.steps = 0);
    frames(&mut app, 3);
    assert_eq!(seen(|seen| seen.steps), 1, "two frames after the state, it stops again");
    let _ = app.reset();
    assert!(app.session.stopped.is_none(), "a reset turns it on again");

    // With --frames, nobody can choose what to do
    let mut app = self::app(&folder, "fail", &["--frames", "100"]).unwrap();
    frames(&mut app, 10);
    assert!(app.quit && app.status() == STOPPED && !app.menu.is_open());
}

#[test]
fn an_empty_state_is_never_written_as_a_slot() {
    let folder = folder("empty");
    let mut app = app(&folder, "nosave", &[]).unwrap();
    frames(&mut app, 1);
    app.save_state();
    assert!(!app.session.slots.is_used(0));
}

#[test]
fn the_player_s_own_saves_are_kept_after_a_change_and_copied_before_a_state() {
    let folder = folder("cards");
    let data = folder.join("data");
    let card = |port: usize| data.join(format!("cards/port{port}.sav"));
    std::fs::create_dir_all(data.join("cards")).unwrap();
    std::fs::write(card(2), [9; 8]).unwrap();
    let mut app = app(&folder, "asks", &[]).unwrap();
    assert_eq!(app.session.kept.len(), 3, "the battery and two cards");
    app.session.keep_saves();
    assert!(!card(1).exists(), "nothing has changed yet");
    frames(&mut app, 2);
    app.save_state();
    frames(&mut app, 3);
    app.toggle_menu();
    assert_eq!(std::fs::read(card(1)).unwrap()[..2], [5, 0], "written when the menu opens");
    assert_eq!(std::fs::read(card(2)).unwrap()[..2], [5, 9]);
    app.load_state();
    let copy = |port: usize| data.join(format!("cards/port{port}.before-state-0.sav"));
    assert_eq!(std::fs::read(copy(1)).unwrap()[..2], [5, 0]);
    assert_eq!(std::fs::read(copy(2)).unwrap()[..2], [5, 9]);
    assert!(app.line.text(Instant::now(), None).contains("saved games differ"));
    app.session.keep_saves();
    assert_eq!(std::fs::read(card(1)).unwrap()[..2], [2, 0], "the state's from now on");
    // Turned off and on, it has what it had, and not what the files had
    frames(&mut app, 1);
    let _ = app.turn_on_again();
    assert_eq!(app.session.console.card(0).unwrap()[0], 3);
    assert_eq!(std::fs::read(card(1)).unwrap()[0], 3, "kept before");
}

#[test]
fn a_save_that_cannot_be_read_or_used_is_left_alone_and_the_player_told_why() {
    let folder = folder("unreadable");
    let data = folder.join("data");
    std::fs::create_dir_all(data.join("cards/port2.sav")).unwrap();
    let why = app(&folder, "asks", &[]).map(|_| ()).unwrap_err();
    assert!(why.starts_with("cannot read the player's save for port 2"), "{why}");
    std::fs::remove_dir(data.join("cards/port2.sav")).unwrap();
    let id = files::game_id(b"asks");
    std::fs::create_dir_all(data.join("saves")).unwrap();
    std::fs::write(data.join(format!("saves/{id}.sav")), [1; 3]).unwrap();
    let why = app(&folder, "asks", &[]).map(|_| ()).unwrap_err();
    assert!(why.contains("does not fit this game: it has 4 bytes"), "{why}");
    assert_eq!(std::fs::read(data.join(format!("saves/{id}.sav"))).unwrap(), [1; 3]);
    assert!(!data.join("cards/port1.sav").exists());
}

#[test]
fn a_console_that_does_not_ask_gets_its_save_as_before() {
    let folder = folder("older-save");
    let data = folder.join("data");
    let id = files::game_id(b"battery");
    std::fs::create_dir_all(data.join("saves")).unwrap();
    std::fs::write(data.join(format!("saves/{id}.sav")), [4; 4]).unwrap();
    seen(|seen| seen.battery_loads = 0);
    let mut app = app(&folder, "battery", &[]).unwrap();
    assert_eq!(app.session.console.battery(), Some(&[4; 4][..]));
    let _ = app.turn_on_again();
    assert_eq!(app.session.console.battery(), Some(&[4; 4][..]));
    assert_eq!(seen(|seen| seen.battery_loads), 2);
}

#[test]
fn the_reset_button_is_the_console_s_where_it_has_one() {
    let folder = folder("reset");
    for (game, resets, turned_on) in [("reset", 1, 0), ("plain", 1, 1)] {
        let mut app = app(&folder, game, &[]).unwrap();
        seen(|seen| (seen.resets, seen.turned_on) = (0, 0));
        let _ = app.reset();
        assert_eq!(seen(|seen| (seen.resets, seen.turned_on)), (resets, turned_on), "{game}");
        // The key never turns it off and on
        app.press_reset();
        assert_eq!(seen(|seen| seen.turned_on), turned_on, "{game}");
    }
    // A setting that waits for a reset needs the console turned on again
    let mut app = app(&folder, "reset", &[]).unwrap();
    app.change(OWN, 1);
    seen(|seen| (seen.resets, seen.turned_on) = (0, 0));
    let _ = app.reset();
    assert_eq!(seen(|seen| (seen.resets, seen.turned_on)), (0, 1));
    let _ = app.reset();
    assert_eq!(seen(|seen| (seen.resets, seen.turned_on)), (1, 1), "not after that");
}

#[test]
fn rumble_is_a_setting_only_for_a_console_that_rumbles() {
    let folder = folder("rumble");
    let rows = |app: &App| {
        settings::menu(app.session.emulator.settings, app.session.rumbles, |i| {
            app.session.console.shows_setting(i)
        })
        .len()
    };
    let plain = app(&folder, "plain", &[]).unwrap();
    let rumble = app(&folder, "rumble", &[]).unwrap();
    assert_eq!(rows(&rumble), rows(&plain) + 1);
    let mut rumble = rumble;
    rumble.set(settings::rumble(&SETTINGS), 0);
    let text = std::fs::read_to_string(folder.join("data/settings.txt")).unwrap();
    assert!(text.contains("rumble = 0"));
}

#[test]
fn a_console_with_many_settings_has_a_menu() {
    static MANY: [Setting; 30] = [Setting {
        name: "a",
        label: "A",
        values: Values::Toggle,
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    }; 30];
    static MANY_EMULATOR: Emulator = Emulator { settings: &MANY, ..EMULATOR };
    let folder = folder("many");
    std::fs::write(folder.join("game.bin"), "rumble").unwrap();
    let args = [folder.join("game.bin").into(), "--data-dir".into(), folder.into()];
    let Ok(Command::Run(options)) = args::parse(args) else { panic!() };
    let mut app = open(
        Core { emulator: &MANY_EMULATOR, opens: Opens::Files },
        options,
        Devices::None,
        MenuBy::Core,
        None,
    )
    .unwrap();
    app.toggle_menu();
    for _ in 0..50 {
        app.press(Press::Down);
    }
    assert!(app.menu.is_open());
}

#[test]
fn the_menu_scrolls_a_long_value_without_allocating() {
    static LONG: [Setting; 1] = [Setting {
        name: "gpu",
        label: "GPU",
        values: Values::Choice(&["Auto", "Intel(R) Arc(tm) A750 Graphics (DG2) of a long name"]),
        default: 1,
        at_reset: true,
        on_controls: false,
        excludes: "",
        per_game: false,
    }];
    static LONG_EMULATOR: Emulator = Emulator { settings: &LONG, ..EMULATOR };
    let folder = folder("scroll");
    std::fs::write(folder.join("game.bin"), "plain").unwrap();
    let args = [folder.join("game.bin").into(), "--data-dir".into(), folder.into()];
    let Ok(Command::Run(options)) = args::parse(args) else { panic!() };
    let mut app = open(
        Core { emulator: &LONG_EMULATOR, opens: Opens::Files },
        options,
        Devices::None,
        MenuBy::Core,
        None,
    )
    .unwrap();
    app.toggle_menu();
    // Resume, the six settings that every app has, and then the GPU
    for _ in 0..7 {
        app.press(Press::Down);
    }
    app.menu.tick(Duration::ZERO);
    let before = allocations();
    let moved = (0..100).filter(|_| app.menu.tick(Duration::from_millis(200))).count();
    assert_eq!(allocations() - before, 0);
    assert!(moved > 20, "{moved}");
}

#[test]
fn the_render_scale_is_first_after_resume_as_in_xbemu() {
    const SCALE: Values = Values::Choice(&["1x", "2x"]);
    let own = [
        Setting {
            name: "gpu",
            label: "GPU",
            values: Values::Toggle,
            default: 0,
            at_reset: true,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
        Setting {
            name: "render_scale",
            label: "Render scale",
            values: SCALE,
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
    ];
    let labels: Vec<&str> =
        settings::menu(&own, false, |_| true).iter().map(|(label, _)| *label).collect();
    assert_eq!(labels[..4], ["Resume", "Render scale", "Fullscreen", "Aspect"]);
    assert_eq!(labels[7..9], ["Volume", "GPU"]);
    // It keeps its place in the list of values
    let at = settings::menu(&own, false, |_| true)[1].1;
    assert!(matches!(at, forge_menu::Row::Setting(i, _) if i == settings::OWN + 1));
}

/// A console that runs by itself: it has a new picture when [`Seen::ready`] says so, two
/// buttons that say how far they are pressed, a CPU setting, a title, and a state whose large
/// part is kept beside it.
struct Live {
    disk: Vec<u8>,
}

static LIVE_BUTTONS: [Button; 3] = [
    Button { name: "a", pad: "south" },
    Button { name: "b", pad: "east" },
    Button { name: "trigger", pad: "r2" },
];

static LIVE_SETTINGS: [Setting; 1] = [Setting {
    name: "cpu",
    label: "CPU",
    values: Values::Choice(&["Auto", "KVM"]),
    default: 0,
    at_reset: true,
    on_controls: false,
    excludes: "",
    per_game: false,
}];

static LIVE: Emulator = Emulator {
    name: "live",
    version: "1",
    commit: None,
    files: &["bin"],
    buttons: &LIVE_BUTTONS,
    own_screen: false,
    settings: &LIVE_SETTINGS,
    help: "",
    load: |game, start| {
        seen(|seen| seen.turned_on += 1);
        let folder = start.folder("disk")?;
        std::fs::write(folder.join("cpu"), start[0].to_string()).map_err(|e| e.to_string())?;
        Ok(Box::new(Live { disk: game.to_vec() }))
    },
};

impl Console for Live {
    fn data(&self) -> Vec<u8> {
        b"live".to_vec()
    }

    fn about(&self) -> (&'static str, String) {
        ("Live", String::new())
    }

    fn pace(&self) -> Pace {
        Pace::Own
    }

    fn run(&mut self, running: bool) {
        seen(|seen| seen.runs.push(running));
    }

    fn turn_off(&mut self) {
        seen(|seen| seen.turned_off += 1);
    }

    fn title(&self) -> Option<String> {
        Some("Live Title".into())
    }

    fn analog(&self) -> &'static [usize] {
        &[2, 0]
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        seen(|seen| (seen.steps, seen.input) = (seen.steps + 1, *input));
        Ok(())
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        if seen(|seen| std::mem::take(&mut seen.ready)) {
            seen(|seen| seen.pictures += 1);
            screen.pixels(1, 1).copy_from_slice(&[1, 2, 3, 255]);
        }
        Ok(())
    }

    fn square(&self) -> f64 {
        16.0 / 9.0
    }

    fn sound(&self) -> &[i16] {
        &[]
    }

    fn sound_rate(&self) -> f64 {
        48_000.0
    }

    fn frame_rate(&self) -> f64 {
        60.0
    }

    fn set(&mut self, _: usize, _: i32) {}

    fn save_into(&mut self, files: &Path) -> Result<(Vec<u8>, Vec<String>), String> {
        std::fs::write(files.join("disk"), &self.disk).map_err(|e| e.to_string())?;
        Ok((b"state".to_vec(), vec!["disk".into()]))
    }

    fn load_from(&mut self, state: &[u8], files: Option<&Path>) -> Result<(), String> {
        let files = files.ok_or("a slot's state needs its files")?;
        assert_eq!(state, b"state");
        self.disk = std::fs::read(files.join("disk")).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
        Err("a slot's state needs its files".into())
    }

    fn battery(&self) -> Option<&[u8]> {
        None
    }
}

fn live(folder: &Path, more: &[&str]) -> Result<App, String> {
    let file = folder.join("disc.bin");
    std::fs::write(&file, "a hard disk").unwrap();
    let mut args: Vec<OsString> =
        vec![file.into(), "--data-dir".into(), folder.join("data").into()];
    args.extend(more.iter().map(OsString::from));
    let Ok(Command::Run(options)) = args::parse(args) else { panic!() };
    open(Core { emulator: &LIVE, opens: Opens::Files }, options, Devices::None, MenuBy::Core, None)
}

#[test]
fn a_console_that_runs_by_itself_is_shown_only_what_is_new_and_stopped_by_the_menu() {
    let folder = folder("live");
    seen(|seen| *seen = Seen::default());
    let mut app = live(&folder, &[]).unwrap();
    assert_eq!(app.session.name, "Live Title");
    assert_eq!(
        (app.session.settings.0[VSYNC], app.session.settings.0[SHAPE]),
        (0, 1),
        "its own shape"
    );
    frames(&mut app, 3);
    assert_eq!((app.frames, seen(|seen| seen.steps)), (0, 3), "no picture, no frame");
    seen(|seen| seen.ready = true);
    frames(&mut app, 2);
    assert_eq!((app.frames, seen(|seen| seen.pictures)), (1, 1));
    // No fast forward
    app.key(KeyCode::Tab, true, false);
    frames(&mut app, 1);
    assert_eq!(seen(|seen| seen.steps), 6);
    app.key(KeyCode::Tab, false, false);
    app.toggle_menu();
    app.press(Press::Close);
    assert_eq!(seen(|seen| seen.runs.clone()), [false, true]);
    // What the player chose is kept
    app.change(SHAPE, 0);
    let again = live(&folder, &[]).unwrap();
    assert_eq!(again.session.settings.0[SHAPE], 0);
}

#[test]
fn a_console_that_runs_by_itself_is_turned_off_before_it_is_turned_on_again() {
    let folder = folder("live-again");
    seen(|seen| *seen = Seen::default());
    let mut app = live(&folder, &[]).unwrap();
    let _ = app.turn_on_again();
    assert_eq!(seen(|seen| (seen.turned_on, seen.turned_off)), (2, 1));
    assert!(app.session.stopped.is_none());
}

#[test]
fn cpu_is_for_one_run_and_the_console_has_a_folder_of_its_own() {
    let folder = folder("live-cpu");
    let app = live(&folder, &["--cpu", "KVM"]).unwrap();
    assert_eq!(app.session.settings.0[settings::OWN], 1);
    assert_eq!(app.session.saved.0[settings::OWN], 0, "it is not saved");
    assert_eq!(std::fs::read_to_string(folder.join("data/disk/cpu")).unwrap(), "1");
    drop(app);
    let wrong = live(&folder, &["--cpu", "z80"]).err().unwrap();
    assert_eq!(wrong, "--cpu is one of: auto, kvm");
}

#[test]
fn a_slot_keeps_a_console_s_large_files_beside_its_state() {
    let folder = folder("live-store");
    let mut app = live(&folder, &[]).unwrap();
    app.slot = 4;
    app.save_state();
    assert!(app.session.slots.is_used(4));
    app.load_state();
    let files = app.session.slots.files().unwrap();
    assert_eq!(std::fs::read(files.join("disk")).unwrap(), b"a hard disk");
    assert!(app.line.text(Instant::now(), None).starts_with("Loaded slot 4"));
}

#[test]
fn pressure_comes_from_the_keys_and_is_hidden_with_its_button_after_the_menu() {
    let folder = folder("live-pressure");
    seen(|seen| *seen = Seen::default());
    let mut app = live(&folder, &[]).unwrap();
    app.keys = vec![KeyCode::KeyE, KeyCode::KeyZ];
    frames(&mut app, 1);
    let input = seen(|seen| seen.input[0]);
    assert_eq!((input.buttons, &input.pressure[..3]), (0b101, &[255, 255, 0][..]));
    app.toggle_menu();
    app.press(Press::Close);
    frames(&mut app, 1);
    let input = seen(|seen| seen.input[0]);
    assert_eq!((input.buttons, &input.pressure[..2]), (0, &[0, 0][..]), "held from the menu");
}

/// A call as JSON, and its answer.
fn call(app: &mut App, call: serde_json::Value) -> Result<serde_json::Value, control::Error> {
    let serde_json::Value::Object(call) = call else { panic!("a call is an object") };
    control::answer(app, &call)
}

#[test]
fn the_calls_do_what_the_menu_and_the_keys_do() {
    use serde_json::json;
    let folder = folder("calls");
    let mut app = app(&folder, "asks", &[]).unwrap();
    frames(&mut app, 2);
    let hello = call(&mut app, json!({"call": "hello"})).unwrap();
    assert_eq!(hello["interface"], control::INTERFACE);
    assert_eq!(hello["emulator"]["name"], "test");
    let settings = call(&mut app, json!({"call": "settings"})).unwrap();
    let region = settings.as_array().unwrap().iter().find(|s| s["id"] == "region").unwrap();
    assert_eq!((&region["owner"], &region["value"]), (&json!("core"), &json!("Auto")));
    let volume = settings.as_array().unwrap().iter().find(|s| s["id"] == "volume").unwrap();
    assert_eq!((&volume["owner"], &volume["kind"]), (&json!("app"), &json!("range")));
    // A setting is changed by what a player sees, and kept as the menu keeps it.
    let set = call(&mut app, json!({"call": "set", "setting": "region", "value": "pal"})).unwrap();
    assert_eq!(set["waits"], true);
    assert_eq!(app.session.settings.0[OWN], 1);
    let text = std::fs::read_to_string(folder.join("data/settings.txt")).unwrap();
    assert!(text.contains("region = PAL"), "{text}");
    let wrong =
        call(&mut app, json!({"call": "set", "setting": "volume", "value": 7})).unwrap_err();
    assert_eq!(wrong.code, control::Code::BadRequest);
    // States, by slot and by file.
    let empty = call(&mut app, json!({"call": "load_state", "slot": 4})).unwrap_err();
    assert_eq!(empty.code, control::Code::EmptySlot);
    call(&mut app, json!({"call": "save_state", "slot": 4})).unwrap();
    assert!(app.session.is_used(4));
    let file = folder.join("a.state");
    call(&mut app, json!({"call": "save_state", "path": file})).unwrap();
    frames(&mut app, 3);
    call(&mut app, json!({"call": "load_state", "path": file})).unwrap();
    let slots = call(&mut app, json!({"call": "slots"})).unwrap();
    assert_eq!(slots.as_array().unwrap().len(), 10);
    assert_eq!((&slots[4]["used"], &slots[3]["used"]), (&json!(true), &json!(false)));
    let paths = call(&mut app, json!({"call": "paths"})).unwrap();
    assert!(paths["save"].as_str().unwrap().ends_with(".sav"));
    assert_eq!(paths["cards"].as_array().unwrap().len(), 2);
    // Pausing holds the game, and the menu's reset is there.
    assert_eq!(call(&mut app, json!({"call": "pause"})).unwrap()["paused"], true);
    assert!(app.halted());
    assert_eq!(call(&mut app, json!({"call": "resume"})).unwrap()["paused"], false);
    let reset = call(&mut app, json!({"call": "reset"})).unwrap();
    assert_eq!(reset["how"], "power", "the test console has no reset button");
    let shot = folder.join("shot.png");
    call(&mut app, json!({"call": "screenshot", "path": shot})).unwrap();
    assert!(std::fs::read(&shot).unwrap().starts_with(b"\x89PNG"));
    let none = call(&mut app, json!({"call": "read_memory", "region": "ram", "address": 0}));
    assert_eq!(none.unwrap_err().code, control::Code::NotSupported);
    assert_eq!(call(&mut app, json!({"call": "fly"})).unwrap_err().code, control::Code::BadRequest);
    // Synthetic controller input via `press` and `input`.
    let pressed = call(&mut app, json!({"call": "press", "button": "a", "frames": 2})).unwrap();
    assert_eq!(pressed["buttons"], json!(["a"]));
    assert_eq!(pressed["frames"], 2);
    assert_eq!(app.input()[0].buttons & 1, 1);
    frames(&mut app, 2);
    assert_eq!(app.input()[0].buttons & 1, 1, "still held until the release frame runs");
    frames(&mut app, 1);
    assert_eq!(app.input()[0].buttons & 1, 0, "auto-released after frames elapsed");
    let held = call(&mut app, json!({"call": "input", "buttons": ["a", "b1"]})).unwrap();
    assert_eq!(held["buttons"], json!(["a", "b1"]));
    assert_eq!(app.input()[0].buttons & 0b11, 0b11);
    frames(&mut app, 3);
    assert_eq!(app.input()[0].buttons & 0b11, 0b11, "held without timeout persists");
    call(&mut app, json!({"call": "input"})).unwrap();
    assert_eq!(app.input()[0].buttons, 0, "empty input clears synthetic buttons");
    assert_eq!(
        call(&mut app, json!({"call": "press", "button": "nonexistent"})).unwrap_err().code,
        control::Code::BadRequest
    );
    call(&mut app, json!({"call": "quit"})).unwrap();
    assert!(app.quit);
}

#[cfg(unix)]
#[test]
fn a_socket_answers_calls_and_tells_what_happened_and_only_the_user_can_open_it() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    let folder = folder("socket");
    let socket = folder.join("test.sock");
    let control = format!("--control={}", socket.display());
    let mut app = app(&folder, "plain", &[&control]).unwrap();
    let mode = std::fs::metadata(&socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let mut stream = UnixStream::connect(&socket).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    writeln!(stream, r#"{{"id": 1, "call": "save_state", "slot": 1}}"#).unwrap();
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
    // The call is answered at the app's next turn, after the socket's thread has it.
    let began = Instant::now();
    while !app.session.is_used(1) && began.elapsed() < Duration::from_secs(5) {
        app.serve();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut next =
        || -> serde_json::Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    // It may be told that the game started, if its connection came before the app's first turn.
    let mut first = next();
    if first["event"] == "game_started" {
        first = next();
    }
    assert_eq!(first, serde_json::json!({"id": 1, "ok": {"slot": 1}}));
    assert_eq!(next(), serde_json::json!({"event": "state_saved", "slot": 1}));
    drop(app);
    assert!(!socket.exists(), "it is removed at the end");
}

#[test]
fn a_setting_of_files_offers_the_files_in_its_folder_after_its_own_choices_and_keeps_them_by_name()
{
    use super::settings::Settings;
    use forge_menu::Files;
    static OWN_FILES: [Setting; 1] = [Setting {
        name: "palette",
        label: "Palette",
        values: Values::Files(Files::new(&["Own", "Other"], "palettes")),
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    }];
    static WITH_FILES: Emulator = Emulator { settings: &OWN_FILES, ..EMULATOR };
    let files_of = |emulator: &Emulator| match emulator.settings[0].values {
        Values::Files(files) => files,
        _ => panic!("files"),
    };
    let data = folder("files");
    // The folder is made, and has none yet
    let found = find_files(&WITH_FILES, &data);
    let palettes = data.join("palettes");
    assert!(palettes.is_dir() && files_of(found).found.is_empty());

    // Files by name in any case, and not what is hidden or a folder; a link to a file is one
    for name in ["b.pal", "A.pal", ".hidden"] {
        std::fs::write(palettes.join(name), name).unwrap();
    }
    std::fs::create_dir(palettes.join("folder")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(palettes.join("b.pal"), palettes.join("c.pal")).unwrap();
    let found = find_files(&WITH_FILES, &data);
    let files = files_of(found);
    let names: &[&str] =
        if cfg!(unix) { &["A.pal", "b.pal", "c.pal"] } else { &["A.pal", "b.pal"] };
    assert_eq!(files.found, names);
    assert_eq!((files.path(1), files.path(3)), (None, Some(palettes.join("b.pal"))));
    // Once found, they stay; an emulator without files is as it was
    assert!(std::ptr::eq(find_files(found, &data), found));
    assert!(std::ptr::eq(find_files(&EMULATOR, &data), &EMULATOR));

    // The console gets them with its settings
    let start = Start::for_tests(&[3]).with_settings(found.settings);
    assert_eq!((start.files(0), start.files(1)), (Some(files), None));
    assert_eq!(Start::for_tests(&[3]).files(0), None);

    // A file is kept by its name, and is the same file when another comes before it
    let mut settings = Settings::read(found, "");
    settings.0[OWN] = 3;
    let text = settings.write(found.settings, false);
    assert!(text.contains("palette = b.pal\n"), "{text}");
    std::fs::write(palettes.join("0.pal"), "").unwrap();
    let again = find_files(&WITH_FILES, &data);
    assert_eq!(files_of(again).name(Settings::read(again, &text).0[OWN]), Some("b.pal"));
    // and the default when it is gone
    std::fs::remove_file(palettes.join("b.pal")).unwrap();
    let gone = find_files(&WITH_FILES, &data);
    assert_eq!(Settings::read(gone, &text).0[OWN], 0);
    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn a_per_game_setting_sticks_to_its_game_and_stays_out_of_global_settings() {
    use forge_menu::Files;
    static PER_GAME_FILES: [Setting; 1] = [Setting {
        name: "overlay",
        label: "Overlay",
        values: Values::Files(Files::new(&["None"], "overlays")),
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: true,
    }];
    static WITH_OVERLAY: Emulator = Emulator { settings: &PER_GAME_FILES, ..EMULATOR };

    let data = folder("per-game");
    let overlays = data.join("overlays");
    std::fs::create_dir_all(&overlays).unwrap();
    for name in ["alpha.ovr", "beta.ovr"] {
        std::fs::write(overlays.join(name), name).unwrap();
    }

    let game_a = data.join("game_a.bin");
    let game_b = data.join("game_b.bin");
    std::fs::write(&game_a, b"GAME-A-BYTES").unwrap();
    std::fs::write(&game_b, b"GAME-B-BYTES").unwrap();

    // Pick alpha.ovr (index 1) for Game A: saved under games/<idA>.txt, NOT settings.txt.
    let mut sess_a = Session::open(
        Core { emulator: &WITH_OVERLAY, opens: Opens::Files },
        &game_a,
        &data,
        true,
        &[],
        Waker::none(),
    )
    .unwrap();
    assert_eq!(sess_a.settings.0[OWN], 0);
    sess_a.set(OWN, 1);
    assert_eq!(sess_a.settings.0[OWN], 1);
    let global_text = std::fs::read_to_string(data.join("settings.txt")).unwrap_or_default();
    assert!(!global_text.contains("overlay ="), "global settings must not store per_game keys");
    let id_a = sess_a.id.clone();
    drop(sess_a);

    // Game B starts at None (0) and remembers beta.ovr (2) independently.
    let mut sess_b = Session::open(
        Core { emulator: &WITH_OVERLAY, opens: Opens::Files },
        &game_b,
        &data,
        true,
        &[],
        Waker::none(),
    )
    .unwrap();
    assert_eq!(sess_b.settings.0[OWN], 0);
    sess_b.set(OWN, 2);
    drop(sess_b);

    // Reopening Game A restores alpha.ovr (1), even if the file was renamed!
    let renamed_a = data.join("renamed_a.bin");
    std::fs::rename(&game_a, &renamed_a).unwrap();
    let sess_a2 = Session::open(
        Core { emulator: &WITH_OVERLAY, opens: Opens::Files },
        &renamed_a,
        &data,
        true,
        &[],
        Waker::none(),
    )
    .unwrap();
    assert_eq!(sess_a2.id, id_a);
    assert_eq!(sess_a2.settings.0[OWN], 1);
    drop(sess_a2);

    // Removing alpha.ovr falls back cleanly to None (0).
    std::fs::remove_file(overlays.join("alpha.ovr")).unwrap();
    let sess_a3 = Session::open(
        Core { emulator: &WITH_OVERLAY, opens: Opens::Files },
        &renamed_a,
        &data,
        true,
        &[],
        Waker::none(),
    )
    .unwrap();
    assert_eq!(sess_a3.settings.0[OWN], 0);

    let _ = std::fs::remove_dir_all(data);
}

#[test]
fn a_console_with_a_screen_of_its_own_starts_in_its_own_shape_and_others_at_four_by_three() {
    use serde_json::json;
    for (emulator, shape, name) in [(&HANDHELD, 1, "Console"), (&EMULATOR, 0, "4:3")] {
        let folder = folder(&format!("own-screen-{name}").replace(':', "x"));
        let mut app = app_of(emulator, &folder, "game", &[]).unwrap();
        assert_eq!(app.session.settings.0[SHAPE], shape, "{name}");
        let settings = call(&mut app, json!({"call": "settings"})).unwrap();
        let aspect = settings.as_array().unwrap().iter().find(|s| s["id"] == "aspect").unwrap();
        assert_eq!((&aspect["default"], &aspect["value"]), (&json!(name), &json!(name)));
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[test]
fn an_aspect_that_the_player_saved_stays_as_it_is_for_a_console_with_a_screen_of_its_own() {
    let folder = folder("own-screen-saved");
    std::fs::create_dir_all(folder.join("data")).unwrap();
    std::fs::write(folder.join("data/settings.txt"), "aspect = 4:3\n").unwrap();
    let app = app_of(&HANDHELD, &folder, "game", &[]).unwrap();
    assert_eq!(app.session.settings.0[SHAPE], 0);
    drop(app);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn the_window_that_picks_a_game_shows_the_files_that_the_app_opens() {
    assert_eq!(args::game_kinds(&EMULATOR, Games::Files), ["bin", "zip"]);
    assert_eq!(args::game_kinds(&EMULATOR, Games::Discs), ["bin", "zip", "cue", "chd", "m3u"]);
    assert_eq!(args::game_kinds(&EMULATOR, Games::Paths), ["bin"]);
}

#[test]
fn open_bytes_unpacks_zip_passes_raw_zip_for_zip_cores_and_opens_chd_in_memory() {
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    let make_zip = |files: &[(&str, &[u8])]| -> Vec<u8> {
        let mut cur = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cur);
            for &(name, data) in files {
                z.start_file(name, SimpleFileOptions::default()).unwrap();
                z.write_all(data).unwrap();
            }
            z.finish().unwrap();
        }
        cur.into_inner()
    };

    // 1) Standard core: deflated .zip is unpacked and Start::game_name() receives the inner name.
    static RECORD_NAME: Emulator = Emulator {
        files: &["bin"],
        load: |game, start| {
            assert_eq!(game, b"rom-bytes");
            assert_eq!(start.game_name(), Some("inner (Europe).bin"));
            Test::load(game, start)
        },
        ..EMULATOR
    };
    let zipped = make_zip(&[("inner (Europe).bin", b"rom-bytes")]);
    let session = Session::open_bytes(
        Core { emulator: &RECORD_NAME, opens: Opens::Files },
        &zipped,
        "a.zip",
        &[],
    )
    .unwrap();
    assert_eq!(session.game_name, "inner (Europe).bin");

    // 2) Core that handles .zip natively (e.g. MAME Neo Geo sets): raw .zip bytes pass through.
    static RAW_ZIP: Emulator = Emulator {
        files: &["neo", "zip"],
        load: |game, start| {
            assert!(forge_zip::is_zip(game));
            assert_eq!(start.game_name(), Some("mslug.zip"));
            Test::load(game, start)
        },
        ..EMULATOR
    };
    let mame_zip = make_zip(&[("201-p1.rom", b"p1"), ("201-c1.rom", b"c1")]);
    Session::open_bytes(
        Core { emulator: &RAW_ZIP, opens: Opens::Files },
        &mame_zip,
        "mslug.zip",
        &[],
    )
    .unwrap();

    // 3) Zipped .cue/.bin is rejected with a clear message telling callers to use .chd.
    let cue_zip = make_zip(&[("game.cue", b"FILE \"game.bin\" BINARY\n"), ("game.bin", &[0; 64])]);
    let err = Session::open_bytes(
        Core { emulator: &RECORD_NAME, opens: Opens::Files },
        &cue_zip,
        "disc.zip",
        &[],
    )
    .err()
    .unwrap();
    assert!(err.contains("zipped disc images are not supported"), "{err}");

    // 4) In-memory .chd opens through Opens::Discs and survives a hard reset.
    let chd_bytes = {
        use ::chd::metadata::KnownMetadata;
        use ::chd::write::{ChdWriteOptions, ChdWriter};
        let stride = forge_disc::SECTOR + 96;
        let mut raw = vec![0u8; 4 * stride];
        raw[0..4].copy_from_slice(b"DISC");
        let opts = ChdWriteOptions::cd().logical_bytes(raw.len() as u64);
        let hunk = opts.sizes().0 as usize;
        raw.resize(raw.len().next_multiple_of(hunk), 0);
        let mut w = ChdWriter::new(Cursor::new(Vec::new()), opts).unwrap();
        for chunk in raw.chunks(hunk) {
            w.write_hunk(chunk).unwrap();
        }
        let meta = "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:4 PREGAP:0 PGTYPE:MODE1 PGSUB:RW POSTGAP:0\0";
        w.add_metadata(KnownMetadata::CdRomTrack2, meta.as_bytes(), true).unwrap();
        w.finish().unwrap().into_inner()
    };
    fn load_disc(mut disc: forge_disc::Disc, start: &Start) -> Result<Box<dyn Console>, String> {
        assert_eq!(disc.tracks().len(), 1);
        assert_eq!(start.game_name(), Some("game (USA).chd"));
        let mut sec = [0u8; forge_disc::SECTOR];
        disc.read(0, &mut sec).unwrap();
        assert_eq!(&sec[0..4], b"DISC");
        Test::load(&sec[0..4], start)
    }
    let mut disc_session = Session::open_bytes(
        Core { emulator: &RAW_ZIP, opens: Opens::Discs(load_disc) },
        &chd_bytes,
        "game (USA).chd",
        &[],
    )
    .unwrap();
    assert!(disc_session.turn_on_again().is_ok());

    // 5) Deduplication in game_kinds, libretro::kinds, and control::hello_core.
    assert_eq!(args::game_kinds(&RAW_ZIP, Games::Discs), ["neo", "zip", "cue", "chd", "m3u"]);
    let hello =
        crate::control::hello_core(Core { emulator: &RAW_ZIP, opens: Opens::Discs(load_disc) });
    let files: Vec<&str> = hello["emulator"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(files.contains(&"neo") && files.contains(&"chd") && files.contains(&"zip"));
    assert_eq!(files.iter().filter(|&&f| f == "zip").count(), 1);
}

#[test]
fn card_generation_skips_unchanged_periodic_saves_and_persists_when_bumped() {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    struct GenCardConsole {
        card: Vec<u8>,
        generation: Arc<AtomicU64>,
    }

    impl Console for GenCardConsole {
        fn data(&self) -> Vec<u8> {
            b"gencard".to_vec()
        }
        fn about(&self) -> (&'static str, String) {
            ("GenCard", String::new())
        }
        fn step(&mut self, _: &[Input; PLAYERS]) -> Result<(), String> {
            Ok(())
        }
        fn present(&mut self, _: &mut Screen<'_>) -> Result<(), String> {
            Ok(())
        }
        fn square(&self) -> f64 {
            4.0 / 3.0
        }
        fn sound(&self) -> &[i16] {
            &[]
        }
        fn sound_rate(&self) -> f64 {
            48_000.0
        }
        fn frame_rate(&self) -> f64 {
            60.0
        }
        fn set(&mut self, _: usize, _: i32) {}
        fn save(&mut self) -> Result<Vec<u8>, String> {
            Ok(vec![1])
        }
        fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn battery(&self) -> Option<&[u8]> {
            None
        }
        fn card(&self, port: usize) -> Option<&[u8]> {
            if port == 0 {
                CARD_READS.fetch_add(1, Ordering::Relaxed);
                Some(&self.card)
            } else {
                None
            }
        }
        fn card_generation(&self, port: usize) -> Option<u64> {
            (port == 0).then(|| self.generation.load(Ordering::Acquire))
        }
        fn write_memory(&mut self, _: usize, at: u64, from: &[u8]) -> Result<(), String> {
            let at = at as usize;
            self.card[at..at + from.len()].copy_from_slice(from);
            self.generation.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }
    }

    static CARD_READS: AtomicUsize = AtomicUsize::new(0);
    static GEN_EMU: Emulator = Emulator {
        name: "gencard",
        version: "0",
        commit: None,
        files: &["bin"],
        buttons: &[Button { name: "a", pad: "south" }],
        own_screen: false,
        settings: &[],
        help: "",
        load: |_, start| {
            let initial = start.card(0)?.unwrap_or_else(|| vec![0u8; 4096]);
            Ok(Box::new(GenCardConsole { card: initial, generation: Arc::new(AtomicU64::new(0)) }))
        },
    };
    CARD_READS.store(0, Ordering::Relaxed);

    let folder = folder("card-gen");
    let rom = folder.join("game.bin");
    let data = folder.join("data");
    std::fs::write(&rom, b"rom").unwrap();

    let mut session = Session::open(
        Core { emulator: &GEN_EMU, opens: Opens::Files },
        &rom,
        &data,
        false,
        &[],
        Waker::none(),
    )
    .unwrap();
    let card_path = data.join("cards/port1.sav");
    let reads_after_open = CARD_READS.load(Ordering::Relaxed);

    // Unchanged generation must skip touching the card buffer or writing disk.
    session.keep_saves_async();
    session.keep_saves();
    assert_eq!(
        CARD_READS.load(Ordering::Relaxed),
        reads_after_open,
        "unchanged generation must skip reading the card buffer"
    );
    assert!(!card_path.exists(), "unchanged card must not write to disk");

    // Mutate card via write_memory (which bumps generation) -> keep_saves_async persists it.
    session.console().write_memory(0, 0, b"PS2!").unwrap();
    session.keep_saves_async();
    // Flush via synchronous keep_saves before reading file back.
    session.keep_saves();
    assert!(CARD_READS.load(Ordering::Relaxed) > reads_after_open);
    let saved = std::fs::read(&card_path).unwrap();
    assert_eq!(&saved[0..4], b"PS2!");

    // Simulate a failed background save (target path blocked by a directory):
    // subsequent keep_saves() must retry and succeed without another generation bump.
    std::fs::remove_file(&card_path).unwrap();
    std::fs::create_dir(&card_path).unwrap();
    session.console().write_memory(0, 0, b"RTRY").unwrap();
    session.keep_saves_async();
    // Block until the failing background write joins, then remove the directory blocker.
    session.keep_saves();
    assert!(card_path.is_dir(), "blocked save must leave directory untouched");
    std::fs::remove_dir(&card_path).unwrap();
    session.keep_saves();
    let retried = std::fs::read(&card_path).unwrap();
    assert_eq!(&retried[0..4], b"RTRY");
}

#[test]
fn short_six_character_canonical_game_id_opens_and_names_screenshots_without_panicking() {
    struct ShortIdConsole;
    impl Console for ShortIdConsole {
        fn data(&self) -> Vec<u8> {
            b"gc-disc".to_vec()
        }
        fn about(&self) -> (&'static str, String) {
            ("GameCube", "GM4E01".to_owned())
        }
        fn step(&mut self, _: &[Input; PLAYERS]) -> Result<(), String> {
            Ok(())
        }
        fn present(&mut self, _: &mut Screen<'_>) -> Result<(), String> {
            Ok(())
        }
        fn square(&self) -> f64 {
            4.0 / 3.0
        }
        fn sound(&self) -> &[i16] {
            &[]
        }
        fn sound_rate(&self) -> f64 {
            48_000.0
        }
        fn frame_rate(&self) -> f64 {
            60.0
        }
        fn set(&mut self, _: usize, _: i32) {}
        fn save(&mut self) -> Result<Vec<u8>, String> {
            Ok(vec![1])
        }
        fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn battery(&self) -> Option<&[u8]> {
            None
        }
        fn game_id(&self) -> Option<String> {
            Some("gm4e01".to_owned())
        }
        fn title(&self) -> Option<String> {
            Some("Mario Kart Double Dash!".to_owned())
        }
    }

    static SHORT_ID_EMU: Emulator = Emulator {
        name: "gcemu",
        version: "0.1.0",
        commit: None,
        files: &["bin"],
        buttons: &[Button { name: "a", pad: "south" }],
        own_screen: false,
        settings: &[],
        help: "",
        load: |_, _| Ok(Box::new(ShortIdConsole)),
    };

    let folder = folder("short-id");
    let rom = folder.join("game.bin");
    let data = folder.join("data");
    std::fs::write(&rom, b"gc-disc").unwrap();

    // 1. Disk-backed standalone session must open without slicing past length 6.
    let session = Session::open(
        Core { emulator: &SHORT_ID_EMU, opens: Opens::Files },
        &rom,
        &data,
        false,
        &[],
        Waker::none(),
    )
    .unwrap();
    assert_eq!(session.id(), "gm4e01");
    assert_eq!(session.short_id(), "gm4e01");

    // 2. In-memory session must also open cleanly with a 6-character id.
    let mem_session = Session::open_bytes(
        Core { emulator: &SHORT_ID_EMU, opens: Opens::Files },
        b"gc-disc",
        "game.bin",
        &[],
    )
    .unwrap();
    assert_eq!(mem_session.short_id(), "gm4e01");

    // 3. Standalone App screenshot_name and control Control::screenshot_file must not panic.
    let app = app_of(&SHORT_ID_EMU, &folder, "gc-disc", &[]).unwrap();
    assert_eq!(app.screenshot_name(), "gcemu-gm4e01-000000");
    assert!(control::Control::screenshot_file(&app).ends_with("gcemu-gm4e01-000000.png"));
}

#[test]
fn load_own_save_restarts_start_battery_cores_and_per_port_cards_round_trip() {
    struct StartSaveConsole {
        battery: Vec<u8>,
        cards: [Vec<u8>; 2],
    }

    impl Console for StartSaveConsole {
        fn data(&self) -> Vec<u8> {
            b"rom-bytes".to_vec()
        }
        fn about(&self) -> (&'static str, String) {
            ("test", "test".into())
        }
        fn step(&mut self, _: &[Input; PLAYERS]) -> Result<(), String> {
            self.battery[0] = self.battery[0].wrapping_add(1);
            self.cards[1][0] = self.cards[1][0].wrapping_add(1);
            Ok(())
        }
        fn present(&mut self, screen: &mut Screen) -> Result<(), String> {
            screen.pixels(2, 2).fill(0xFF);
            Ok(())
        }
        fn square(&self) -> f64 {
            4.0 / 3.0
        }
        fn sound(&self) -> &[i16] {
            &[]
        }
        fn sound_rate(&self) -> f64 {
            48_000.0
        }
        fn frame_rate(&self) -> f64 {
            60.0
        }
        fn set(&mut self, _: usize, _: i32) {}
        fn save_state(&mut self) -> Vec<u8> {
            Vec::new()
        }
        fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn battery(&self) -> Option<&[u8]> {
            Some(&self.battery)
        }
        fn card(&self, port: usize) -> Option<&[u8]> {
            self.cards.get(port).map(Vec::as_slice)
        }
    }

    static START_SAVE_EMU: Emulator = Emulator {
        name: "n64test",
        version: "0.1.0",
        commit: None,
        files: &["bin"],
        buttons: &[Button { name: "a", pad: "south" }],
        own_screen: false,
        settings: &[],
        help: "",
        load: |rom, start| {
            let battery = start.battery(rom)?.unwrap_or_else(|| vec![0x10; 16]);
            let c0 = start.card(0)?.unwrap_or_else(|| vec![0x20; 16]);
            let c1 = start.card(1)?.unwrap_or_else(|| vec![0x30; 16]);
            Ok(Box::new(StartSaveConsole { battery, cards: [c0, c1] }))
        },
    };

    let mut session = Session::open_bytes(
        Core { emulator: &START_SAVE_EMU, opens: Opens::Files },
        b"rom-bytes",
        "game.bin",
        &[],
    )
    .unwrap();

    // Battery loaded via Start::battery fallback even without Console::load_battery.
    assert_eq!(session.own_save(), Some(&[0x10u8; 16][..]));
    assert!(!session.own_save_dirty());
    assert!(session.load_own_save(&[0xAA; 16]));
    assert_eq!(session.own_save(), Some(&[0xAAu8; 16][..]));
    assert!(!session.own_save_dirty());

    // Port 1 memory card loads independently while preserving the loaded battery save.
    assert_eq!(session.card(1), Some(&[0x30u8; 16][..]));
    assert!(!session.card_dirty(1));
    assert!(session.load_card(1, &[0xBB; 16]));
    assert_eq!(session.own_save(), Some(&[0xAAu8; 16][..]));
    assert_eq!(session.card(1), Some(&[0xBBu8; 16][..]));
    assert!(!session.card_dirty(1));

    // Stepping mutates battery and port 1 card and flips both dirty flags.
    session.step(&[Input::default(); PLAYERS]).unwrap();
    assert!(session.own_save_dirty());
    assert!(!session.own_save_dirty());
    assert!(session.card_dirty(1));
    assert!(!session.card_dirty(1));
}

#[test]
fn audio_only_open_skips_gilrs_and_give_back_returns_gamepads() {
    let folder = folder("pads-handoff");
    let rom = folder.join("game.bin");
    std::fs::write(&rom, b"pad-handoff-rom").unwrap();
    let args: Vec<OsString> = vec![rom.into(), "--data-dir".into(), folder.join("data").into()];
    let Ok(Command::Run(options)) = args::parse(args) else { panic!() };
    let mut app = open(
        Core { emulator: &EMULATOR, opens: Opens::Files },
        options,
        Devices::AudioOnly,
        MenuBy::Host,
        None,
    )
    .unwrap();
    assert!(app.gamepads().gilrs.is_none(), "AudioOnly must not construct a fresh Gilrs instance");
    app.take_gamepads(Gamepads::new(None));
    let (video, pads, stopped) = app.give_back();
    assert!(video.is_none());
    assert!(pads.gilrs.is_none());
    assert!(stopped.is_none());
}

#[test]
fn loading_frames_are_rendered_without_advancing_gameplay_frame_count() {
    struct WarmingConsole {
        ticks: u32,
        warmup_ticks: u32,
    }

    impl Console for WarmingConsole {
        fn data(&self) -> Vec<u8> {
            b"warm".to_vec()
        }
        fn about(&self) -> (&'static str, String) {
            ("Warm", "test".into())
        }
        fn pace(&self) -> Pace {
            Pace::Own
        }
        fn loading(&self) -> bool {
            self.ticks <= self.warmup_ticks
        }
        fn step(&mut self, _: &[Input; PLAYERS]) -> Result<(), String> {
            self.ticks += 1;
            Ok(())
        }
        fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
            let shade = (self.ticks as u8).saturating_mul(20);
            screen.pixels(4, 4).fill(shade);
            Ok(())
        }
        fn square(&self) -> f64 {
            1.0
        }
        fn sound(&self) -> &[i16] {
            &[]
        }
        fn sound_rate(&self) -> f64 {
            48_000.0
        }
        fn frame_rate(&self) -> f64 {
            60.0
        }
        fn set(&mut self, _: usize, _: i32) {}
        fn save_state(&mut self) -> Vec<u8> {
            Vec::new()
        }
        fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn battery(&self) -> Option<&[u8]> {
            None
        }
    }

    static WARMING_EMU: Emulator = Emulator {
        name: "warmtest",
        version: "0.1.0",
        commit: None,
        files: &["bin"],
        buttons: &[Button { name: "a", pad: "south" }],
        own_screen: true,
        settings: &[],
        help: "",
        load: |_, _| Ok(Box::new(WarmingConsole { ticks: 0, warmup_ticks: 3 })),
    };

    let folder = folder("loading-frames");
    let rom = folder.join("game.bin");
    std::fs::write(&rom, b"warm-rom").unwrap();
    let args: Vec<OsString> = vec![
        rom.into(),
        "--data-dir".into(),
        folder.join("data").into(),
        "--frames".into(),
        "2".into(),
    ];
    let Ok(Command::Run(options)) = args::parse(args) else { panic!() };
    let mut app = open(
        Core { emulator: &WARMING_EMU, opens: Opens::Files },
        options,
        Devices::None,
        MenuBy::Core,
        None,
    )
    .unwrap();
    assert!(app.was_loading);
    assert_eq!(app.frames, 0);

    // Three warm-up frames update the picture buffer without counting toward --frames.
    for tick in 1..=3u8 {
        app.run_frame();
        assert_eq!(app.frames, 0, "warm-up tick {tick} must not advance frame counter");
        assert!(app.was_loading);
        assert_eq!(app.memory[0], tick * 20);
    }

    // Gameplay frames start counting once Console::loading() turns false.
    app.run_frame();
    assert_eq!(app.frames, 1);
    assert!(!app.was_loading);
    app.run_frame();
    assert_eq!(app.frames, 2);
}
