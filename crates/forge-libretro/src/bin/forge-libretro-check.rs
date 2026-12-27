//! **Plays a libretro core without a window, through forge's host, and checks it:** what it
//! says it is, that its frames come, that a state goes back to where it was, and that it is
//! the same after it is unloaded and loaded again, twice. Each load has a data folder of its own
//! in `--data-dir`, and the saves that the first one kept are named. Any libretro core can be checked, and
//! a core of ours through its libretro library is checked in its libretro mode.
//!
//! ```text
//! forge-libretro-check LIBRARY GAME [--frames N] [--press BUTTON@FIRST-LAST]... [--picture FILE.png] [--data-dir DIR]
//! ```
//!
//! `BUTTON` is one of the RetroPad's: b, y, select, start, up, down, left, right, a, x, l, r,
//! l2, r2, l3, r3. The status is 0 when every check passed, 1 when one failed, and 2 when the
//! command line is wrong. A game file is only read.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use forge_app::screen::Screen;
use forge_app::standalone::{Console, Input, Opens, PLAYERS, Start};
use forge_libretro::host::Found;

const USAGE: &str = "usage: forge-libretro-check LIBRARY GAME [--frames N] [--press BUTTON@FIRST-LAST]... [--picture FILE.png] [--data-dir DIR] [--live]";

const BUTTONS: [&str; 16] = [
    "b", "y", "select", "start", "up", "down", "left", "right", "a", "x", "l", "r", "l2", "r2",
    "l3", "r3",
];

struct Press {
    button: usize,
    frames: std::ops::RangeInclusive<u64>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut plain, mut frames, mut presses, mut picture, mut data, mut live) =
        (Vec::new(), 600, Vec::new(), None, None, false);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        let parsed: Result<(), String> = (|| {
            match arg.as_str() {
                "--frames" => frames = value()?.parse().map_err(|_| "--frames needs a number")?,
                "--press" => presses.push(press(&value()?)?),
                "--picture" => picture = Some(PathBuf::from(value()?)),
                "--data-dir" => data = Some(PathBuf::from(value()?)),
                "--live" => live = true,
                "-h" | "--help" => return Err(String::new()),
                _ if arg.starts_with('-') => return Err(format!("there is no option {arg}")),
                _ => plain.push(PathBuf::from(&arg)),
            }
            Ok(())
        })();
        if let Err(why) = parsed {
            eprintln!("{why}\n{USAGE}");
            return ExitCode::from(2);
        }
    }
    let [library, game] = <[PathBuf; 2]>::try_from(plain).unwrap_or_default();
    if library.as_os_str().is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let data = data.unwrap_or_else(|| {
        std::env::temp_dir().join(format!("forge-libretro-check-{}", std::process::id()))
    });
    match check(&library, &game, frames, &presses, picture.as_deref(), &data, live) {
        Ok(()) => {
            println!("all checks passed");
            ExitCode::SUCCESS
        }
        Err(why) => {
            println!("FAILED: {why}");
            ExitCode::FAILURE
        }
    }
}

fn press(text: &str) -> Result<Press, String> {
    let wrong = || format!("--press {text}: BUTTON@FIRST-LAST, such as start@100-105");
    let (name, range) = text.split_once('@').ok_or_else(wrong)?;
    let button = BUTTONS.iter().position(|b| *b == name).ok_or_else(wrong)?;
    let (first, last) = range.split_once('-').unwrap_or((range, range));
    let number = |n: &str| n.parse::<u64>().map_err(|_| wrong());
    Ok(Press { button, frames: number(first)?..=number(last)? })
}

/// What a frame showed: its picture's size and a hash of it, and a hash of its sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shown {
    size: (u32, u32),
    picture: u64,
    sound: u64,
}

struct Run {
    console: Box<dyn Console>,
    memory: Vec<u8>,
    scratch: Vec<u8>,
    last_frame_size: (u32, u32),
    last_frame_rgba: Vec<u8>,
    frame: u64,
}

impl Run {
    fn frame(&mut self, presses: &[Press]) -> Result<Shown, String> {
        let mut input = [Input::default(); PLAYERS];
        for press in presses.iter().filter(|p| p.frames.contains(&self.frame)) {
            input[0].buttons |= 1 << press.button;
        }
        self.console.step(&input)?;
        self.frame += 1;
        let mut screen = Screen::in_memory(&mut self.memory, &mut self.scratch);
        self.console.present(&mut screen)?;
        let size = screen.pixels_put().unwrap_or((0, 0));
        if size.0 > 0 && size.1 > 0 {
            let bytes = size.0 as usize * size.1 as usize * 4;
            self.last_frame_size = size;
            self.last_frame_rgba.clear();
            self.last_frame_rgba.extend_from_slice(&self.memory[..bytes.min(self.memory.len())]);
        }
        Ok(Shown { size, picture: hash(&self.memory), sound: hash(self.console.sound()) })
    }
}

fn hash(data: &(impl Hash + ?Sized)) -> u64 {
    let mut hasher = DefaultHasher::new();
    data.hash(&mut hasher);
    hasher.finish()
}

fn check(
    library: &Path,
    game: &Path,
    frames: u64,
    presses: &[Press],
    picture: Option<&Path>,
    data: &Path,
    live: bool,
) -> Result<(), String> {
    let found: &'static Found = Box::leak(Box::new(Found::new(library.to_owned())));
    let core = found.core()?;
    let emulator = core.emulator;
    println!(
        "core: {} {} ({})",
        emulator.name,
        emulator.version,
        found.info.display_name().unwrap_or("no .info")
    );
    println!("files: {}", emulator.files.join(" "));
    for setting in emulator.settings {
        println!("setting: {} ({})", setting.name, setting.label);
    }
    let Opens::Loaded(loader) = core.opens else { return Err("not a loaded core".into()) };
    let defaults: Vec<i32> = emulator.settings.iter().map(|s| s.default).collect();
    // Each run has a data folder of its own, so that a save that a run kept does not change
    // the next one.
    let open = |name: &str| -> Result<Run, String> {
        let start = Start::in_folder(&defaults, &data.join(name));
        let console = loader.load(game, &start)?;
        Ok(Run {
            console,
            memory: Vec::new(),
            scratch: Vec::new(),
            last_frame_size: (0, 0),
            last_frame_rgba: Vec::new(),
            frame: 0,
        })
    };

    // The first run, with a state in the middle.
    let mut run = open("first")?;
    println!(
        "rates: {} frames and {} samples a second",
        run.console.frame_rate(),
        run.console.sound_rate()
    );
    let middle = frames / 2;
    let mut first = Vec::new();
    let mut state = None;
    let mut new_pictures = 0;
    for frame in 0..frames {
        if frame == middle {
            state = Some(run.console.save()?);
        }
        let shown = run.frame(presses)?;
        new_pictures += u64::from(shown.size != (0, 0));
        first.push(shown);
    }
    let last_size = run.last_frame_size;
    println!(
        "frames: {frames}, with a new picture in {new_pictures}; the last is {}x{}",
        last_size.0, last_size.1
    );
    if new_pictures == 0 || last_size.0 == 0 || last_size.1 == 0 {
        return Err("the core gave no picture".into());
    }
    if let Some(path) = picture {
        write_png(path, &run.last_frame_rgba, last_size)?;
        println!("picture: {}", path.display());
    }

    // The state goes back, and the frames after it are the same (or produce valid pictures for
    // asynchronous live cores when `--live` is set).
    let state = state.ok_or("no state")?;
    println!("state: {} bytes", state.len());
    run.console.load_state(&state)?;
    run.frame = middle;
    let again: Result<Vec<Shown>, String> = (middle..frames).map(|_| run.frame(presses)).collect();
    let again = again?;
    let again_pictures = again.iter().filter(|s| s.size != (0, 0)).count();
    let after = &first[middle as usize..];
    let same_after_state = again == after;
    println!(
        "after the state, the same frames: {same_after_state} (new pictures: {again_pictures})"
    );
    if !same_after_state {
        let pictures =
            again.iter().zip(after).all(|(a, b)| (a.size, a.picture) == (b.size, b.picture));
        let first_other = again.iter().zip(after).position(|(a, b)| a != b).unwrap_or(0);
        println!(
            "  the same pictures: {pictures}; the first frame that differs is {}",
            middle + first_other as u64
        );
    }
    drop(run);
    for save in files_in(&data.join("first/saves")) {
        println!(
            "save kept: {} ({} bytes)",
            save.display(),
            std::fs::metadata(&save).map_or(0, |m| m.len())
        );
    }

    // Unloaded and loaded again, twice: the same frames from the start.
    let mut same_again = true;
    let mut reload_pictures_ok = true;
    for time in 1..=2 {
        let mut run = open(&format!("again-{time}"))?;
        let shown: Vec<Shown> =
            (0..frames).map(|_| run.frame(presses)).collect::<Result<_, _>>()?;
        let pics = shown.iter().filter(|s| s.size != (0, 0)).count();
        let same = shown == first;
        println!("loaded again ({time}), the same frames: {same} (new pictures: {pics})");
        same_again &= same;
        reload_pictures_ok &= pics > 0 && run.last_frame_size.0 > 0 && run.last_frame_size.1 > 0;
    }
    if live {
        if again_pictures == 0 {
            return Err("the live core gave no picture after loading the state".into());
        }
        if !reload_pictures_ok {
            return Err("the live core gave no picture after reloading".into());
        }
        return Ok(());
    }
    match (same_after_state, same_again) {
        (true, true) => Ok(()),
        (false, _) => Err("the frames after loading the state differ".into()),
        (_, false) => Err("the frames after loading the core again differ".into()),
    }
}

fn write_png(path: &Path, rgba: &[u8], (width, height): (u32, u32)) -> Result<(), String> {
    let wrong = |e: &dyn std::fmt::Display| format!("cannot write {}: {e}", path.display());
    let file = std::fs::File::create(path).map_err(|e| wrong(&e))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| wrong(&e))?;
    let bytes = width as usize * height as usize * 4;
    writer.write_image_data(&rgba[..bytes.min(rgba.len())]).map_err(|e| wrong(&e))
}

/// The files in a folder and in the folders in it.
fn files_in(folder: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            all.extend(files_in(&path));
        } else {
            all.push(path);
        }
    }
    all.sort();
    all
}
