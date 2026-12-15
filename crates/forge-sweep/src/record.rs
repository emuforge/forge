//! What a lab keeps of a run, and the published run made from it. It has nothing of the file
//! that the game was in.

use std::path::{Path, PathBuf};

use forge_lab::batch::tenths;
use forge_lab::data::{Movie, Run};
use forge_lab::picture::Control;
use forge_lab::report::{Outcome, Stage, Who, signature, today};
use serde::{Deserialize, Serialize};

use crate::games::Game;

const FILE: &str = "sweep.json";

/// One run of one release: unattended, or a person's session (`play`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    /// The title's id, and which release of it.
    pub id: String,
    pub release: String,
    pub name: String,
    /// The build that ran it, and the day.
    pub commit: String,
    pub date: String,
    /// How it ended, and why.
    pub outcome: Outcome,
    pub why: String,
    /// How long the game ran, in the console's seconds.
    pub seconds: f64,
    /// When the first picture came.
    pub first_picture: Option<f64>,
    /// How many clearly different pictures were seen.
    pub scenes: u32,
    /// What its controls did, where they did the most that can be played.
    #[serde(default)]
    pub control: Option<Control>,
    /// Whether the directions did it. With the other buttons, it can be a demo that ends.
    #[serde(default)]
    pub directions: bool,
    /// Who saw that the controls were measured in its game, or saw its ending.
    #[serde(default)]
    pub vouched: Option<Who>,
    /// The movie that ran it to its end.
    #[serde(default)]
    pub movie: Option<Movie>,
    /// Whether a person played it, in the app (`play`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub person: bool,
    /// For how many frames the person held a button or moved a stick.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub held: u64,
    /// How far the person says it got (`played`). Until they say it, nothing of the run is packed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached: Option<Stage>,
    /// Peak audio amplitude observed across the run, if the core measured audio (`Some(0)` means
    /// total silence). Never published in batches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_peak: Option<u16>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde gives a reference
const fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Record {
    /// The record of a run that has not begun. It says that the process crashed: what is left if
    /// the run never writes its own.
    pub fn new(commit: &str, game: &Game) -> Self {
        Self {
            id: game.id.into(),
            release: game.release.into(),
            name: game.name.into(),
            commit: commit.into(),
            date: today(),
            outcome: Outcome::Crashed,
            why: String::new(),
            seconds: 0.0,
            first_picture: None,
            scenes: 0,
            control: None,
            directions: false,
            vouched: None,
            movie: None,
            person: false,
            held: 0,
            reached: None,
            audio_peak: None,
        }
    }

    /// The run's folder under `out`: the same for the same release.
    pub fn folder(&self, out: &Path) -> PathBuf {
        out.join(format!("{}-{}", self.id, self.release))
    }

    pub fn read(folder: &Path) -> Result<Self, String> {
        let path = folder.join(FILE);
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn write(&self, folder: &Path) -> Result<(), String> {
        let path = folder.join(FILE);
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Whether there is one in this folder.
    pub fn is_in(folder: &Path) -> bool {
        folder.join(FILE).exists()
    }

    /// Takes the record out of this folder, if there is one.
    pub fn remove(folder: &Path) -> Result<(), String> {
        let path = folder.join(FILE);
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", path.display()))
            }
            _ => Ok(()),
        }
    }

    /// How far it got. Each stage needs its evidence, as forge checks too. A person's session is
    /// where they say, which `played` checked against what the app saw.
    fn stage(&self) -> Stage {
        if let (true, Some(reached)) = (self.person, self.reached) {
            return reached;
        }
        match (&self.movie, self.control.filter(Control::proven), self.vouched) {
            (Some(_), _, Some(_)) => Stage::Playable,
            (_, Some(_), Some(_)) => Stage::InGame,
            (_, Some(_), None) => Stage::Responds,
            _ if self.first_picture.is_some() => Stage::Picture,
            _ => Stage::Nothing,
        }
    }

    /// The run to publish.
    pub fn run(&self) -> Run {
        let stage = self.stage();
        Run {
            title: self.id.clone(),
            release: self.release.clone(),
            backend: "interpreter".into(),
            method: if self.person { Who::Person } else { Who::Unattended },
            stage,
            outcome: self.outcome,
            reason: signature(&self.why),
            seconds: tenths(self.seconds),
            first_picture: self.first_picture.map(tenths),
            scenes: self.scenes,
            control: self.control,
            vouched: if self.person {
                self.reached.map(|_| Who::Person)
            } else {
                self.vouched.filter(|_| stage >= Stage::InGame)
            },
            movie: self.movie.clone().filter(|_| stage == Stage::Playable),
            pictures: 0,
        }
    }
}

/// Every record under `out`, with its folder, by title.
pub fn all(out: &Path) -> Vec<(PathBuf, Record)> {
    let mut records = Vec::new();
    for folder in std::fs::read_dir(out).into_iter().flatten().flatten().map(|e| e.path()) {
        if folder.join(FILE).is_file() {
            match Record::read(&folder) {
                Ok(record) => records.push((folder, record)),
                Err(why) => eprintln!("left out: {why}"),
            }
        }
    }
    records.sort_by(|(_, a), (_, b)| (&a.id, &a.release).cmp(&(&b.id, &b.release)));
    records
}
