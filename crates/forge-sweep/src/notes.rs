//! What a core found of a game as it ran. It is kept beside the run's record as `notes.json`, for
//! whoever works on the emulator, and is never published: `pack` leaves it out.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::play::Machine;
use crate::record;

/// The file beside a run's record.
pub(crate) const FILE: &str = "notes.json";

/// What a core noted of a game, from [`Machine::notes`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notes {
    /// Whether somebody should look at the run, as when the game did something that the core does
    /// not know what to do with. `notes` lists only these runs, unless it is asked for all.
    pub look: bool,
    /// What it found, such as the board that it chose and what the game did with it. It names
    /// nothing of the game's file, and has nothing of its data.
    pub what: Value,
}

/// What `notes.json` has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    /// What identifies the game, as the list of games has it.
    pub game: String,
    /// How far the run had got, in the console's seconds, when this was written.
    pub seconds: f64,
    /// Whether the run had ended. A run whose process crashed or was stopped at its time limit has
    /// what it had up to five seconds before.
    pub ended: bool,
    /// The frames in a second, rounded: how often the state was hashed.
    pub every: u64,
    /// A hash (FNV-1a, 64 bits, in 16 hexadecimal digits) of the console's whole state after every
    /// `every` frames of the run's own, and not of the runs that measured the controls. The same
    /// build gives the same each time, so two builds' sweeps differ from where these do.
    pub states: Vec<String>,
    /// Whether the core asked for a look, the last time that it was asked.
    pub look: bool,
    /// What the core noted when the game was loaded, before its first frame. Null if nothing.
    pub loaded: Value,
    /// What it noted at `seconds`. Null if nothing.
    pub found: Value,
}

/// FNV-1a, 64 bits. It only has to tell two states apart.
pub(crate) fn hash(data: &[u8]) -> u64 {
    data.iter()
        .fold(0xCBF2_9CE4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3))
}

/// What a run keeps of its core as it goes.
pub(crate) struct Notebook(Page);

impl Notebook {
    /// For a game that was just loaded into `machine`.
    pub fn new(game: &str, machine: &dyn Machine) -> Self {
        let loaded = machine.notes().map_or(Value::Null, |notes| notes.what);
        Self(Page {
            game: game.into(),
            seconds: 0.0,
            ended: false,
            every: (machine.rate().round() as u64).max(1),
            states: Vec::new(),
            look: false,
            loaded,
            found: Value::Null,
        })
    }

    /// After the run's own frame `frame`, counted from 1.
    pub fn frame(&mut self, machine: &mut dyn Machine, frame: u64) {
        if frame.is_multiple_of(self.0.every) {
            self.0.states.push(format!("{:016x}", hash(&machine.save_state())));
        }
    }

    /// Writes what it has, and what the core notes now.
    pub fn write(
        &mut self,
        folder: &Path,
        machine: &dyn Machine,
        seconds: f64,
        ended: bool,
    ) -> Result<(), String> {
        let notes = machine.notes().unwrap_or_default();
        (self.0.look, self.0.found) = (notes.look, notes.what);
        (self.0.seconds, self.0.ended) = (seconds, ended);
        let path = folder.join(FILE);
        let text = serde_json::to_string_pretty(&self.0).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// The notes in a run's folder, if there are any.
pub(crate) fn read(folder: &Path) -> Option<Result<Page, String>> {
    let path = folder.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => return Some(Err(format!("{}: {e}", path.display()))),
        Ok(text) => text,
    };
    Some(serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display())))
}

/// Takes the notes out of a run's folder, before the run is done again.
pub(crate) fn remove(folder: &Path) -> Result<(), String> {
    let path = folder.join(FILE);
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

/// A line for each run under `out` that has notes: what identifies the game, the run, its outcome,
/// what the core found (and what it noted when the game was loaded, if that was different), and
/// the game's name. Without `all`, only the runs that the core asked to look at.
pub(crate) fn lines(out: &Path, all: bool) -> (Vec<String>, usize) {
    let (mut lines, mut runs) = (Vec::new(), 0);
    for (folder, record) in record::all(out) {
        let page = match read(&folder) {
            None => continue,
            Some(Err(why)) => {
                eprintln!("left out: {why}");
                continue;
            }
            Some(Ok(page)) => page,
        };
        runs += 1;
        if !all && !page.look {
            continue;
        }
        let mut found = page.found.to_string();
        if page.loaded != page.found {
            found = format!("{found} (when loaded: {})", page.loaded);
        }
        let run = format!("{}-{}", record.id, record.release);
        let outcome = record.outcome.name();
        lines.push(format!("{}\t{run}\t{outcome}\t{found}\t{}", page.game, record.name));
    }
    (lines, runs)
}

/// `notes`: prints [`lines`].
pub(crate) fn list(out: &Path, all: bool) {
    let (lines, runs) = lines(out, all);
    for line in &lines {
        println!("{line}");
    }
    let which = if all { "" } else { " that the core asked to look at" };
    println!("{} runs{which}, of {runs} with notes in {}", lines.len(), out.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games;
    use crate::record::Record;
    use serde_json::json;

    #[test]
    fn notes_list_the_runs_that_the_core_asked_to_look_at_unless_all_are_asked_for() {
        let out = std::env::temp_dir().join(format!("forge-sweep-notes-{}", std::process::id()));
        let list = "da39a3ee5e6b4b0d3255bfef95601890afd80709\ta\tworld-da39a3ee\tA\t\t\t\n";
        let game = games::all(list).into_values().next().unwrap();
        // A run that asked for a look and whose notes changed, one that did not, and one without notes
        let runs = [
            ("a", Some((true, json!({"board": "Ram"})))),
            ("b", Some((false, json!({"board": "Rom"})))),
            ("c", None),
        ];
        for (id, notes) in runs {
            let mut record = Record::new("0123456789ab", &game);
            record.id = id.into();
            let folder = record.folder(&out);
            std::fs::create_dir_all(&folder).unwrap();
            record.write(&folder).unwrap();
            let Some((look, found)) = notes else { continue };
            let page = Page {
                game: "da39a3ee5e6b4b0d3255bfef95601890afd80709".into(),
                seconds: 60.0,
                ended: true,
                every: 60,
                states: vec!["0123456789abcdef".into()],
                look,
                loaded: json!({"board": "Rom"}),
                found,
            };
            std::fs::write(folder.join(FILE), serde_json::to_string(&page).unwrap()).unwrap();
        }
        let (lines, runs) = super::lines(&out, false);
        assert_eq!(runs, 2);
        assert_eq!(
            lines,
            ["da39a3ee5e6b4b0d3255bfef95601890afd80709\ta-world-da39a3ee\tcrashed\t\
             {\"board\":\"Ram\"} (when loaded: {\"board\":\"Rom\"})\tA"]
        );
        let (lines, _) = super::lines(&out, true);
        assert_eq!(lines.len(), 2);
        assert!(lines[1].contains("\t{\"board\":\"Rom\"}\tA"), "{}", lines[1]);
        remove(&out.join("a-world-da39a3ee")).unwrap();
        remove(&out.join("a-world-da39a3ee")).unwrap();
        assert_eq!(super::lines(&out, true).1, 1);
        let _ = std::fs::remove_dir_all(out);
    }
}
