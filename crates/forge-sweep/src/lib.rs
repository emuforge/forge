//! The lab of a stepped console: it runs games without a window and with nobody looking
//! (`sweep`), says what they did (`summary`), notes what somebody saw of them (`vouch`), and makes
//! what is published of them (`pack`). A person can also play a game in the emulator's app, and
//! say how far it got (`play` and `played`, in [`person`]).
//!
//! An emulator's lab is a [`Lab`], its list of games, and a call of [`main`]. It is the same for
//! every console, so that their results are about the same things:
//!
//! - **Which games:** only those in the list, which has a line for each release (see [`games`]).
//!   A game is known by what is in it, and not by its file's name.
//! - **What a run is:** each game runs in a process of its own, with a limit on its time. It gets
//!   the same buttons in every run of its kind (see [`Buttons`]), so the same build does the same
//!   each time.
//! - **What shows that a game responds:** every five seconds, it goes on from one state without
//!   buttons and with different ones, and the pictures are compared. Then the run goes on from
//!   that state, as if nothing was measured.
//! - **What is not a result:** a file that cannot be read. It says nothing about the game, so it is
//!   left out, and has no record.
//! - **What is kept:** a record and a few pictures. Neither has anything of the game's file.
//!   Beside them, the core's notes (see [`Notes`]): what it found of the game, and a hash of its
//!   state every second. They are for whoever works on the emulator, `notes` lists them, and they
//!   are never published.
//!
//! What differs from one console to another is said by its [`Machine`], with a default for each
//! that most consoles keep: what its core notes ([`Machine::notes`]), and whether its Start is a
//! pause button that a run never presses ([`Machine::start_button`]). `steady` checks that a core
//! does what a [`Machine`] has to: the same each time, and the same from its own state.
#![forbid(unsafe_code)]

pub mod games;
mod notes;
mod person;
mod play;
mod record;
mod steady;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use forge_lab::batch::{self, Found};
use forge_lab::data::{self, Movie};
use forge_lab::queue::{self, Ended};
use forge_lab::report::{Outcome, Stage, Who, signature};
use serde::Deserialize;

use games::Game;
pub use notes::Notes;
pub use play::{Buttons, Machine, Picture, StartButton};
use record::Record;
/// For [`Notes`]: the same `serde_json` as forge-sweep's.
pub use serde_json;
pub use steady::{Steady, steady};

/// Why a game was not started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotStarted {
    /// Its file cannot be read, or is damaged. This says nothing about the game, so it is left out.
    File,
    /// The emulator cannot start the game. This is published, so it must not have anything of the
    /// file or its name, and a number in it should be a part of a word.
    Game(String),
}

/// What an emulator's lab gives.
pub struct Lab {
    /// The emulator's id, such as `nesemu`. Its database is `emuforge/<id>-compatibility`.
    pub emulator: &'static str,
    /// The console, as the database's `emulator.json` has it.
    pub system: &'static str,
    /// The commit that the lab was built from: 12 digits, with `-dirty` when its sources differ
    /// from it, which cannot be published.
    pub commit: &'static str,
    /// The list of games: see [`games`].
    pub games: &'static str,
    /// The ends of the names of files that can be games, in lower case, without the dot.
    pub kinds: &'static [&'static str],
    /// What identifies the game in a file, as the list has it. The file is only read, and not more
    /// of it than this needs: `start` is what has to find damage.
    ///
    /// # Errors
    /// Why there is no game in it.
    pub identify: fn(&Path) -> Result<String, String>,
    /// Starts the game in a file, and checks all of the file before that.
    ///
    /// # Errors
    /// Whether that is because of the file or the game.
    pub start: fn(&Path) -> Result<Box<dyn Machine>, NotStarted>,
}

/// How long a run's process can take, for each second of the console's.
const LIMIT: u64 = 8;
/// The longest a sweep runs one game, in the console's seconds.
const LONGEST: u64 = 3600;

impl Lab {
    fn usage(&self) -> String {
        format!(
            "usage:
  {0}-lab sweep GAME|FOLDER... [--jobs N] [--seconds N] [--again OUTCOME] [--require-audio] [--out DIR]
      run the games that are in games.tsv, each in its own process; without
      --again, those this build has not run. With --require-audio, fails if
      any running release produced silent audio (peak=0)
  {0}-lab summary [--out DIR]
      what the runs found, failures grouped by cause
  {0}-lab vouch FILE --by agent|person [--out DIR]
      notes what was seen of this build's runs. FILE is JSON:
      {{\"in-game\": [RUN...], \"playable\": {{RUN: MOVIE}}}}. RUN is a run's
      folder, and MOVIE is as in forge's data::Movie. In game needs a proof
      that the directions work, and somebody who saw in control.jpg that they
      were measured in the game. Playable needs a movie whose ending was seen
  {0}-lab play GAME --app PATH [--state SLOT] [--control SOCKET] [--out DIR]
      play GAME in the emulator's app (PATH, of the same build), which keeps
      what the session did as its run: how long it ran, whether it showed a
      picture, whether buttons were held, and whether it stopped. SLOT is a
      savestate to start from. With SOCKET, a program can control the game
      (forge-app's --control): its quit ends the session as closing the
      window does
  {0}-lab played RUN nothing|picture|responds|in-game|playable [--out DIR]
      how far the person says that a session got. What the app saw has to
      back it up, and only a session with this is packed
  {0}-lab pack FOLDER --database DIR [--out DIR]
      write what is published of this build's runs to a new folder: a batch for
      results/, its pictures for a release, and titles.json; look at them first
  {0}-lab identify GAME|FOLDER...
      what identifies each game, as games.tsv has it, and its file's name
  {0}-lab list GAME|FOLDER... [--jobs N]
      the games that the lab runs, a line for each file with a tab between
      the title's id, the release, the title's name and the file's path;
      how many files were left out, and why, goes to standard error
  {0}-lab notes [--all] [--out DIR]
      what the core noted of the runs (notes.json, beside each record, which
      is never published): what identifies the game, the run, its outcome,
      what the core found, and the game's name; without --all, only the runs
      that the core asked to look at
  {0}-lab steady GAME|FOLDER... [--seconds N] [--jobs N]
      whether each game does the same twice from power on, and from a state
      saved halfway that is loaded into a console just turned on, comparing
      the state every second (20 s unless given); fails if one does not

OUTCOME: running relaunched exited fatal boot-error crashed hung
DIR is local/lab unless given. Games are only read, and their files are not
named in it. Only what pack writes is to be shared.",
            self.emulator
        )
    }

    /// A game's record, if the lab runs it, and what identifies the game. Every way to run one
    /// comes through here.
    fn known(
        &self,
        path: &Path,
        list: &BTreeMap<&'static str, Game>,
    ) -> Result<(&'static str, Record), &'static str> {
        let id = (self.identify)(path).map_err(|_| "cannot be read")?;
        let (&id, game) = list.get_key_value(&*id).ok_or("not in games.tsv")?;
        if data::is_blocked(self.system, game.id) {
            return Err("not run by any lab (forge's data::BLOCKED)");
        }
        Ok((id, Record::new(self.commit, game)))
    }

    /// The games in `paths` that the lab runs, once for each release, by their folders under `out`.
    /// It says why the others are left out.
    fn runs(
        &self,
        paths: &[String],
        jobs: usize,
        out: &Path,
    ) -> Result<BTreeMap<PathBuf, (PathBuf, Record)>, String> {
        let paths = self.find(paths)?;
        println!("{} files to look at", paths.len());
        let list = games::all(self.games);
        let mut found = side_by_side(paths, jobs, |path| {
            (path.clone(), self.known(path, &list).map(|(_, record)| record))
        });
        found.sort_by(|(a, _), (b, _)| a.cmp(b));
        let (mut work, mut left_out) = (BTreeMap::new(), BTreeMap::<&str, usize>::new());
        for (path, record) in found {
            match record {
                Err(why) => *left_out.entry(why).or_default() += 1,
                Ok(record) => {
                    if let Entry::Vacant(entry) = work.entry(record.folder(out)) {
                        entry.insert((path, record));
                    } else {
                        *left_out.entry("the same release again").or_default() += 1;
                    }
                }
            }
        }
        for (why, files) in left_out {
            println!("left out: {files:5}  {why}");
        }
        Ok(work)
    }

    fn find(&self, paths: &[String]) -> Result<Vec<PathBuf>, String> {
        let mut found = Vec::new();
        for path in paths {
            games::find(Path::new(path), self.kinds, &mut found)?;
        }
        found.sort();
        found.dedup();
        if found.is_empty() {
            return Err("no games; name some, or folders of them".into());
        }
        Ok(found)
    }

    fn sweep(&self, args: &Args) -> Result<(), String> {
        let jobs = args.jobs()?;
        let seconds = args.number("seconds", 60, LONGEST)?;
        let again = args.options.get("again").map(|name| {
            let outcome = Outcome::ALL.into_iter().find(|o| o.name() == name);
            outcome.ok_or_else(|| format!("{name} is no outcome; see help"))
        });
        let again = again.transpose()?;
        let require_audio = args.flags.contains("require-audio");
        let out = args.out();
        let mut work = self.runs(&args.plain, jobs, &out)?;
        let targeted: Vec<PathBuf> = work.keys().cloned().collect();
        let releases = work.len();
        work.retain(|folder, (_, record)| {
            let before = Record::read(folder).ok();
            match again {
                Some(outcome) => before.is_some_and(|r| r.outcome == outcome),
                None => before.is_none_or(|r| r.commit != record.commit),
            }
        });
        let program = std::env::current_exe().map_err(|e| e.to_string())?;
        let (total, done) = (work.len(), AtomicUsize::new(0));
        let unreadable = AtomicUsize::new(0);
        println!("{total} of {releases} releases to run, {jobs} at a time, {seconds} s each");
        queue::each(work.into_iter().collect(), jobs, |(folder, (path, record))| {
            let result = sweep_game(&program, &path, &record, &folder, seconds);
            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
            match result {
                Ok(None) => {
                    unreadable.fetch_add(1, Ordering::Relaxed);
                    println!("[{n}/{total}] {}: left out, as its file cannot be read", record.name);
                }
                Ok(Some(r)) if r.outcome == Outcome::Running && r.first_picture.is_some() => {
                    if r.audio_peak == Some(0) {
                        let (name, release) = (&r.name, &r.release);
                        println!(
                            "[{n}/{total}] {name} ({release}): warning: silent audio (peak=0)"
                        );
                    }
                }
                Ok(Some(r)) => {
                    let (name, release) = (&r.name, &r.release);
                    let audio_note = if r.outcome == Outcome::Running && r.audio_peak == Some(0) {
                        " [silent audio]"
                    } else {
                        ""
                    };
                    println!(
                        "[{n}/{total}] {name} ({release}): {} {}{audio_note}",
                        r.outcome.name(),
                        r.why
                    );
                }
                Err(why) => eprintln!("[{n}/{total}] {}: {why}", folder.display()),
            }
        });
        let unreadable = unreadable.into_inner();
        if unreadable > 0 {
            println!("left out: {unreadable:5}  cannot be read when they were to be run");
        }
        summary(&out);
        if require_audio {
            check_required_audio(&targeted)?;
        }
        Ok(())
    }

    /// What `sweep` runs in a process of its own, with the run's folder as `--out`. Without a record
    /// at its end, the game's file could not be read.
    fn sweep_one(&self, args: &Args) -> Result<(), String> {
        let (folder, game) = (args.out(), args.one()?);
        let seconds = args.number("seconds", 60, LONGEST)?;
        self.run_one(game, seconds, &folder)
    }

    fn run_one(&self, game: &Path, seconds: u64, folder: &Path) -> Result<(), String> {
        // It can have changed, or be on a drive that is not there any more, since it was found
        let Ok((id, mut record)) = self.known(game, &games::all(self.games)) else {
            return Record::remove(folder);
        };
        let started = match (self.start)(game) {
            Ok(machine) => Ok(machine),
            Err(NotStarted::Game(why)) => Err(why),
            Err(NotStarted::File) => return Record::remove(folder),
        };
        play::play(started, id, seconds, folder, &mut record)?;
        record.write(folder)
    }

    /// Checks the games that a sweep would run with [`steady`], side by side, and fails if one is
    /// not the same each time.
    fn steady(&self, args: &Args) -> Result<(), String> {
        let seconds = args.number("seconds", 20, LONGEST)?;
        if seconds < 2 {
            return Err("--seconds is a number from 2 to 3600".into());
        }
        let jobs = args.jobs()?;
        // Nothing is written there: it only says which releases are the same
        let work = self.runs(&args.plain, jobs, Path::new(""))?;
        println!("{} releases to check, {jobs} at a time, {seconds} s each", work.len());
        let mut found = side_by_side(work.into_values().collect(), jobs, |(path, record)| {
            let start = || match (self.start)(path) {
                Ok(machine) => Ok(machine),
                Err(NotStarted::File) => Err("its file cannot be read".to_owned()),
                Err(NotStarted::Game(why)) => Err(why),
            };
            (record.name.clone(), record.release.clone(), steady(&start, seconds))
        });
        found.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let total = found.len();
        let mut not_steady = 0;
        for (name, release, found) in found {
            not_steady += usize::from(!found.as_ref().is_ok_and(Steady::is_steady));
            match found {
                Ok(found) => println!("{name} ({release}): {found}"),
                Err(why) => println!("{name} ({release}): not checked, as {why}"),
            }
        }
        match not_steady {
            0 => Ok(()),
            _ => Err(format!("{not_steady} of {total} releases were not the same each time")),
        }
    }

    fn identify(&self, args: &Args) -> Result<(), String> {
        let paths = self.find(&args.plain)?;
        let mut found =
            side_by_side(paths, args.jobs()?, |path| (path.clone(), (self.identify)(path)));
        found.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (path, id) in found {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            match id {
                Ok(id) => println!("{id}\t{name}"),
                Err(why) => eprintln!("{name}: {why}"),
            }
        }
        Ok(())
    }

    /// The person's games that the lab runs, for a person to choose from: what they are and where.
    fn list(&self, args: &Args) -> Result<(), String> {
        let paths = self.find(&args.plain)?;
        let list = games::all(self.games);
        let mut found = side_by_side(paths, args.jobs()?, |path| {
            (path.clone(), self.known(path, &list).map(|(_, record)| record))
        });
        found.sort_by(|(a, _), (b, _)| a.cmp(b));
        let mut left_out = BTreeMap::<&str, usize>::new();
        for (path, record) in found {
            match record {
                Ok(r) => println!("{}\t{}\t{}\t{}", r.id, r.release, r.name, path.display()),
                Err(why) => *left_out.entry(why).or_default() += 1,
            }
        }
        for (why, files) in left_out {
            eprintln!("left out: {files:5}  {why}");
        }
        Ok(())
    }

    /// Notes what somebody saw. Nothing is written when anything is wrong.
    fn vouch(&self, args: &Args) -> Result<(), String> {
        let path = args.one()?;
        let by = match args.options.get("by").map(String::as_str) {
            Some("agent") => Who::Agent,
            Some("person") => Who::Person,
            _ => return Err("--by agent or --by person is needed".into()),
        };
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let seen: Seen = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let mut records: BTreeMap<String, (PathBuf, Record)> = record::all(&args.out())
            .into_iter()
            .filter(|(_, record)| record.commit == self.commit)
            .map(|(folder, record)| (format!("{}-{}", record.id, record.release), (folder, record)))
            .collect();
        let names: BTreeSet<&String> = seen.in_game.iter().chain(seen.playable.keys()).collect();
        for &name in &names {
            let (_, record) =
                records.get_mut(name).ok_or_else(|| format!("{name}: no such run"))?;
            record.movie = seen.playable.get(name).cloned();
            if record.movie.is_none() && !record.control.is_some_and(|c| c.proven()) {
                return Err(format!("{name}: nothing proves that its controls work"));
            }
            if record.movie.is_none() && !record.directions {
                return Err(format!("{name}: no direction did anything, as in a demo"));
            }
            record.vouched = Some(by);
        }
        for name in names {
            let (folder, record) = &records[name];
            record.write(folder)?;
        }
        println!("in game: {}, playable: {}", seen.in_game.len(), seen.playable.len());
        Ok(())
    }

    fn pack(&self, args: &Args) -> Result<(), String> {
        let to = args.one()?;
        let database = args.options.get("database").ok_or("--database is needed")?;
        let database = data::load(Path::new(database)).map_err(|wrong| wrong.join("\n"))?;
        if (&*database.emulator.id, &*database.emulator.system) != (self.emulator, self.system) {
            return Err("the database is of another emulator or console".into());
        }
        let mut titles = database.titles;
        let list: BTreeMap<_, _> =
            games::all(self.games).into_values().map(|g| ((g.id, g.release), g)).collect();
        let (mut found, mut other) = (Vec::new(), 0);
        for (folder, record) in record::all(&args.out()) {
            let game = list.get(&(&*record.id, &*record.release));
            let Some(game) = game
                .filter(|g| record.commit == self.commit && !data::is_blocked(self.system, g.id))
            else {
                other += 1;
                continue;
            };
            if record.person && record.reached.is_none() {
                println!("left out: {}, as nobody said how far it got (played)", folder.display());
                continue;
            }
            let title = titles.entry(record.id.clone()).or_insert_with(|| game.title());
            let pictures = if title.pictures { play::scenes(&folder) } else { Vec::new() };
            let pictures = pictures[data::chosen(pictures.len())].to_vec();
            found.push(Found { run: record.run(), pictures });
        }
        // A title that the database would refuse stops the pack, before anything is written: its
        // line in the emulator's list of games is changed first.
        let refused: Vec<String> = titles
            .values()
            .filter_map(|t| t.validate().err().map(|why| format!("{}: {why} ({:?})", t.id, t.name)))
            .collect();
        if !refused.is_empty() {
            return Err(format!(
                "the database would refuse these titles; change their lines in the list of games:\n{}",
                refused.join("\n")
            ));
        }
        let repository = format!("emuforge/{}-compatibility", self.emulator);
        // Nothing is drawn by a graphics processor.
        let host = batch::host("not used");
        let batch = batch::write(to, self.emulator, &repository, self.commit, host, found)?;
        let lines: Result<Vec<_>, _> = titles.values().map(serde_json::to_string).collect();
        let text = format!("[\n{}\n]\n", lines.map_err(|e| e.to_string())?.join(",\n"));
        let path = to.join("titles.json");
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        println!(
            "{}: {} runs, {:.1} MB of pictures, {} titles; {other} records of other builds left out",
            to.join(&batch.id).display(),
            batch.runs.len(),
            batch.media.map_or(0.0, |m| m.bytes as f64 / 1e6),
            titles.len()
        );
        Ok(())
    }
}

/// What somebody saw of some runs.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct Seen {
    in_game: BTreeSet<String>,
    playable: BTreeMap<String, Movie>,
}

/// Runs the lab with the program's arguments. It is all that an emulator's lab does.
pub fn main(lab: &Lab) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        eprintln!("{}", lab.usage());
        return ExitCode::from(2);
    };
    let read = |known: &[&str]| Args::read(rest, known);
    let result = match command.as_str() {
        "sweep" => Args::read_with(rest, &["jobs", "seconds", "again", "out"], &["require-audio"])
            .and_then(|a| lab.sweep(&a)),
        "sweep-one" => read(&["seconds", "out"]).and_then(|a| lab.sweep_one(&a)),
        "summary" => read(&["out"]).map(|a| summary(&a.out())),
        "vouch" => read(&["by", "out"]).and_then(|a| lab.vouch(&a)),
        "pack" => read(&["database", "out"]).and_then(|a| lab.pack(&a)),
        "play" => read(&["app", "state", "control", "out"]).and_then(|a| lab.play(&a)),
        "played" => read(&["out"]).and_then(|a| lab.played(&a)),
        "identify" => read(&["jobs"]).and_then(|a| lab.identify(&a)),
        "list" => read(&["jobs"]).and_then(|a| lab.list(&a)),
        "notes" => Args::read_with(rest, &["out"], &["all"]).and_then(|a| {
            if !a.plain.is_empty() {
                return Err("notes takes no games, only --all and --out DIR".into());
            }
            notes::list(&a.out(), a.flags.contains("all"));
            Ok(())
        }),
        "steady" => read(&["seconds", "jobs"]).and_then(|a| lab.steady(&a)),
        "help" | "--help" | "-h" => {
            println!("{}", lab.usage());
            Ok(())
        }
        other => Err(format!("unknown command {other}; see {}-lab help", lab.emulator)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{}-lab: {why}", lab.emulator);
            ExitCode::FAILURE
        }
    }
}

/// The command line after the command's name.
#[derive(Debug)]
struct Args {
    plain: Vec<String>,
    options: BTreeMap<String, String>,
    flags: BTreeSet<String>,
}

impl Args {
    /// Reads `args`, whose options are among `known` and take a value each.
    fn read(args: &[String], known: &[&str]) -> Result<Self, String> {
        Self::read_with(args, known, &[])
    }

    /// The same, with options in `flags` that take no value.
    fn read_with(args: &[String], known: &[&str], flags: &[&str]) -> Result<Self, String> {
        let (mut plain, mut options, mut set) = (Vec::new(), BTreeMap::new(), BTreeSet::new());
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.strip_prefix("--") {
                None => plain.push(arg.clone()),
                Some(name) if known.contains(&name) => {
                    let value = args.next().ok_or_else(|| format!("--{name} needs a value"))?;
                    options.insert(name.to_owned(), value.clone());
                }
                Some(name) if flags.contains(&name) => {
                    set.insert(name.to_owned());
                }
                Some(name) => return Err(format!("unknown option --{name}")),
            }
        }
        Ok(Self { plain, options, flags: set })
    }

    fn number(&self, name: &str, default: u64, most: u64) -> Result<u64, String> {
        let Some(text) = self.options.get(name) else { return Ok(default) };
        let number = text.parse().ok().filter(|n| (1..=most).contains(n));
        number.ok_or_else(|| format!("--{name} is a number from 1 to {most}"))
    }

    fn jobs(&self) -> Result<usize, String> {
        Ok(usize::try_from(self.number("jobs", 4, 256)?).unwrap_or(1))
    }

    fn out(&self) -> PathBuf {
        self.options.get("out").map_or_else(|| PathBuf::from("local/lab"), PathBuf::from)
    }

    fn one(&self) -> Result<&Path, String> {
        match &self.plain[..] {
            [one] => Ok(Path::new(one)),
            _ => Err("one path is needed".into()),
        }
    }
}

/// What `work` gives for each item, in no order.
fn side_by_side<I: Send, T: Send>(
    items: Vec<I>,
    jobs: usize,
    work: impl Fn(&I) -> T + Sync,
) -> Vec<T> {
    let done = Mutex::new(Vec::new());
    queue::each(items, jobs, |item| {
        let result = work(&item);
        done.lock().unwrap_or_else(PoisonError::into_inner).push(result);
    });
    done.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Runs one game in its own process and gives its record, which is the process's own unless that
/// failed. There is none when the game's file could not be read. Only the files of an earlier run are
/// replaced.
fn sweep_game(
    program: &Path,
    game: &Path,
    record: &Record,
    folder: &Path,
    seconds: u64,
) -> Result<Option<Record>, String> {
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    for old in play::scenes(folder) {
        std::fs::remove_file(old).map_err(|e| e.to_string())?;
    }
    if play::measured(folder).is_file() {
        std::fs::remove_file(play::measured(folder)).map_err(|e| e.to_string())?;
    }
    notes::remove(folder)?;
    record.write(folder)?;
    let mut command = Command::new(program);
    command
        .arg("sweep-one")
        .arg(game)
        .args(["--seconds", &seconds.to_string(), "--out"])
        .arg(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let limit = Duration::from_secs(60 + LIMIT * seconds);
    let ended = queue::supervise(&mut command, limit).map_err(|e| e.to_string())?;
    if ended == Ended::Done && !Record::is_in(folder) {
        return Ok(None);
    }
    let mut record = Record::read(folder)?;
    record.outcome = match ended {
        Ended::Done => return Ok(Some(record)),
        Ended::Crashed => Outcome::Crashed,
        Ended::TimedOut => Outcome::Hung,
    };
    record.write(folder)?;
    Ok(Some(record))
}

fn summary(out: &Path) {
    let records = record::all(out);
    for stage in Stage::ALL {
        let runs = records.iter().filter(|(_, r)| r.run().stage == stage).count();
        println!("{runs:5}  {}", stage.name());
    }
    let pictures = records.iter().filter(|(_, r)| r.first_picture.is_some()).count();
    let mut causes: BTreeMap<(&str, String), Vec<&str>> = BTreeMap::new();
    for (_, r) in &records {
        let why = match (r.outcome, r.first_picture) {
            (Outcome::Running, Some(_)) => continue,
            (Outcome::Running, None) => "without a picture".to_owned(),
            _ => signature(&r.why),
        };
        causes.entry((r.outcome.name(), why)).or_default().push(&r.name);
    }
    println!("{} releases in {}, {pictures} with a picture", records.len(), out.display());
    let mut causes: Vec<_> = causes.into_iter().collect();
    causes.sort_by_key(|(_, names)| std::cmp::Reverse(names.len()));
    for ((outcome, why), names) in causes {
        let some = names.iter().take(3).copied().collect::<Vec<_>>().join(", ");
        println!("{:5}  {outcome} {why} ({some})", names.len());
    }
    let (audible, silent_names) = audio_summary(&records);
    if audible > 0 || !silent_names.is_empty() {
        if silent_names.is_empty() {
            println!("audio: {audible} audible, 0 silent");
        } else {
            let some = silent_names.iter().take(5).copied().collect::<Vec<_>>().join(", ");
            println!("audio: {audible} audible, {} silent ({some})", silent_names.len());
        }
    }
}

/// Counts audible and silent running releases among records that measured audio.
fn audio_summary(records: &[(PathBuf, Record)]) -> (usize, Vec<&str>) {
    let mut audible = 0usize;
    let mut silent = Vec::new();
    for (_, r) in records {
        if r.outcome != Outcome::Running {
            continue;
        }
        match r.audio_peak {
            Some(0) => silent.push(r.name.as_str()),
            Some(_) => audible += 1,
            None => {}
        }
    }
    (audible, silent)
}

/// Fails if any targeted running release recorded total silence (`audio_peak == Some(0)`).
fn check_required_audio(folders: &[PathBuf]) -> Result<(), String> {
    let mut silent = Vec::new();
    for folder in folders {
        if let Ok(r) = Record::read(folder)
            && r.outcome == Outcome::Running
            && r.audio_peak == Some(0)
        {
            silent.push(format!("{} ({})", r.name, r.release));
        }
    }
    if silent.is_empty() {
        Ok(())
    } else {
        let some = silent.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        Err(format!("{} running release(s) produced silent audio (peak=0): {some}", silent.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_lab::picture::Control;

    pub(crate) const LIST_ID: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709";

    pub(crate) const LAB: Lab = Lab {
        emulator: "testemu",
        system: "test",
        commit: "0123456789ab",
        games: "da39a3ee5e6b4b0d3255bfef95601890afd80709\ta\tworld-da39a3ee\tA\t\t\t\n",
        kinds: &["rom"],
        identify: |path| {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            Ok(name.into_owned())
        },
        start: |_| Err(NotStarted::Game("it has nothing to start".into())),
    };

    #[test]
    fn a_file_that_cannot_be_read_has_no_result_and_a_game_that_cannot_start_has() {
        let folder = std::env::temp_dir().join(format!("forge-sweep-file-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let game = Path::new("da39a3ee5e6b4b0d3255bfef95601890afd80709.rom");
        let list = games::all(LAB.games);
        // As the sweep does before the game's process starts
        let before = || LAB.known(game, &list).unwrap().1.write(&folder).unwrap();

        before();
        LAB.run_one(game, 1, &folder).unwrap();
        let record = Record::read(&folder).unwrap();
        assert_eq!(record.outcome, Outcome::BootError);
        assert_eq!(record.why, "it has nothing to start");

        let damaged = Lab { start: |_| Err(NotStarted::File), ..LAB };
        before();
        damaged.run_one(game, 1, &folder).unwrap();
        assert!(!Record::is_in(&folder));

        let gone = Lab { identify: |_| Err("it is gone".into()), ..LAB };
        before();
        gone.run_one(game, 1, &folder).unwrap();
        assert!(!Record::is_in(&folder));
        // And when there is none already
        gone.run_one(game, 1, &folder).unwrap();
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn what_was_seen_needs_its_evidence_and_is_written_only_when_all_of_it_is_right() {
        let out = std::env::temp_dir().join(format!("forge-sweep-vouch-{}", std::process::id()));
        let game = games::all(LAB.games).into_values().next().unwrap();
        // The controls of the first two were proven, and only the first one's directions
        for (n, id) in ["a", "b", "c"].into_iter().enumerate() {
            let mut record = Record::new(LAB.commit, &game);
            (record.id, record.outcome) = (id.into(), Outcome::Running);
            record.first_picture = Some(1.0);
            record.control =
                (n < 2).then_some(Control { noise: 0.0, left_right: 20.0, idle_input: 20.0 });
            record.directions = n == 0;
            let folder = record.folder(&out);
            std::fs::create_dir_all(&folder).unwrap();
            record.write(&folder).unwrap();
        }
        let vouch = |lab: &Lab, text: &str| {
            let file = out.join("seen.json");
            std::fs::write(&file, text).unwrap();
            let (file, out) = (file.display().to_string(), out.display().to_string());
            let list = [&file, "--by", "agent", "--out", &out].map(str::to_owned);
            lab.vouch(&Args::read(&list, &["by", "out"])?)
        };
        let stages = || -> Vec<Stage> {
            record::all(&out).iter().map(|(_, record)| record.run().stage).collect()
        };
        let before = [Stage::Responds, Stage::Responds, Stage::Picture];
        assert_eq!(stages(), before);
        let [a, b, c] = ["a", "b", "c"].map(|id| format!("{id}-{}", game.release));
        assert!(vouch(&LAB, &format!(r#"{{"in-game": ["{a}", "{b}"]}}"#)).is_err());
        assert!(vouch(&LAB, &format!(r#"{{"in-game": ["{a}", "{c}"]}}"#)).is_err());
        assert!(vouch(&LAB, r#"{"in-game": ["nothing"]}"#).is_err());
        let other = Lab { commit: "ba9876543210", ..LAB };
        assert!(vouch(&other, &format!(r#"{{"in-game": ["{a}"]}}"#)).is_err(), "another build");
        assert_eq!(stages(), before, "nothing was written");
        let movie = format!(
            r#"{{"sha256": "{}", "frames": 9, "authors": ["Somebody"], "license": "cc-by-4.0",
                "source": "https://example.org/1"}}"#,
            "a".repeat(64)
        );
        vouch(&LAB, &format!(r#"{{"in-game": ["{a}"], "playable": {{"{c}": {movie}}}}}"#)).unwrap();
        assert_eq!(stages(), [Stage::InGame, Stage::Responds, Stage::Playable]);
        let _ = std::fs::remove_dir_all(out);
    }

    /// Counts its frames, and its frames with a button held, in its state, and is unsteady after
    /// it loaded a state when `UNSTEADY` is set.
    struct Counts(u32, u32, bool);

    static UNSTEADY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    impl Machine for Counts {
        fn rate(&self) -> f64 {
            60.0
        }
        fn run_frame(&mut self, held: Buttons) -> Result<(), String> {
            self.0 += 1;
            self.1 += u32::from(held != Buttons::default() || self.2);
            Ok(())
        }
        fn picture(&self) -> Picture {
            Picture::default()
        }
        fn save_state(&mut self) -> Vec<u8> {
            [self.0, self.1].map(u32::to_le_bytes).concat()
        }
        fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
            let word = |n: usize| state.get(n * 4..n * 4 + 4).and_then(|b| b.try_into().ok());
            let (Some(frames), Some(held)) = (word(0), word(1)) else { return Err("short".into()) };
            *self = Self(
                u32::from_le_bytes(frames),
                u32::from_le_bytes(held),
                UNSTEADY.load(Ordering::Relaxed),
            );
            Ok(())
        }
    }

    #[test]
    fn steady_checks_the_games_in_the_list_and_fails_when_one_is_not_the_same_each_time() {
        let folder =
            std::env::temp_dir().join(format!("forge-sweep-steady-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{LIST_ID}.rom")), []).unwrap();
        std::fs::write(folder.join("other.rom"), []).unwrap();
        let lab = Lab { start: |_| Ok(Box::new(Counts(0, 0, false))), ..LAB };
        let list = [folder.display().to_string(), "--seconds".into(), "4".into()];
        let args = Args::read(&list, &["seconds", "jobs"]).unwrap();
        lab.steady(&args).unwrap();
        UNSTEADY.store(true, Ordering::Relaxed);
        assert_eq!(lab.steady(&args).unwrap_err(), "1 of 1 releases were not the same each time");
        UNSTEADY.store(false, Ordering::Relaxed);
        assert!(LAB.steady(&args).is_err(), "it does not start");
        let short = Args::read(&[list[0].clone(), "--seconds".into(), "1".into()], &["seconds"]);
        assert!(lab.steady(&short.unwrap()).is_err());
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_title_that_the_database_would_refuse_stops_the_pack_before_anything_is_written() {
        let base = std::env::temp_dir().join(format!("forge-sweep-pack-{}", std::process::id()));
        let (database, out) = (base.join("database"), base.join("out"));
        std::fs::create_dir_all(database.join("results")).unwrap();
        let emulator = r#"{"schema": 1, "id": "testemu", "system": "test", "system_name": "Test",
            "about": "A test.", "source": "emuforge/testemu", "docs": "/testemu/",
            "media": "/testemu-compatibility/"}"#;
        std::fs::write(database.join("emulator.json"), emulator).unwrap();
        std::fs::write(database.join("titles.json"), "[]\n").unwrap();
        let pack = |name: &str, to: &str| {
            let games = format!("{LIST_ID}\ta\tworld-da39a3ee\t{name}\t\t\t\n");
            let lab = Lab { games: Box::leak(games.into_boxed_str()), ..LAB };
            let game = games::all(lab.games).into_values().next().unwrap();
            let mut record = Record::new(lab.commit, &game);
            (record.outcome, record.first_picture) = (Outcome::Running, Some(1.0));
            let folder = record.folder(&out);
            std::fs::create_dir_all(&folder).unwrap();
            record.write(&folder).unwrap();
            let to = base.join(to);
            let list = [
                &*to.display().to_string(),
                "--database",
                &database.display().to_string(),
                "--out",
                &out.display().to_string(),
            ]
            .map(str::to_owned);
            (lab.pack(&Args::read(&list, &["database", "out"]).unwrap()), to)
        };
        let (packed, to) = pack(&"A".repeat(121), "long");
        assert!(packed.unwrap_err().contains("would refuse"));
        assert!(!to.join("titles.json").exists(), "nothing was written");
        let (packed, to) = pack(&"A".repeat(120), "fits");
        packed.unwrap();
        assert!(to.join("titles.json").exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn only_a_game_in_the_list_is_run() {
        let list = games::all(LAB.games);
        let known = LAB.known(Path::new("da39a3ee5e6b4b0d3255bfef95601890afd80709.rom"), &list);
        let (id, record) = known.unwrap();
        assert_eq!((id, &*record.release), (LIST_ID, "world-da39a3ee"));
        assert_eq!(LAB.known(Path::new("other.rom"), &list).unwrap_err(), "not in games.tsv");
    }

    #[test]
    fn an_unknown_option_or_a_number_out_of_range_is_refused() {
        let args = |list: &[&str]| {
            Args::read(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(), &["jobs"])
        };
        assert!(args(&["--job", "1"]).is_err() && args(&["--jobs"]).is_err());
        assert_eq!(args(&["x", "--jobs", "3"]).unwrap().jobs(), Ok(3));
        assert!(args(&["--jobs", "0"]).unwrap().jobs().is_err());
        let flags = |list: &[&str]| {
            let list: Vec<String> = list.iter().map(|s| (*s).to_owned()).collect();
            Args::read_with(&list, &["out"], &["all"])
        };
        assert!(flags(&["--all", "--out", "x"]).unwrap().flags.contains("all"));
        assert!(flags(&["--every"]).is_err() && args(&["--all"]).is_err());
    }

    #[test]
    fn require_audio_flags_silent_running_releases_and_ignores_audible_or_unmeasured() {
        let out = std::env::temp_dir().join(format!("forge-sweep-audio-{}", std::process::id()));
        let game = games::all(LAB.games).into_values().next().unwrap();
        let make = |id: &str, outcome: Outcome, peak: Option<u16>| {
            let mut r = Record::new(LAB.commit, &game);
            r.id = id.into();
            r.name = id.to_uppercase();
            r.outcome = outcome;
            r.first_picture = Some(1.0);
            r.audio_peak = peak;
            let folder = r.folder(&out);
            std::fs::create_dir_all(&folder).unwrap();
            r.write(&folder).unwrap();
            folder
        };
        let f_audible = make("aud", Outcome::Running, Some(9000));
        let f_unmeasured = make("unm", Outcome::Running, None);
        let f_silent = make("sil", Outcome::Running, Some(0));
        let f_boot_err = make("err", Outcome::BootError, Some(0));

        assert!(check_required_audio(&[f_audible.clone(), f_unmeasured.clone()]).is_ok());
        assert!(check_required_audio(&[f_boot_err]).is_ok());
        let err = check_required_audio(&[f_audible, f_silent]).unwrap_err();
        assert!(err.contains("silent audio") && err.contains("SIL"), "{err}");

        let records = record::all(&out);
        let (audible, silent) = audio_summary(&records);
        assert_eq!((audible, silent), (1, vec!["SIL"]));
        let _ = std::fs::remove_dir_all(out);
    }
}
