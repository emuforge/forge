//! Runs a game with nobody looking.

use std::path::{Path, PathBuf};

use forge_lab::picture::Print;
use forge_lab::report::Outcome;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};

use crate::record::Record;

/// How often it looks at the picture, in frames.
const LOOK_EVERY: u32 = 30;
/// Pictures further apart than this are different scenes, as in xbemu's lab.
const NEW_SCENE: f64 = 12.0;
/// The most pictures that are kept.
const SCENES_KEPT: usize = 24;
/// A print's size.
const PRINT: (usize, usize) = (32, 24);
/// Pictures are a bonus, so they are small. The site makes smaller ones of them.
const QUALITY: u8 = 80;

/// What is held. Nothing is for the first four seconds after the first picture. Then it is
/// [`start`](Self::start) and [`yes`](Self::yes) in turn, which is enough for many menus. In the
/// second half of the run it is [`right`](Self::right), with [`yes`](Self::yes) and
/// [`no`](Self::no), as Start pauses many games.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons {
    /// Start.
    pub start: bool,
    /// The button that most games use to go on, or the buttons when it is not clear which.
    pub yes: bool,
    /// Another button.
    pub no: bool,
    /// To the right.
    pub right: bool,
}

/// A picture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    /// How many dots are in a row. It can change from one picture to the next.
    pub width: usize,
    /// How many rows there are.
    pub height: usize,
    /// Red, green and blue for each dot.
    pub rgb: Vec<u8>,
}

/// A console with a game in it, without a window or sound.
pub trait Machine {
    /// How many frames there are in a second.
    fn rate(&self) -> f64;

    /// Runs one frame with these buttons.
    ///
    /// # Errors
    /// Why the game cannot go on, such as when a processor stopped. It is published, like the
    /// reason that a game cannot be started.
    fn run_frame(&mut self, held: Buttons) -> Result<(), String>;

    /// The picture of the last frame.
    fn picture(&self) -> Picture;
}

/// What is held, this many frames after the first picture came.
fn held(since: u32, second_half: bool) -> Buttons {
    let Some(time) = since.checked_sub(240) else { return Buttons::default() };
    let (turn, at) = (time / 100, time % 100);
    let first = !second_half && at < 10;
    Buttons {
        start: first && turn % 2 == 0,
        yes: first && turn % 2 == 1 || second_half && at < 10,
        no: second_half && (50..60).contains(&at),
        right: second_half,
    }
}

/// A picture's print: the average of each of its parts, which cover all of it.
fn print_of(picture: &Picture) -> Option<Print> {
    let (columns, rows) = PRINT;
    let (width, height) = (picture.width, picture.height);
    if width < columns || height < rows || picture.rgb.len() != width * height * 3 {
        return None;
    }
    let mut small = Vec::with_capacity(columns * rows * 4);
    for cell in 0..columns * rows {
        let (column, row) = (cell % columns, cell / columns);
        let across = column * width / columns..(column + 1) * width / columns;
        let down = row * height / rows..(row + 1) * height / rows;
        let dots = across.len() * down.len();
        let mut sum = [0; 3];
        for (x, y) in down.flat_map(|y| across.clone().map(move |x| (x, y))) {
            let dot = &picture.rgb[(y * width + x) * 3..][..3];
            sum.iter_mut().zip(dot).for_each(|(sum, &v)| *sum += usize::from(v));
        }
        small.extend(sum.map(|sum| (sum / dots) as u8));
        small.push(0xff);
    }
    Print::from_rgba(columns as u32, rows as u32, &small)
}

fn scene(folder: &Path, n: usize) -> PathBuf {
    folder.join(format!("scene{n:02}.jpg"))
}

/// The pictures that a run kept, in their order.
pub(crate) fn scenes(folder: &Path) -> Vec<PathBuf> {
    (0..).map(|n| scene(folder, n)).take_while(|path| path.is_file()).collect()
}

fn write_picture(path: &Path, picture: &Picture) -> Result<(), String> {
    let size = |n: usize| u16::try_from(n).map_err(|e| e.to_string());
    let (width, height) = (size(picture.width)?, size(picture.height)?);
    let mut data = Vec::new();
    let mut encoder = Encoder::new(&mut data, QUALITY);
    encoder.set_sampling_factor(SamplingFactor::R_4_4_4);
    let encoded = encoder.encode(&picture.rgb, width, height, ColorType::Rgb);
    encoded.map_err(|e| e.to_string())?;
    std::fs::write(path, data).map_err(|e| format!("{}: {e}", path.display()))
}

/// Runs a game that was started for this many of the console's seconds, and notes what it did.
/// Its pictures go into `folder`.
pub(crate) fn play(
    started: Result<Box<dyn Machine>, String>,
    seconds: u64,
    folder: &Path,
    record: &mut Record,
) -> Result<(), String> {
    let mut machine = match started {
        Ok(machine) => machine,
        Err(why) => {
            (record.outcome, record.why) = (Outcome::BootError, why);
            return Ok(());
        }
    };
    let (mut seen, mut first) = (Vec::<Print>::new(), None);
    let rate = machine.rate();
    let frames = (seconds as f64 * rate) as u32;
    record.outcome = Outcome::Running;
    for frame in 1..=frames {
        let since = first.map_or(0, |first| frame - first);
        let ran = machine.run_frame(held(since, frame > frames / 2));
        record.seconds = f64::from(frame) / rate;
        if let Err(why) = ran {
            (record.outcome, record.why) = (Outcome::Fatal, why);
            break;
        }
        if !frame.is_multiple_of(LOOK_EVERY) {
            continue;
        }
        let picture = machine.picture();
        let Some(print) = print_of(&picture).filter(|print| !print.is_blank()) else { continue };
        if first.is_none() {
            first = Some(frame);
            record.first_picture = Some(record.seconds);
        }
        if seen.iter().all(|other| other.distance(&print) > NEW_SCENE) {
            if seen.len() < SCENES_KEPT {
                write_picture(&scene(folder, seen.len()), &picture)?;
            }
            seen.push(print);
        }
    }
    // One colour is no picture, and the stage says so. It is still what the game shows.
    let picture = machine.picture();
    if seen.is_empty() && print_of(&picture).is_some() {
        write_picture(&scene(folder, 0), &picture)?;
    }
    record.scenes = u32::try_from(seen.len()).unwrap_or(u32::MAX);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games;
    use forge_lab::report::{Stage, signature};

    const LIST: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709\ta\tworld-da39a3ee\tA\t\t\t\n";

    /// Shows `show` of its frame's number: its size, and how bright its left half is.
    struct Made {
        frame: u32,
        stops_at: u32,
        show: fn(u32) -> ((usize, usize), u8),
    }

    impl Machine for Made {
        fn rate(&self) -> f64 {
            60.0
        }

        fn run_frame(&mut self, _: Buttons) -> Result<(), String> {
            self.frame += 1;
            if self.frame == self.stops_at {
                Err("a processor stopped: cpu1".into())
            } else {
                Ok(())
            }
        }

        fn picture(&self) -> Picture {
            let ((width, height), left) = (self.show)(self.frame);
            let dots =
                (0..width * height).flat_map(|i| [if i % width < width / 2 { left } else { 0 }; 3]);
            Picture { width, height, rgb: dots.collect() }
        }
    }

    fn played(test: &str, started: Result<Box<dyn Machine>, String>) -> (Record, usize) {
        let folder =
            std::env::temp_dir().join(format!("forge-sweep-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut record =
            Record::new("0123456789ab", &games::all(LIST).into_values().next().unwrap());
        play(started, 2, &folder, &mut record).unwrap();
        let kept = scenes(&folder).len();
        let _ = std::fs::remove_dir_all(folder);
        (record, kept)
    }

    #[test]
    fn a_game_that_shows_one_colour_runs_and_is_shown_but_that_is_not_a_picture() {
        let made = Made { frame: 0, stops_at: 0, show: |_| ((320, 224), 0) };
        let (record, kept) = played("nothing", Ok(Box::new(made)));
        let run = record.run();
        assert_eq!((run.outcome, run.stage, kept), (Outcome::Running, Stage::Nothing, 1));
        assert_eq!(run.scenes, 0);
        assert!((1.9..=2.0).contains(&run.seconds));
    }

    #[test]
    fn scenes_are_counted_also_when_the_size_of_the_picture_changes() {
        // The same in two sizes, one of which is not a multiple of a print's, and then another
        let show = |frame| match frame {
            0..=40 => ((320, 224), 200),
            41..=80 => ((255, 239), 200),
            _ => ((256, 448), 90),
        };
        let (record, kept) = played("sizes", Ok(Box::new(Made { frame: 0, stops_at: 0, show })));
        assert_eq!((record.scenes, kept, record.run().stage), (2, 2, Stage::Picture));
        assert_eq!(record.first_picture, Some(0.5));
    }

    #[test]
    fn a_game_that_stops_is_not_one_that_runs() {
        let made = Made { frame: 0, stops_at: 7, show: |_| ((320, 224), 0) };
        let (record, _) = played("stops", Ok(Box::new(made)));
        assert_eq!(record.outcome, Outcome::Fatal);
        assert!(record.seconds < 0.2 && record.run().reason.ends_with("cpu1"));
    }

    #[test]
    fn why_a_game_cannot_be_started_is_a_cause() {
        let (record, kept) = played("start", Err("this is not emulated yet: mapper254".into()));
        let run = record.run();
        assert_eq!((run.outcome, kept), (Outcome::BootError, 0));
        assert!(run.reason.ends_with("mapper254"), "{}", run.reason);
        assert_eq!(run.reason, signature(&run.reason));
    }

    #[test]
    fn start_is_pressed_only_in_the_first_half_and_nothing_in_the_first_four_seconds() {
        assert!((0..240).all(|time| held(time, false) == Buttons::default()));
        let all = |second_half| {
            (0..2000).map(|time| held(time, second_half)).fold([false; 4], |all, b| {
                [all[0] | b.start, all[1] | b.yes, all[2] | b.no, all[3] | b.right]
            })
        };
        assert_eq!(all(false), [true, true, false, false]);
        assert_eq!(all(true), [false, true, true, true]);
    }
}
