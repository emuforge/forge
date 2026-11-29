//! Runs one core with one game, and writes down what it did.

use std::io::{BufWriter, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::Res;
use crate::retro::Host;

/// A core, with the options that make it do the same work as the other one.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Core {
    /// Its library.
    pub core: PathBuf,
    /// Its libretro options.
    #[serde(default)]
    pub options: std::collections::BTreeMap<String, String>,
}

/// What a run is to do, and where what it did is written.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Job {
    pub core: PathBuf,
    pub options: Vec<(String, String)>,
    pub game: PathBuf,
    pub kind: String,
    /// A folder for the core's saves. It is never the games' folder.
    pub data: PathBuf,
    pub script: Option<PathBuf>,
    /// Frames that are not timed, and frames that are.
    pub warmup: u32,
    pub frames: u32,
    /// A hash of the memory after each frame, eight bytes each.
    pub memory_log: Option<PathBuf>,
    /// The whole memory at the end.
    pub memory: Option<PathBuf>,
    /// Every so many frames' pictures, for a comparison.
    pub pictures: Option<PathBuf>,
    pub pictures_every: u32,
    /// The sound: two samples of 16 bits for each moment.
    pub sound: Option<PathBuf>,
    /// The last frame as a PPM file.
    pub shot: Option<PathBuf>,
    pub verbose: bool,
}

/// What a run says.
#[derive(Debug, Deserialize, Serialize)]
pub struct Done {
    pub core: String,
    pub frames: u32,
    pub us_per_frame: f64,
    pub sample_rate: f64,
}

/// Reads the one game of this kind in a zip, or a file. It is only read, and nothing is unpacked
/// to disk.
pub fn read_game(path: &Path, kind: &str) -> Res<Vec<u8>> {
    let mut data = Vec::new();
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)?;
        let end = format!(".{}", kind.to_ascii_lowercase());
        let names: Vec<String> = zip
            .file_names()
            .filter_map(Result::ok)
            .filter(|name| name.to_ascii_lowercase().ends_with(&end))
            .map(std::borrow::Cow::into_owned)
            .collect();
        let [name] = names.as_slice() else {
            return Err(format!("{} has {} {end} files", path.display(), names.len()).into());
        };
        zip.by_name(name)?.read_to_end(&mut data)?;
    } else {
        std::fs::File::open(path)?.read_to_end(&mut data)?;
    }
    Ok(data)
}

/// The RetroPad's buttons, by their libretro numbers.
const BUTTONS: [&str; 16] = [
    "south", "west", "select", "start", "up", "down", "left", "right", "east", "north", "l1", "r1",
    "l2", "r2", "l3", "r3",
];

/// From which frame, until before which frame, and which buttons are held.
type Held = (u32, u32, u16);

/// Reads a script of the first player's buttons. Each line is `FIRST END BUTTON...`: they are
/// held from frame FIRST until before frame END. `#` starts a comment.
pub fn read_script(text: &str) -> Res<Vec<Held>> {
    let mut script = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let wrong = |what: &str| format!("line {} of the script: {what}", i + 1);
        let mut words = line.split('#').next().unwrap_or_default().split_whitespace();
        let Some(first) = words.next() else { continue };
        let end = words.next().ok_or_else(|| wrong("it has no end"))?;
        let mut held = 0;
        for word in words {
            let button = BUTTONS.iter().position(|b| *b == word);
            held |= 1u16 << button.ok_or_else(|| wrong(&format!("there is no button {word}")))?;
        }
        let frame = |word: &str| word.parse().map_err(|_| wrong("a frame is a number"));
        script.push((frame(first)?, frame(end)?, held));
    }
    Ok(script)
}

fn held(script: &[Held], frame: u32) -> u16 {
    script
        .iter()
        .filter(|(first, end, _)| (*first..*end).contains(&frame))
        .fold(0, |all, (.., buttons)| all | buttons)
}

/// FNV-1a. It only has to tell two memories apart.
pub fn hash(data: &[u8]) -> u64 {
    data.iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// Does a run. A process does only one, as libretro's callbacks have no context.
pub fn run(job: &Job) -> Res<Done> {
    let game = read_game(&job.game, &job.kind)?;
    let script = match &job.script {
        Some(path) => read_script(&std::fs::read_to_string(path)?)?,
        None => Vec::new(),
    };
    // Worked out before anything is timed.
    let buttons: Vec<u16> = (0..job.warmup + job.frames).map(|f| held(&script, f)).collect();
    std::fs::create_dir_all(&job.data)?;
    let mut host = Host::open(&job.core, &job.data, &job.options, &job.kind, job.verbose)?;
    host.load(&game)?;
    let create = |path: &Option<PathBuf>| -> Res<_> {
        Ok(path.as_ref().map(std::fs::File::create).transpose()?.map(BufWriter::new))
    };
    let (mut memory_log, mut pictures) = (create(&job.memory_log)?, create(&job.pictures)?);
    if job.sound.is_some() {
        host.keep_sound();
    }
    let every = job.pictures_every.max(1);
    let mut began = Instant::now();
    for (frame, &buttons) in (0..).zip(&buttons) {
        if frame == job.warmup {
            began = Instant::now();
        }
        host.set_buttons([buttons, 0]);
        let picture = pictures.is_some() && frame % every == 0;
        let last = job.shot.is_some() && frame + 1 == job.warmup + job.frames;
        host.set_capture(picture || last);
        host.run();
        if let Some(file) = &mut memory_log {
            let memory = host.system_ram();
            if memory.is_empty() {
                return Err("the core does not give out its memory".into());
            }
            file.write_all(&hash(&memory).to_le_bytes())?;
        }
        if picture && let Some(file) = &mut pictures {
            host.picture().write_indices(file)?;
        }
    }
    let us_per_frame = began.elapsed().as_secs_f64() * 1e6 / f64::from(job.frames.max(1));
    if let Some(path) = &job.memory {
        std::fs::write(path, host.system_ram())?;
    }
    if let Some(path) = &job.sound {
        let bytes: Vec<u8> = host.sound().iter().flat_map(|s| s.to_le_bytes()).collect();
        std::fs::write(path, bytes)?;
    }
    if let Some(path) = &job.shot {
        host.picture().write_ppm(path)?;
    }
    for file in [&mut memory_log, &mut pictures].into_iter().flatten() {
        file.flush()?;
    }
    Ok(Done {
        core: host.name(),
        frames: job.frames,
        us_per_frame,
        sample_rate: host.sample_rate(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_holds_buttons_until_before_its_end() {
        let script = read_script("# a comment\n10 12 start\n11 20 east right # two\n\n").unwrap();
        assert_eq!([9, 10, 11, 12, 20].map(|f| held(&script, f)), [0, 8, 0x188, 0x180, 0]);
    }

    #[test]
    fn a_mistake_in_a_script_says_its_line() {
        for text in ["1 2 start\n3", "\n1 2 fire", "\nx 2 up"] {
            assert!(read_script(text).unwrap_err().to_string().starts_with("line 2 "), "{text}");
        }
    }
}
