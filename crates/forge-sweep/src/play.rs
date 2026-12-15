//! Runs a game with nobody looking.

use std::path::{Path, PathBuf};

use forge_lab::picture::{Control, Print};
use forge_lab::report::Outcome;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};

use crate::notes::{self, Notes};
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

/// How long after the first picture the first button is pressed, in frames.
const FIRST_PRESS: u32 = 240;
/// How often the controls are measured, and for how long something is held, in frames.
const MEASURE_EVERY: u32 = 300;
const HOLD: u32 = 60;
/// How many dots have to change for a measurement: more than a counter's last digit.
const CHANGED: usize = 32;

/// What is held. Nothing is for the first four seconds after the first picture. Then it is
/// [`start`](Self::start) and [`yes`](Self::yes) in turn, which is enough for many menus. In the
/// second half of the run it is [`right`](Self::right), with [`yes`](Self::yes) and
/// [`no`](Self::no), as Start pauses many games. The other directions are only held to measure
/// what the controls do. What else can be plugged in should do different things for each, too.
///
/// A console whose Start is a pause button and nothing else says so ([`StartButton::Pause`]), and
/// its Start is never pressed.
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
    /// To the left.
    pub left: bool,
    /// Up.
    pub up: bool,
    /// Down.
    pub down: bool,
}

impl Buttons {
    const NONE: Self = Self {
        start: false,
        yes: false,
        no: false,
        right: false,
        left: false,
        up: false,
        down: false,
    };
}

/// The pairs of different inputs that are measured, those that tell the most first.
const PAIRS: [[Buttons; 2]; 3] = [
    [Buttons { left: true, ..Buttons::NONE }, Buttons { right: true, ..Buttons::NONE }],
    [Buttons { up: true, ..Buttons::NONE }, Buttons { down: true, ..Buttons::NONE }],
    [Buttons { yes: true, ..Buttons::NONE }, Buttons { start: true, ..Buttons::NONE }],
];
/// The same, where Start is a pause button: a game that stops proves nothing of its controls.
const PAIRS_WITHOUT_PAUSE: [[Buttons; 2]; 3] = [
    PAIRS[0],
    PAIRS[1],
    [Buttons { yes: true, ..Buttons::NONE }, Buttons { no: true, ..Buttons::NONE }],
];

/// What the button that the lab calls Start is on the console, which says when it is pressed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StartButton {
    /// A Start button, which goes on through menus and pauses many games: it is pressed in turn
    /// with [`Buttons::yes`] in the first half of a run, and measured with it.
    #[default]
    Start,
    /// The console's pause button, which does nothing else, as the Master System's: a game that
    /// has it can be left paused by a press at any time, so it is never pressed. In a run,
    /// [`Buttons::yes`] is pressed in its turns, and [`Buttons::no`] is measured in its place.
    /// `steady` presses `yes` in its place too.
    Pause,
}

impl StartButton {
    /// What is held instead of `held`.
    pub(crate) fn instead(self, held: Buttons) -> Buttons {
        match self {
            Self::Start => held,
            Self::Pause => Buttons { start: false, yes: held.yes || held.start, ..held },
        }
    }

    /// The pairs that are measured.
    fn pairs(self) -> &'static [[Buttons; 2]; 3] {
        match self {
            Self::Start => &PAIRS,
            Self::Pause => &PAIRS_WITHOUT_PAUSE,
        }
    }
}
/// How many of them are directions.
const DIRECTIONS: usize = 2;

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

    /// The picture of the last frame. It is not asked for between [`load_state`](Self::load_state)
    /// and the next frame, as a state may not have it.
    fn picture(&self) -> Picture;

    /// Everything that the game goes on from. The same state and buttons always give the same.
    fn save_state(&mut self) -> Vec<u8>;

    /// Goes on from a state of this run.
    ///
    /// # Errors
    /// Why it cannot be used.
    fn load_state(&mut self, state: &[u8]) -> Result<(), String>;

    /// What the core found of the game, for whoever works on the emulator, such as the board or
    /// mapper that it chose and what the game did with it. It is asked for when the game was
    /// loaded, every five seconds of the run's own and at its end, and kept beside the run's
    /// record (see [`Notes`]). Nothing that the core counts outside its state is taken back when
    /// the controls are measured. None, unless the core says otherwise.
    fn notes(&self) -> Option<Notes> {
        None
    }

    /// What the console's Start is. It is asked for once, when the game was loaded. A Start
    /// button, unless the core says otherwise.
    fn start_button(&self) -> StartButton {
        StartButton::Start
    }

    /// Peak audio sample amplitude observed across the run so far, if the core renders and
    /// measures audio during sweeps. `None` (the default) means audio was not measured.
    /// `Some(0)` means audio rendering ran and produced total silence.
    fn audio_peak(&self) -> Option<u16> {
        None
    }
}

/// The picture after this is held from a state on.
fn after(machine: &mut dyn Machine, state: &[u8], held: Buttons) -> Option<Picture> {
    machine.load_state(state).ok()?;
    (0..HOLD).try_for_each(|_| machine.run_frame(held)).ok()?;
    Some(machine.picture())
}

/// Compares pictures after no input and after each of two. Only the dots that are not the same in
/// all of them are compared, as a small thing that moves is not much of a whole picture. Pictures
/// of different sizes are not compared. Each has two pictures, of two runs with the same input.
fn compare(pictures: [&Picture; 6]) -> Option<Control> {
    let size = |p: &Picture| (p.width, p.height, p.rgb.len());
    if pictures.iter().any(|p| size(p) != size(pictures[0])) {
        return None;
    }
    let dots = pictures.map(|p| p.rgb.as_chunks::<3>().0);
    let changed: Vec<usize> =
        (0..dots[0].len()).filter(|&i| dots.iter().any(|d| d[i] != dots[0][i])).collect();
    if changed.len() < CHANGED {
        return None;
    }
    let width = u32::try_from(changed.len()).ok()?;
    let print = |dots: &[[u8; 3]]| {
        let rgba = changed.iter().flat_map(|&i| [dots[i][0], dots[i][1], dots[i][2], 0xff]);
        Print::from_rgba(width, 1, &rgba.collect::<Vec<u8>>())
    };
    let prints = dots.into_iter().map(print).collect::<Option<Vec<_>>>()?;
    Control::measure(&prints[..2], &prints[2..4], &prints[4..])
}

/// Which of these pairs is the first that is proven to change the picture, and its measurement. It
/// goes on from one state each time. The console does the same each time, so whatever differs
/// is what the input did: the noise is measured as anywhere, and is 0. Then the run goes on as if
/// nothing was measured.
fn measure(
    machine: &mut dyn Machine,
    pairs: &[[Buttons; 2]],
) -> Result<Option<(usize, Control)>, String> {
    let state = machine.save_state();
    let mut idle_again = None;
    let found = after(machine, &state, Buttons::NONE).and_then(|idle| {
        pairs.iter().enumerate().find_map(|(n, &[one, other])| {
            let a = after(machine, &state, one)?;
            let b = after(machine, &state, other)?;
            // If these are no proof, the same again would not be one either: a difference
            // between two runs of the same input only makes it harder
            compare([&idle, &idle, &a, &a, &b, &b]).filter(Control::proven)?;
            if idle_again.is_none() {
                idle_again = Some(after(machine, &state, Buttons::NONE)?);
            }
            let a_again = after(machine, &state, one)?;
            let b_again = after(machine, &state, other)?;
            let control = compare([&idle, idle_again.as_ref()?, &a, &a_again, &b, &b_again])?;
            control.proven().then_some((n, control))
        })
    });
    machine.load_state(&state).map_err(|why| format!("its own state cannot be used: {why}"))?;
    Ok(found)
}

/// The picture where the controls were measured, for whoever looks whether that was the game.
pub(crate) fn measured(folder: &Path) -> PathBuf {
    folder.join("control.jpg")
}

/// What is held, this many frames after the first picture came.
fn held(since: u32, second_half: bool) -> Buttons {
    let Some(time) = since.checked_sub(FIRST_PRESS) else { return Buttons::default() };
    let (turn, at) = (time / 100, time % 100);
    let first = !second_half && at < 10;
    Buttons {
        start: first && turn % 2 == 0,
        yes: first && turn % 2 == 1 || second_half && at < 10,
        no: second_half && (50..60).contains(&at),
        right: second_half,
        ..Buttons::NONE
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
/// Its pictures and the core's notes go into `folder`. `game` is what identifies it.
pub(crate) fn play(
    started: Result<Box<dyn Machine>, String>,
    game: &str,
    seconds: u64,
    folder: &Path,
    record: &mut Record,
) -> Result<(), String> {
    let mut machine = match started {
        Ok(machine) => machine,
        Err(why) => {
            (record.outcome, record.why, record.audio_peak) = (Outcome::BootError, why, None);
            return Ok(());
        }
    };
    let (mut seen, mut first) = (Vec::<Print>::new(), None);
    let start_button = machine.start_button();
    let pairs = start_button.pairs();
    // The best pair that was proven. Of the same pair the last counts, as it is the most likely
    // to be in the game.
    let mut best = pairs.len() - 1;
    let rate = machine.rate();
    let frames = (seconds as f64 * rate) as u32;
    let mut notebook = notes::Notebook::new(game, &*machine);
    record.outcome = Outcome::Running;
    for frame in 1..=frames {
        let since = first.map_or(0, |first| frame - first);
        let ran = machine.run_frame(start_button.instead(held(since, frame > frames / 2)));
        record.seconds = f64::from(frame) / rate;
        if let Err(why) = ran {
            (record.outcome, record.why) = (Outcome::Fatal, why);
            break;
        }
        // Of the run's own frames, before the controls are measured from them
        notebook.frame(&mut *machine, u64::from(frame));
        if frame.is_multiple_of(MEASURE_EVERY) {
            notebook.write(folder, &*machine, record.seconds, false)?;
        }
        if !frame.is_multiple_of(LOOK_EVERY) {
            continue;
        }
        // Measuring comes after the picture was taken, as a state may not have it
        let picture = machine.picture();
        if let Some(print) = print_of(&picture).filter(|print| !print.is_blank()) {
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
        if since >= FIRST_PRESS
            && frame.is_multiple_of(MEASURE_EVERY)
            && frame + HOLD <= frames
            && let Some((pair, control)) = measure(&mut *machine, &pairs[..=best])?
        {
            best = pair;
            (record.control, record.directions) = (Some(control), pair < DIRECTIONS);
            write_picture(&measured(folder), &picture)?;
        }
    }
    // One colour is no picture, and the stage says so. It is still what the game shows.
    let picture = machine.picture();
    if seen.is_empty() && print_of(&picture).is_some() {
        write_picture(&scene(folder, 0), &picture)?;
    }
    record.scenes = u32::try_from(seen.len()).unwrap_or(u32::MAX);
    record.audio_peak = machine.audio_peak();
    notebook.write(folder, &*machine, record.seconds, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games;
    use crate::notes::Notes;
    use forge_lab::report::{Stage, signature};

    const LIST: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709\ta\tworld-da39a3ee\tA\t\t\t\n";
    const LIST_ID: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709";

    type Show = fn(u32, Buttons) -> ((usize, usize), u8);

    /// Shows `show` of its frame's number and of what was held in the last frame: its size, and how
    /// bright its left half is. Its picture is not in its state.
    struct Made {
        frame: u32,
        stops_at: u32,
        shown: Option<((usize, usize), u8)>,
        show: Show,
    }

    impl Made {
        fn new(show: Show) -> Self {
            Self { frame: 0, stops_at: 0, shown: Some(show(0, Buttons::NONE)), show }
        }
    }

    impl Machine for Made {
        fn rate(&self) -> f64 {
            60.0
        }

        fn run_frame(&mut self, held: Buttons) -> Result<(), String> {
            self.frame += 1;
            self.shown = Some((self.show)(self.frame, held));
            if self.frame == self.stops_at {
                Err("a processor stopped: cpu1".into())
            } else {
                Ok(())
            }
        }

        fn picture(&self) -> Picture {
            let ((width, height), left) = self.shown.expect("a frame was run since the state");
            let dots =
                (0..width * height).flat_map(|i| [if i % width < width / 2 { left } else { 0 }; 3]);
            Picture { width, height, rgb: dots.collect() }
        }

        fn save_state(&mut self) -> Vec<u8> {
            self.frame.to_le_bytes().into()
        }

        fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
            let frame = state.try_into().map_err(|_| "it is not a frame's number")?;
            (self.frame, self.shown) = (u32::from_le_bytes(frame), None);
            Ok(())
        }
    }

    /// A folder of this run's own: tests are threads of one process, so the process's number
    /// alone is shared, and two tests that give the same name would empty each other's folder.
    fn scratch(test: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("forge-sweep-{}-{n}-{test}", std::process::id()))
    }

    fn played(test: &str, started: Result<Box<dyn Machine>, String>) -> (Record, usize) {
        let (record, kept, _) = played_for(2, test, started);
        (record, kept)
    }

    /// The record, how many scenes were kept, and whether there is a picture of the measurement.
    fn played_for(
        seconds: u64,
        test: &str,
        started: Result<Box<dyn Machine>, String>,
    ) -> (Record, usize, bool) {
        let folder = scratch(test);
        std::fs::create_dir_all(&folder).unwrap();
        let mut record =
            Record::new("0123456789ab", &games::all(LIST).into_values().next().unwrap());
        play(started, LIST_ID, seconds, &folder, &mut record).unwrap();
        let (kept, measured) = (scenes(&folder).len(), measured(&folder).is_file());
        let _ = std::fs::remove_dir_all(folder);
        (record, kept, measured)
    }

    #[test]
    fn a_game_that_shows_one_colour_runs_and_is_shown_but_that_is_not_a_picture() {
        let made = Made::new(|_, _| ((320, 224), 0));
        let (record, kept) = played("nothing", Ok(Box::new(made)));
        let run = record.run();
        assert_eq!((run.outcome, run.stage, kept), (Outcome::Running, Stage::Nothing, 1));
        assert_eq!(run.scenes, 0);
        assert!((1.9..=2.0).contains(&run.seconds));
    }

    #[test]
    fn scenes_are_counted_also_when_the_size_of_the_picture_changes() {
        // The same in two sizes, one of which is not a multiple of a print's, and then another
        let show = |frame, _| match frame {
            0..=40 => ((320, 224), 200),
            41..=80 => ((255, 239), 200),
            _ => ((256, 448), 90),
        };
        let (record, kept) = played("sizes", Ok(Box::new(Made::new(show))));
        assert_eq!((record.scenes, kept, record.run().stage), (2, 2, Stage::Picture));
        assert_eq!(record.first_picture, Some(0.5));
    }

    #[test]
    fn a_game_that_stops_is_not_one_that_runs() {
        let made = Made { stops_at: 7, ..Made::new(|_, _| ((320, 224), 0)) };
        let (record, _) = played("stops", Ok(Box::new(made)));
        assert_eq!(record.outcome, Outcome::Fatal);
        assert!(record.seconds < 0.2 && record.run().reason.ends_with("cpu1"));
    }

    #[test]
    fn why_a_game_cannot_be_started_is_a_cause() {
        let (record, kept) =
            played("cannot-start", Err("this is not emulated yet: mapper254".into()));
        let run = record.run();
        assert_eq!((run.outcome, kept), (Outcome::BootError, 0));
        assert!(run.reason.ends_with("mapper254"), "{}", run.reason);
        assert_eq!(run.reason, signature(&run.reason));
    }

    #[test]
    fn a_game_that_shows_what_is_held_responds_and_says_whether_directions_did_it() {
        let directions = |_, held: Buttons| {
            ((320, 224), 100 + 50 * u8::from(held.left) + 100 * u8::from(held.right))
        };
        let (record, _, measured) =
            played_for(12, "directions", Ok(Box::new(Made::new(directions))));
        let run = record.run();
        assert!(measured && record.directions && run.control.is_some_and(|c| c.noise == 0.0));
        assert_eq!(run.stage, Stage::Responds);

        let start = |_, held: Buttons| {
            ((320, 224), 100 + 50 * u8::from(held.yes) + 100 * u8::from(held.start))
        };
        let (record, _, measured) = played_for(12, "start", Ok(Box::new(Made::new(start))));
        assert!(measured && !record.directions);
        assert_eq!(record.run().stage, Stage::Responds);
    }

    #[test]
    fn a_picture_that_changes_by_itself_or_whose_size_changes_is_not_an_answer() {
        let moves: Show = |frame, _| ((320, 224), 100 + (frame % 100) as u8);
        let size: Show = |_, held| ((if held.left { 256 } else { 320 }, 224), 200);
        for (test, show) in [("moves", moves), ("size", size)] {
            let (record, _, measured) = played_for(12, test, Ok(Box::new(Made::new(show))));
            assert!(!measured && record.control.is_none(), "{test}");
            assert_eq!(record.run().stage, Stage::Picture);
        }
    }

    #[test]
    fn a_game_that_is_not_the_same_each_time_proves_nothing() {
        /// Answers its controls, and is brighter each time that a state is loaded.
        struct Unsteady(Made, u8);
        impl Machine for Unsteady {
            fn rate(&self) -> f64 {
                self.0.rate()
            }
            fn run_frame(&mut self, held: Buttons) -> Result<(), String> {
                self.0.run_frame(held)
            }
            fn picture(&self) -> Picture {
                let mut picture = self.0.picture();
                picture.rgb.iter_mut().for_each(|part| *part += self.1);
                picture
            }
            fn save_state(&mut self) -> Vec<u8> {
                self.0.save_state()
            }
            fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
                self.1 += 10;
                self.0.load_state(state)
            }
        }
        let show: Show =
            |_, held| ((320, 224), 20 * u8::from(held.left) + 40 * u8::from(held.right));
        assert!(measure(&mut Made::new(show), &PAIRS[..1]).unwrap().is_some());
        assert_eq!(measure(&mut Unsteady(Made::new(show), 0), &PAIRS[..1]).unwrap(), None);
    }

    #[test]
    fn a_run_goes_on_as_if_nothing_was_measured() {
        let mut made = Made::new(|frame, _| ((320, 224), (frame % 200) as u8));
        (0..10).for_each(|_| made.run_frame(Buttons::NONE).unwrap());
        assert_eq!(measure(&mut made, &PAIRS).unwrap(), None);
        made.run_frame(Buttons::NONE).unwrap();
        assert_eq!((made.frame, made.picture().rgb[0]), (11, 11));
    }

    /// Notes the frame that it is at, and asks for a look after two seconds. Its Start is a pause
    /// button when it says so. Its picture answers the two buttons and Start, which does what the
    /// second does.
    struct Noted {
        made: Made,
        pause: bool,
    }

    impl Noted {
        fn new(pause: bool) -> Self {
            let show: Show = |_, held| {
                ((320, 224), 100 + 50 * u8::from(held.yes) + 100 * u8::from(held.no || held.start))
            };
            Self { made: Made::new(show), pause }
        }
    }

    impl Machine for Noted {
        fn rate(&self) -> f64 {
            self.made.rate()
        }
        fn run_frame(&mut self, held: Buttons) -> Result<(), String> {
            self.made.run_frame(held)
        }
        fn picture(&self) -> Picture {
            self.made.picture()
        }
        fn save_state(&mut self) -> Vec<u8> {
            self.made.save_state()
        }
        fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
            self.made.load_state(state)
        }
        fn notes(&self) -> Option<Notes> {
            let frame = self.made.frame;
            Some(Notes { look: frame > 120, what: serde_json::json!({ "frame": frame }) })
        }
        fn start_button(&self) -> StartButton {
            if self.pause { StartButton::Pause } else { StartButton::Start }
        }
    }

    /// The record and the notes of a run of `machine`, and how often it was given Start.
    fn noted(seconds: u64, test: &str, machine: Noted) -> (Record, notes::Page, u32) {
        let folder = scratch(test);
        std::fs::create_dir_all(&folder).unwrap();
        let mut record =
            Record::new("0123456789ab", &games::all(LIST).into_values().next().unwrap());
        // It is given back to count its presses
        let machine: Box<dyn Machine> = Box::new(machine);
        let starts = std::rc::Rc::new(std::cell::Cell::new(0));
        struct Counted(Box<dyn Machine>, std::rc::Rc<std::cell::Cell<u32>>);
        impl Machine for Counted {
            fn rate(&self) -> f64 {
                self.0.rate()
            }
            fn run_frame(&mut self, held: Buttons) -> Result<(), String> {
                self.1.set(self.1.get() + u32::from(held.start));
                self.0.run_frame(held)
            }
            fn picture(&self) -> Picture {
                self.0.picture()
            }
            fn save_state(&mut self) -> Vec<u8> {
                self.0.save_state()
            }
            fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
                self.0.load_state(state)
            }
            fn notes(&self) -> Option<Notes> {
                self.0.notes()
            }
            fn start_button(&self) -> StartButton {
                self.0.start_button()
            }
        }
        let counted = Counted(machine, starts.clone());
        play(Ok(Box::new(counted)), LIST_ID, seconds, &folder, &mut record).unwrap();
        let page = notes::read(&folder).unwrap().unwrap();
        let _ = std::fs::remove_dir_all(folder);
        (record, page, starts.get())
    }

    #[test]
    fn what_the_core_noted_is_kept_with_the_state_of_every_second_of_the_run_itself() {
        let (record, page, starts) = noted(12, "notes", Noted::new(false));
        assert_eq!(
            (page.game.as_str(), page.ended, page.look, page.every),
            (LIST_ID, true, true, 60)
        );
        assert_eq!(
            (&page.loaded, &page.found),
            (&serde_json::json!({"frame": 0}), &serde_json::json!({"frame": 720}))
        );
        // Its state is the frame's number, and the controls were measured from other frames
        let second = |n: u32| format!("{:016x}", notes::hash(&(n * 60).to_le_bytes()));
        assert_eq!(page.states, (1..=12).map(second).collect::<Vec<_>>());
        assert!(starts > 0 && record.control.is_some());

        // A core that notes nothing still has the states
        let folder = scratch("none");
        std::fs::create_dir_all(&folder).unwrap();
        let mut record =
            Record::new("0123456789ab", &games::all(LIST).into_values().next().unwrap());
        let made = Made { stops_at: 90, ..Made::new(|_, _| ((320, 224), 0)) };
        play(Ok(Box::new(made)), LIST_ID, 2, &folder, &mut record).unwrap();
        let page = notes::read(&folder).unwrap().unwrap();
        assert_eq!(
            (page.ended, page.states.len(), &page.found),
            (true, 1, &serde_json::Value::Null)
        );
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_pause_button_is_never_pressed_and_the_other_buttons_are_measured_in_its_place() {
        let (record, _, starts) = noted(12, "pause", Noted::new(true));
        assert_eq!(starts, 0);
        assert!(record.control.is_some_and(|c| c.proven()) && !record.directions);
        assert_eq!(
            StartButton::Pause.instead(Buttons { start: true, ..Buttons::NONE }),
            Buttons { yes: true, ..Buttons::NONE }
        );
        let held = Buttons { start: true, right: true, ..Buttons::NONE };
        assert_eq!(StartButton::Start.instead(held), held);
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

    #[test]
    fn audio_peak_is_recorded_only_when_the_core_measures_audio() {
        struct WithAudio {
            made: Made,
            peak: u16,
        }
        impl Machine for WithAudio {
            fn rate(&self) -> f64 {
                self.made.rate()
            }
            fn run_frame(&mut self, held: Buttons) -> Result<(), String> {
                self.made.run_frame(held)
            }
            fn picture(&self) -> Picture {
                self.made.picture()
            }
            fn save_state(&mut self) -> Vec<u8> {
                self.made.save_state()
            }
            fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
                self.made.load_state(state)
            }
            fn audio_peak(&self) -> Option<u16> {
                Some(self.peak)
            }
        }

        let (default_rec, _) =
            played("audio-none", Ok(Box::new(Made::new(|_, _| ((320, 224), 100)))));
        assert_eq!(default_rec.audio_peak, None);

        let silent = WithAudio { made: Made::new(|_, _| ((320, 224), 100)), peak: 0 };
        let (silent_rec, _) = played("audio-silent", Ok(Box::new(silent)));
        assert_eq!(silent_rec.audio_peak, Some(0));

        let audible = WithAudio { made: Made::new(|_, _| ((320, 224), 100)), peak: 12_345 };
        let (audible_rec, _) = played("audio-audible", Ok(Box::new(audible)));
        assert_eq!(audible_rec.audio_peak, Some(12_345));
    }
}
