//! An emulator's compatibility database: one repository's files.
//!
//! | File | What |
//! |---|---|
//! | `emulator.json` | [`Emulator`]: the emulator. The hub finds it by this file |
//! | `titles.json` | a list of [`Title`], by id: what titles are called |
//! | `results/<batch>.json` | a [`Batch`]: what one build did on one host |
//!
//! Results change through pull requests and a batch is never edited. Its
//! pictures are not in git: they are one tar in a GitHub release, which the
//! batch names with its SHA-256.
//!
//! Anyone can propose a file, so every field is bounded and an unknown one
//! is refused. None holds a path, a user's name or free text of its
//! sender's. That a batch is valid does not make it true: who merges it
//! vouches for where it came from.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::picture::Control;
use crate::report::{Outcome, Stage, Who, hidden, is_date, is_time, signature};

/// The version of the formats this code writes and reads.
pub const SCHEMA: u32 = 1;

/// The version of batches, which have their own. The first one had no time. It is still read, and
/// [`crate::batch::upgrade`] gives it one.
pub const BATCH_SCHEMA: u32 = 2;
/// The most pictures a run can have. Older batches have this many, and what is published stays.
/// New ones have no more than [`SHOWN`].
pub const PICTURES: u8 = 6;
/// The most pictures that are shown of a release. The results are what matters, and pictures
/// are a bonus, so they get as little room as they can.
pub const SHOWN: usize = 2;

/// Which of a run's pictures are shown, or are packed, in the order they were taken. They are
/// from its middle: the first are often logos, and the last can be a fade.
#[must_use]
pub fn chosen(pictures: usize) -> Range<usize> {
    let first = (pictures / 2).min(pictures.saturating_sub(SHOWN));
    first..pictures.min(first + SHOWN)
}
/// The largest pack of pictures, in bytes: a release's file is under 2 GiB.
const LARGEST_PACK: u64 = 2_000_000_000;
/// The largest JSON file read, in bytes.
const LARGEST_FILE: u64 = 16 << 20;

/// Titles nothing is run, taken or published of, on any emulator: the
/// system, the title's id and why. Only for content it is unlawful or harmful
/// to show at all; what is merely for adults has [`Title::pictures`] off.
pub const BLOCKED: &[(&str, &str, &str)] =
    &[("xbox", "5454007b", "sexual footage of a minor; withdrawn from sale by a court")];

/// Whether nothing may be run or published of a title.
#[must_use]
pub fn is_blocked(system: &str, id: &str) -> bool {
    BLOCKED.iter().any(|(s, i, _)| *s == system && *i == id)
}

/// An emulator (`emulator.json`).
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Emulator {
    /// The version of the format of `emulator.json` ([`SCHEMA`]).
    pub schema: u32,
    /// Its name, and its part of every address.
    pub id: String,
    /// The console, as a plain word (`xbox`).
    pub system: String,
    /// The console's name.
    pub system_name: String,
    /// What it is, in a sentence.
    pub about: String,
    /// Its source's repository (`owner/name`).
    pub source: String,
    /// Where its documentation is on the site (`/xbemu/`).
    pub docs: String,
    /// Where its pictures are on the site (`/xbemu-compatibility/`).
    pub media: String,
}

/// What a title is called (`titles.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Title {
    /// Its id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// What else it is called: its name on the disc, short names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Its publisher.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub publisher: String,
    /// Whether its pictures may be shown. Off for what is for adults, and for what has something
    /// private in its pictures, such as somebody's telephone number.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub pictures: bool,
    /// What is known to be wrong with it in the newest build. Somebody has to have seen it, and
    /// takes it out when it is fixed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known: Vec<Known>,
}

impl Title {
    /// Whether the database takes it: an id that is a word, a name and aliases of at most 120
    /// letters (at most 12 aliases), a publisher of at most 80, and at most a few known problems,
    /// in order.
    ///
    /// # Errors
    /// What is wrong, in a few words.
    pub fn validate(&self) -> Result<(), String> {
        let fine = word(&self.id)
            && name(&self.name)
            && text(&self.publisher, 80)
            && self.aliases.len() <= 12
            && self.aliases.iter().all(|a| name(a))
            && self.known.len() <= KNOWN
            && self.known.iter().all(|k| k.release.is_empty() || word(&k.release))
            && self.known.windows(2).all(|two| two[0] < two[1]);
        if fine { Ok(()) } else { Err("a bad field".into()) }
    }
}

/// Something that is known to be wrong with a title. There is no room for text, as anyone can send
/// a change to it: what it says is one of a few things.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Known {
    /// What is wrong.
    pub problem: Problem,
    /// The release that has it, as in [`Run::release`]. Without one, each of them has it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub release: String,
}

/// What can be wrong with a title.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Problem {
    /// It shows no picture, or almost none.
    NoPicture,
    /// Its pictures are scrambled, or something is missing in them.
    Garbled,
    /// It goes on for a while, and then nothing changes any more or it is black.
    Stops,
    /// The emulator stops it, or ends.
    Crashes,
    /// It has no sound where it should.
    NoSound,
}

impl Problem {
    /// It in words.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::NoPicture => "Shows no picture, or almost none",
            Self::Garbled => "Some graphics are scrambled or missing",
            Self::Stops => "Stops, or goes black, after it has started",
            Self::Crashes => "Crashes",
            Self::NoSound => "Has no sound where it should",
        }
    }
}

/// The most things that can be known to be wrong with a title.
const KNOWN: usize = 12;

pub(crate) const fn yes() -> bool {
    true
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
pub(crate) const fn is_yes(value: &bool) -> bool {
    *value
}

/// The host of a batch, with no more than says what kind of machine it is.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The operating system.
    pub os: String,
    /// The processor's architecture.
    pub arch: String,
    /// The processor's model.
    pub cpu: String,
    /// The graphics processor, as far as it is known.
    pub gpu: String,
}

/// A batch's pictures: a tar in a release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Media {
    /// Where it is: a file of a GitHub release.
    pub url: String,
    /// Its SHA-256, in hexadecimal.
    pub sha256: String,
    /// Its size.
    pub bytes: u64,
}

/// The license of a movie. Each needs its authors to be named, with a link to where it is from.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum License {
    /// Creative Commons Attribution 2.0.
    #[serde(rename = "cc-by-2.0")]
    CcBy2,
    /// Creative Commons Attribution 4.0.
    #[serde(rename = "cc-by-4.0")]
    CcBy4,
}

impl License {
    /// Its name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CcBy2 => "CC BY 2.0",
            Self::CcBy4 => "CC BY 4.0",
        }
    }

    /// Its text.
    #[must_use]
    pub const fn link(self) -> &'static str {
        match self {
            Self::CcBy2 => "https://creativecommons.org/licenses/by/2.0/",
            Self::CcBy4 => "https://creativecommons.org/licenses/by/4.0/",
        }
    }
}

/// A movie that ran a title to its end, and the credit for it. The movie itself is never in a
/// database.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Movie {
    /// Its file's SHA-256, in hexadecimal.
    pub sha256: String,
    /// How many frames it has.
    pub frames: u32,
    /// Who made it. The site names them.
    pub authors: Vec<String>,
    /// Its license.
    pub license: License,
    /// The page that it is from.
    pub source: String,
}

impl Movie {
    fn is_valid(&self) -> bool {
        hex(&self.sha256, 64)
            && self.frames > 0
            && (1..=16).contains(&self.authors.len())
            && self.authors.iter().all(|author| name(author))
            && page(&self.source)
    }
}

/// What one title did.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    /// The title's id.
    pub title: String,
    /// What tells this release of it from others.
    pub release: String,
    /// The emulator's CPU backend.
    pub backend: String,
    /// Who drove it.
    pub method: Who,
    /// How far it got.
    pub stage: Stage,
    /// How the session ended.
    pub outcome: Outcome,
    /// Why, when the emulator stopped it: a [`signature`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// How long it ran, in seconds.
    pub seconds: f64,
    /// When the first picture came, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_picture: Option<f64>,
    /// How many clearly different pictures were seen. It hints at progress
    /// and proves none: a video has many.
    pub scenes: u32,
    /// Whether input reaches it, when that was measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<Control>,
    /// Who saw that it was in its game, or at its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vouched: Option<Who>,
    /// The movie that ran it to its end, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub movie: Option<Movie>,
    /// How many pictures the pack has of it.
    pub pictures: u8,
}

impl Run {
    /// The run's folder, in the pack and on the site.
    #[must_use]
    pub fn folder(&self) -> String {
        format!("{}-{}", self.title, self.release)
    }

    /// Whether the title was still running when its time was up.
    #[must_use]
    pub fn lasted(&self) -> bool {
        self.outcome == Outcome::Running
    }

    /// Whether this run says that something broke since `before`: the title
    /// no longer shows a picture, or no longer lasts. A lower stage alone
    /// does not, since not every run measures its controls.
    #[must_use]
    pub fn broke_since(&self, before: &Self) -> bool {
        (self.stage == Stage::Nothing && before.stage > Stage::Nothing)
            || (!self.lasted() && before.lasted())
    }

    /// Whether a person drove it, and vouches for what it reached.
    fn played(&self) -> bool {
        self.method == Who::Person && self.vouched == Some(Who::Person)
    }

    fn validate(&self) -> Result<(), String> {
        let check = |ok: bool, why: &str| if ok { Ok(()) } else { Err(why.to_owned()) };
        check(word(&self.release) && word(&self.backend), "release and backend are plain words")?;
        check(self.reason == signature(&self.reason), "reason: not a signature")?;
        check((0.0..=86_400.0).contains(&self.seconds), "seconds: out of range")?;
        let first = self.first_picture.unwrap_or(0.0);
        check((0.0..=86_400.0).contains(&first), "first_picture: out of range")?;
        check(self.control.is_none_or(|c| c.is_sane()), "control: out of range")?;
        check(self.pictures <= PICTURES, "pictures: too many")?;
        check(self.vouched != Some(Who::Unattended), "vouched: somebody has to have looked")?;
        check(
            self.stage == Stage::Nothing || self.first_picture.is_some(),
            "stage: needs a first picture",
        )?;
        // A person who played it is the proof that its controls work.
        check(
            !matches!(self.stage, Stage::Responds | Stage::InGame)
                || self.control.is_some_and(|c| c.proven())
                || self.played(),
            "stage: needs a control measurement that is a proof, or a person who played it",
        )?;
        check(
            self.stage < Stage::InGame || self.vouched.is_some(),
            "stage: in-game and playable need somebody who saw it",
        )?;
        check(
            self.stage != Stage::Playable || self.movie.is_some() || self.played(),
            "stage: playable needs a movie, or a person who played it",
        )?;
        check(
            self.movie.as_ref().is_none_or(|m| self.stage == Stage::Playable && m.is_valid()),
            "movie: not whole, or of a title that is not playable",
        )
    }
}

/// What one build did on one host (`results/<id>.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    /// [`BATCH_SCHEMA`], or 1.
    pub schema: u32,
    /// The batch's name: its file's, and its release's tag. It says nothing about the order. New
    /// ones have their time in it, as one commit can be packed more than once in a day.
    pub id: String,
    /// The day it was made (`YYYY-MM-DD`, UTC).
    pub date: String,
    /// The time it was made on that day (`HH:MM:SS`, UTC). Only those of version 1 have none. Those
    /// that were upgraded have the time when their release was published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    /// The emulator.
    pub emulator: String,
    /// The commit it was built from, 12 digits, with no changes.
    pub commit: String,
    /// The host.
    pub host: Host,
    /// The pictures, when there are some.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<Media>,
    /// What the titles did: one run a release and method.
    pub runs: Vec<Run>,
}

/// A whole database.
#[derive(Clone, Debug, PartialEq)]
pub struct Database {
    /// The emulator.
    pub emulator: Emulator,
    /// The titles, by id.
    pub titles: BTreeMap<String, Title>,
    /// The batches, the oldest first.
    pub batches: Vec<Batch>,
}

/// A word safe in a file name and an address.
fn word(s: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b);
    (1..=64).contains(&s.len()) && s.bytes().all(plain)
}

fn text(s: &str, most: usize) -> bool {
    s.chars().count() <= most && !s.chars().any(hidden)
}

/// Text that has to be there.
fn name(s: &str) -> bool {
    !s.trim().is_empty() && text(s, 120)
}

fn hex(s: &str, digits: usize) -> bool {
    s.len() == digits && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A place on the site: `/word/`.
fn place(s: &str) -> bool {
    s.strip_prefix('/').and_then(|s| s.strip_suffix('/')).is_some_and(word)
}

/// A web page. It has nothing that could mean something else in a page that links to it.
fn page(url: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_./".contains(&b);
    url.strip_prefix("https://").is_some_and(|rest| {
        let host = rest.split('/').next().unwrap_or_default();
        host.contains('.') && !host.starts_with('.') && rest.len() <= 200 && rest.bytes().all(plain)
    })
}

/// A GitHub release's file, and nothing else: `.../owner/repo/releases/download/tag/file`.
fn release_file(url: &str) -> bool {
    let part = |p: &&str| {
        !p.is_empty()
            && !p.starts_with('.')
            && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    let parts = url.strip_prefix("https://github.com/").map(|u| u.split('/').collect::<Vec<_>>());
    parts.is_some_and(|p| {
        p.len() == 6 && p[2] == "releases" && p[3] == "download" && p.iter().all(part)
    })
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > LARGEST_FILE {
        return Err("not a plain file of a fit size".into());
    }
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

impl Emulator {
    fn validate(&self) -> Result<(), String> {
        let source = self.source.split('/').collect::<Vec<_>>();
        let fine = self.schema == SCHEMA
            && word(&self.id)
            && word(&self.system)
            && name(&self.system_name)
            && name(&self.about)
            && source.len() == 2
            && source.iter().all(|s| word(s))
            && place(&self.docs)
            && place(&self.media);
        if fine { Ok(()) } else { Err("a field is missing, too long or not of its kind".into()) }
    }
}

impl Batch {
    /// Checks the batch by itself.
    ///
    /// # Errors
    /// What is wrong with it.
    pub fn validate(&self) -> Result<(), String> {
        let check = |ok: bool, why: &str| if ok { Ok(()) } else { Err(why.to_owned()) };
        match (self.schema, &self.time) {
            (1, None) => {}
            (1, Some(_)) => return Err("time: version 1 has none".into()),
            (BATCH_SCHEMA, Some(time)) => check(is_time(time), "time: not HH:MM:SS")?,
            (BATCH_SCHEMA, None) => return Err("time: it has to say when it was made".into()),
            _ => return Err("schema: not a version this code reads".into()),
        }
        check(word(&self.id) && word(&self.emulator), "id and emulator are plain words")?;
        check(is_date(&self.date), "date: not YYYY-MM-DD")?;
        check(
            hex(&self.commit, 12),
            "commit: not 12 hexadecimal digits (a build with local changes cannot be reported)",
        )?;
        let host = &self.host;
        check(word(&host.os) && word(&host.arch), "host: os and arch are plain words")?;
        check(text(&host.cpu, 80) && text(&host.gpu, 80), "host: bad text")?;
        if let Some(media) = &self.media {
            check(release_file(&media.url), "media.url: not a GitHub release's file")?;
            check(hex(&media.sha256, 64), "media.sha256: not a SHA-256")?;
            check(media.bytes <= LARGEST_PACK, "media.bytes: too large")?;
        }
        let mut seen = BTreeSet::new();
        for run in &self.runs {
            let at = |why: String| format!("{}: {why}", run.folder());
            check(word(&run.title), "a title's id is not a plain word")?;
            run.validate().map_err(at)?;
            check(run.pictures == 0 || self.media.is_some(), "pictures, and no media")?;
            if !seen.insert((run.folder(), run.method.name())) {
                return Err(at("more than one run".into()));
            }
        }
        Ok(())
    }
}

/// Reads and checks a database.
///
/// # Errors
/// Everything that is wrong with it, one line each.
pub fn load(dir: &Path) -> Result<Database, Vec<String>> {
    let emulator: Emulator = read(&dir.join("emulator.json"))
        .and_then(|e: Emulator| e.validate().map(|()| e))
        .map_err(|e| vec![format!("emulator.json: {e}")])?;
    let list: Vec<Title> =
        read(&dir.join("titles.json")).map_err(|e| vec![format!("titles.json: {e}")])?;
    let mut wrong = Vec::new();
    let mut titles = BTreeMap::new();
    let mut last = String::new();
    for title in list {
        if let Err(why) = title.validate() {
            wrong.push(format!("titles.json: {}: {why}", title.id.escape_debug()));
        }
        if title.id <= last {
            wrong.push(format!("titles.json: {}: out of order or twice", title.id.escape_debug()));
        }
        if is_blocked(&emulator.system, &title.id) {
            wrong.push(format!("titles.json: {}: nothing is published of this title", title.id));
        }
        last.clone_from(&title.id);
        titles.insert(title.id.clone(), title);
    }
    let mut batches = Vec::new();
    let results = dir.join("results");
    let mut paths = Vec::new();
    if results.is_dir() {
        match fs::read_dir(&results) {
            Ok(entries) => paths.extend(entries.flatten().map(|e| e.path())),
            Err(e) => wrong.push(format!("results: {e}")),
        }
    }
    // What keeps the folder in git before there are batches.
    paths.retain(|path| !path.ends_with(".gitkeep"));
    paths.sort();
    for path in paths {
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let shown = file.escape_debug().to_string();
        let batch: Result<Batch, String> =
            read(&path).and_then(|b: Batch| b.validate().map(|()| b));
        match batch {
            Err(why) => wrong.push(format!("results/{shown}: {why}")),
            Ok(batch) => {
                if file != format!("{}.json", batch.id) {
                    wrong.push(format!("results/{shown}: is batch {}", batch.id));
                }
                if batch.emulator != emulator.id {
                    wrong.push(format!("results/{shown}: is about another emulator"));
                }
                for run in &batch.runs {
                    let folder = run.folder();
                    if is_blocked(&emulator.system, &run.title) {
                        wrong.push(format!(
                            "results/{shown}: {folder}: nothing is published of this title"
                        ));
                    }
                    match titles.get(&run.title) {
                        None => {
                            wrong.push(format!("results/{shown}: {folder}: not in titles.json"))
                        }
                        Some(t) if !t.pictures && run.pictures > 0 => wrong
                            .push(format!("results/{shown}: {folder}: its pictures are not shown")),
                        Some(_) => {}
                    }
                }
                batches.push(batch);
            }
        }
    }
    batches.sort_by(|a, b| (&a.date, &a.time, &a.id).cmp(&(&b.date, &b.time, &b.id)));
    // What the site shows depends on which one is newer, so that is never guessed. None comes before
    // all times, so one without a time is next to another one of its day
    for pair in batches.windows(2) {
        let [a, b] = pair else { continue };
        if a.date == b.date && (a.time.is_none() || a.time == b.time) {
            wrong.push(format!(
                "results: nothing says which of {} and {} is newer. `forge upgrade` gives one \
                 without a time its time",
                a.id, b.id
            ));
        }
    }
    if wrong.is_empty() { Ok(Database { emulator, titles, batches }) } else { Err(wrong) }
}

impl Database {
    /// Where the pictures shown of each release come from: the newest batch
    /// that has some, by the release's folder, with their number. A newer
    /// batch replaces the ones shown, so what the site serves does not grow
    /// with the number of batches.
    #[must_use]
    pub fn shown(&self) -> BTreeMap<String, (&Batch, u8)> {
        let mut shown = BTreeMap::new();
        for batch in &self.batches {
            for run in batch.runs.iter().filter(|run| run.pictures > 0) {
                shown.insert(run.folder(), (batch, run.pictures));
            }
        }
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> Run {
        Run {
            title: "00000001".into(),
            release: "1-0".into(),
            backend: "kvm".into(),
            method: Who::Unattended,
            stage: Stage::Picture,
            outcome: Outcome::Running,
            reason: String::new(),
            seconds: 45.0,
            first_picture: Some(1.5),
            scenes: 7,
            control: None,
            vouched: None,
            movie: None,
            pictures: 2,
        }
    }

    fn batch(id: &str, date: &str) -> Batch {
        Batch {
            schema: 1,
            id: id.into(),
            date: date.into(),
            time: None,
            emulator: "emu".into(),
            commit: "0123456789ab".into(),
            host: Host {
                os: "linux".into(),
                arch: "x86_64".into(),
                cpu: "Some CPU".into(),
                gpu: "8086:56a1".into(),
            },
            media: Some(Media {
                url: "https://github.com/o/r/releases/download/t/f.tar".into(),
                sha256: "0".repeat(64),
                bytes: 10,
            }),
            runs: vec![run()],
        }
    }

    /// Writes a database with these titles and batches, and loads it.
    fn load_with(
        test: &str,
        system: &str,
        titles: &[Title],
        batches: &[Batch],
    ) -> Result<Database, Vec<String>> {
        let dir = std::env::temp_dir().join(format!("forge-data-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("results")).unwrap();
        let emulator = Emulator {
            schema: SCHEMA,
            id: "emu".into(),
            system: system.into(),
            system_name: "Console".into(),
            about: "An emulator.".into(),
            source: "emuforge/emu".into(),
            docs: "/emu/".into(),
            media: "/emu-compatibility/".into(),
        };
        let write = |file: String, text: serde_json::Result<String>| {
            fs::write(dir.join(file), text.unwrap()).unwrap();
        };
        write("emulator.json".into(), serde_json::to_string(&emulator));
        write("titles.json".into(), serde_json::to_string(titles));
        for batch in batches {
            write(format!("results/{}.json", batch.id), serde_json::to_string(batch));
        }
        let loaded = load(&dir);
        let _ = fs::remove_dir_all(&dir);
        loaded
    }

    fn title(id: &str) -> Title {
        Title {
            id: id.into(),
            name: "A Title".into(),
            aliases: Vec::new(),
            publisher: String::new(),
            pictures: true,
            known: Vec::new(),
        }
    }

    #[test]
    fn what_is_known_to_be_wrong_is_one_of_a_few_things() {
        let known = |problem, release: &str| Known { problem, release: release.into() };
        let with = |known: Vec<Known>| Title { known, ..title("00000001") };
        let loaded = |t: Title| load_with("known", "xbox", &[t], &[]);

        let both = vec![known(Problem::NoPicture, "japan-1"), known(Problem::Garbled, "")];
        let text = serde_json::to_string(&with(both.clone())).unwrap();
        let expected =
            r#""known":[{"problem":"no-picture","release":"japan-1"},{"problem":"garbled"}]"#;
        assert!(text.contains(expected), "{text}");
        assert_eq!(loaded(with(both.clone())).unwrap().titles["00000001"].known, both);
        // Without any, a title is as it was before
        assert!(!serde_json::to_string(&title("00000001")).unwrap().contains("known"));

        let reversed = both.into_iter().rev().collect();
        assert!(loaded(with(reversed)).is_err(), "they are in order");
        let twice = vec![known(Problem::Crashes, ""); 2];
        assert!(loaded(with(twice)).is_err());
        assert!(loaded(with(vec![known(Problem::Crashes, "../x")])).is_err());
        let many = (0..=KNOWN).map(|n| known(Problem::Stops, &format!("r-{n:02}"))).collect();
        assert!(loaded(with(many)).is_err());
        // There is no room for text
        for wrong in [
            r#"{"problem":"It is broken"}"#,
            r#"{"problem":"garbled","note":"x"}"#,
            r#"{"release":"japan-1"}"#,
        ] {
            assert!(serde_json::from_str::<Known>(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_pictures_that_are_chosen_are_from_the_middle_and_stay_chosen() {
        let all = [0..0, 0..1, 0..2, 1..3, 2..4, 2..4, 3..5];
        for (pictures, chosen_ones) in all.into_iter().enumerate() {
            assert_eq!(chosen(pictures), chosen_ones, "of {pictures}");
        }
        for pictures in 0..100 {
            let packed = chosen(pictures);
            assert!(packed.end <= pictures && packed.len() == pictures.min(SHOWN));
            assert_eq!(chosen(packed.len()), 0..packed.len(), "a new pack's are all shown");
        }
    }

    #[test]
    fn a_newer_batch_replaces_the_pictures_shown() {
        let batches = [batch("b", "2026-01-01"), batch("a", "2026-01-02")];
        let db = load_with("shown", "xbox", &[title("00000001")], &batches).unwrap();
        assert_eq!(db.batches.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        let shown = db.shown();
        assert_eq!(shown["00000001-1-0"].0.id, "a");
        assert_eq!(shown.len(), 1);
    }

    #[test]
    fn nothing_is_taken_of_a_blocked_title() {
        for (system, id, _) in BLOCKED {
            let mut b = batch("a", "2026-01-01");
            b.runs[0].title = (*id).into();
            b.runs[0].pictures = 0;
            let wrong = load_with("blocked", system, &[title(id)], &[b]).unwrap_err();
            assert_eq!(wrong.len(), 2, "its name and its run: {wrong:?}");
        }
    }

    #[test]
    fn pictures_of_a_title_that_shows_none_are_refused() {
        let hidden = Title { pictures: false, ..title("00000001") };
        assert!(
            load_with("hidden", "xbox", std::slice::from_ref(&hidden), &[batch("a", "2026-01-01")])
                .is_err()
        );
        let mut b = batch("a", "2026-01-01");
        b.runs[0].pictures = 0;
        assert!(load_with("hidden2", "xbox", &[hidden], &[b]).is_ok());
    }

    #[test]
    fn a_batch_out_of_place_or_of_a_title_without_a_name_is_refused() {
        let b = batch("a", "2026-01-01");
        assert!(load_with("nameless", "xbox", &[], std::slice::from_ref(&b)).is_err());
        let unsorted = [title("00000002"), title("00000001")];
        assert!(load_with("unsorted", "xbox", &unsorted, &[b]).is_err());
    }

    #[test]
    fn a_batch_cannot_point_elsewhere_or_leave_its_folder() {
        let refused = |change: fn(&mut Batch)| {
            let mut b = batch("a", "2026-01-01");
            change(&mut b);
            assert!(b.validate().is_err(), "{b:?}");
        };
        assert_eq!(batch("a", "2026-01-01").validate(), Ok(()));
        refused(|b| b.id = "../a".into());
        refused(|b| b.commit.push_str("-dirty"));
        refused(|b| b.runs[0].release = "../x".into());
        refused(|b| b.runs[0].seconds = f64::NAN);
        refused(|b| b.runs[0].pictures = PICTURES + 1);
        refused(|b| b.media = None);
        refused(|b| b.runs.push(run()));
        for url in [
            "http://github.com/o/r/releases/download/t/f",
            "https://example.org/o/r/releases/download/t/f",
            "https://github.com/o/r/releases/download/../f",
            "https://github.com/o/r/releases/download/t/f?x=1",
            "https://github.com/o/r/raw/main/t/f",
        ] {
            assert!(!release_file(url), "{url}");
        }
    }

    #[test]
    fn a_stage_needs_its_evidence() {
        let proof = Control { noise: 0.1, left_right: 20.0, idle_input: 5.0 };
        let claim = |stage, method, control, vouched| {
            Run { stage, method, control, vouched, ..run() }.validate().is_ok()
        };
        // A measurement proves that it responds, whoever drove it. Only somebody who saw it says
        // that it is the game.
        let weak = Control { left_right: 0.5, ..proof };
        assert!(claim(Stage::Responds, Who::Unattended, Some(proof), None));
        assert!(!claim(Stage::Responds, Who::Unattended, Some(weak), None));
        assert!(!claim(Stage::Responds, Who::Unattended, None, None));
        assert!(!claim(Stage::InGame, Who::Unattended, Some(proof), None));
        assert!(claim(Stage::InGame, Who::Unattended, Some(proof), Some(Who::Agent)));
        assert!(!claim(Stage::Responds, Who::Agent, None, None));
        assert!(claim(Stage::Responds, Who::Agent, Some(proof), None));
        assert!(!claim(Stage::InGame, Who::Agent, Some(proof), None));
        assert!(claim(Stage::InGame, Who::Agent, Some(proof), Some(Who::Agent)));
        // A person who played it needs no measurement, and vouches for it themselves.
        assert!(claim(Stage::InGame, Who::Person, None, Some(Who::Person)));
        assert!(claim(Stage::Responds, Who::Person, None, Some(Who::Person)));
        assert!(!claim(Stage::InGame, Who::Person, None, Some(Who::Agent)));
        assert!(!claim(Stage::InGame, Who::Agent, None, Some(Who::Person)));
    }

    #[test]
    fn playable_needs_an_ending_that_somebody_saw_and_credit_for_a_movie() {
        let movie = Movie {
            sha256: "a".repeat(64),
            frames: 100,
            authors: vec!["Somebody".into()],
            license: License::CcBy2,
            source: "https://example.org/movies/1M".into(),
        };
        let claim = |method, vouched, movie| {
            Run { stage: Stage::Playable, method, vouched, movie, ..run() }.validate().is_ok()
        };
        let (agent, person) = (Some(Who::Agent), Some(Who::Person));
        assert!(claim(Who::Unattended, agent, Some(movie.clone())));
        assert!(claim(Who::Person, person, None));
        assert!(!claim(Who::Unattended, None, Some(movie.clone())), "nobody saw the ending");
        assert!(!claim(Who::Unattended, agent, None) && !claim(Who::Agent, agent, None));
        assert!(!claim(Who::Person, agent, None), "a person played it, and vouches for it");
        for wrong in [
            Movie { authors: vec![], ..movie.clone() },
            Movie { authors: vec![" ".into()], ..movie.clone() },
            Movie { sha256: "a".into(), ..movie.clone() },
            Movie { source: "http://example.org/1M".into(), ..movie.clone() },
            Movie { source: "https://example.org/\"><script>".into(), ..movie.clone() },
            Movie { frames: 0, ..movie.clone() },
        ] {
            assert!(!claim(Who::Unattended, agent, Some(wrong)));
        }
        let picture = Run { movie: Some(movie.clone()), ..run() };
        assert!(picture.validate().is_err(), "only what is playable has a movie");
        let text = serde_json::to_string(&movie).unwrap();
        assert!(text.contains(r#""license":"cc-by-2.0""#), "{text}");
        assert_eq!(serde_json::from_str::<Movie>(&text).unwrap(), movie);
    }

    fn timed(id: &str, date: &str, time: &str) -> Batch {
        Batch { schema: BATCH_SCHEMA, time: Some(time.into()), ..batch(id, date) }
    }

    #[test]
    fn batches_are_in_the_order_they_were_made_whatever_their_names() {
        let day = "2026-11-30";
        // The first commit comes after the second one by name
        let older = timed("2026-11-30-deacbad304df-linux-x86_64", day, "05:38:10");
        let newer = timed("2026-11-30-57290d0ad4a1-linux-x86_64", day, "17:05:33");
        let next = batch("2026-12-01-000000000000-linux-x86_64", "2026-12-01");
        let before = batch("z", "2026-11-29");
        let all = [next.clone(), newer.clone(), before.clone(), older.clone()];
        let data = load_with("order", "xbox", &[title("00000001")], &all).unwrap();
        assert_eq!(data.batches, [before, older, newer, next]);
    }

    #[test]
    fn the_order_of_one_day_is_never_guessed() {
        let day = "2026-11-30";
        let load = |test: &str, all: &[Batch]| load_with(test, "xbox", &[title("00000001")], all);
        let (a, b) = (batch("a", day), batch("b", day));
        let (early, late) = (timed("c", day, "01:00:00"), timed("d", day, "02:00:00"));
        for (n, all) in [
            vec![a.clone(), b],
            vec![a.clone(), early.clone()],
            vec![late.clone(), a.clone(), early.clone()],
            vec![early.clone(), timed("e", day, "01:00:00")],
        ]
        .iter()
        .enumerate()
        {
            let wrong = load(&format!("guess-{n}"), all).unwrap_err();
            assert_eq!(wrong.len(), 1, "{wrong:?}");
            assert!(wrong[0].contains("which of") && wrong[0].contains("newer"), "{wrong:?}");
        }
        // One of version 1 that is alone on its day is still read
        assert!(load("alone", &[a, timed("f", "2026-12-01", "00:00:00")]).is_ok());
        assert!(load("times", &[late, early]).is_ok());
    }

    #[test]
    fn a_batch_says_when_it_was_made() {
        let day = "2026-11-30";
        assert!(timed("a", day, "23:59:59").validate().is_ok());
        for time in ["", "24:00:00", "23:60:00", "23:59:60", "1:00:00", "010000", "01:00:00Z"] {
            assert!(timed("a", day, time).validate().is_err(), "{time}");
        }
        assert!(Batch { schema: 2, ..batch("a", day) }.validate().is_err());
        assert!(Batch { schema: 1, ..timed("a", day, "01:00:00") }.validate().is_err());
        assert!(Batch { schema: 3, ..timed("a", day, "01:00:00") }.validate().is_err());
    }

    #[test]
    fn only_a_lost_picture_or_an_early_end_says_that_something_broke() {
        let fine = run();
        let in_game = Run { stage: Stage::InGame, ..run() };
        assert!(!fine.broke_since(&in_game) && !in_game.broke_since(&fine));
        let black = Run { stage: Stage::Nothing, ..run() };
        let fatal = Run { outcome: Outcome::Fatal, ..run() };
        assert!(black.broke_since(&fine) && fatal.broke_since(&fine));
        assert!(!fatal.broke_since(&fatal) && !fine.broke_since(&fatal));
    }

    #[test]
    fn a_field_the_format_does_not_have_is_refused() {
        let text = serde_json::to_string(&batch("a", "2026-01-01")).unwrap();
        assert!(serde_json::from_str::<Batch>(&text).is_ok());
        let more = text.replacen('{', "{\"path\":\"/home/someone\",", 1);
        assert!(serde_json::from_str::<Batch>(&more).is_err());
    }
}
