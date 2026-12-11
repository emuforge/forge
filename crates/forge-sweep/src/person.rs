//! **A person's session:** `play` starts a game in the emulator's app, which writes what the
//! session did when it ends (its `--play-record`), and keeps that as the release's run. `played`
//! notes how far the person says it got, which is all that is still needed for it to be packed.
//! What they say is checked against what the app saw: a picture needs one of more than one colour,
//! and anything more needs a button that they held.
//!
//! A game is played only when the list has it, as for a sweep. The app's record names no file,
//! and has no picture.

use std::path::{Path, PathBuf};
use std::process::Command;

use forge_lab::report::{Outcome, Stage};
use serde::Deserialize;

use crate::record::Record;
use crate::{Args, Lab, games};

/// The app's file of the session, in the run's folder. It is not published.
const APP_RECORD: &str = "played.json";

/// What the app wrote (`forge-app`'s `--play-record`).
#[derive(Debug, Deserialize)]
struct AppRecord {
    version: String,
    seconds: f64,
    first_picture: Option<f64>,
    held: u64,
    stopped: Option<String>,
}

impl Lab {
    /// Plays a game in the app, and keeps its run. Another session of the same release on this
    /// build replaces it.
    pub(crate) fn play(&self, args: &Args) -> Result<(), String> {
        let game = args.one()?;
        let app = PathBuf::from(args.options.get("app").ok_or("--app is needed")?);
        let list = games::all(self.games);
        let (_, mut record) = self.known(game, &list).map_err(|why| {
            format!("{}: {why}; only games that the database has are played", game.display())
        })?;
        record.person = true;
        let folder = record.folder(&args.out());
        std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let file = folder.join(APP_RECORD);
        if file.exists() {
            std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        }
        println!(
            "{}-lab: playing {} ({}) on {}",
            self.emulator, record.name, record.release, self.commit
        );
        let mut command = Command::new(&app);
        command.arg(game).arg("--play-record").arg(&file);
        if let Some(state) = args.options.get("state") {
            command.args(["--state", state]);
        }
        if let Some(socket) = args.options.get("control") {
            command.arg(format!("--control={socket}"));
        }
        let status = command.status().map_err(|e| format!("{}: {e}", app.display()))?;
        self.keep(&mut record, &file, status.success())?;
        record.write(&folder)?;
        let run = folder.file_name().unwrap_or_default().to_string_lossy();
        let minutes = record.seconds / 60.0;
        let ended = match record.outcome {
            Outcome::Running => "it was still running when the app was closed".to_owned(),
            outcome if record.why.is_empty() => outcome.name().to_owned(),
            outcome => format!("{}: {}", outcome.name(), record.why),
        };
        let picture = if record.first_picture.is_some() { "a picture" } else { "no picture" };
        println!(
            "played {run}: {minutes:.1} minutes, {picture}, held something in {} frames; {ended}",
            record.held
        );
        println!(
            "next: say how far it got (played): nothing, picture, responds, in-game or playable"
        );
        Ok(())
    }

    /// Fills `record` from the app's file, or says that the app failed when there is none.
    fn keep(&self, record: &mut Record, file: &Path, success: bool) -> Result<(), String> {
        let Ok(text) = std::fs::read_to_string(file) else {
            record.outcome = Outcome::Crashed;
            record.why =
                if success { "the app wrote no record".into() } else { "the app failed".into() };
            return Ok(());
        };
        let app: AppRecord =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        // A build that was told its commit names it. It has to be the lab's own.
        if let Some(commit) = app.version.rsplit_once('(').map(|(_, c)| c.trim_end_matches(')'))
            && !self.commit.starts_with(commit)
        {
            return Err(format!(
                "the app is of {commit}, and the lab of {}: use the two of one build",
                self.commit
            ));
        }
        record.seconds = app.seconds.clamp(0.0, 86_400.0);
        record.first_picture = app.first_picture.map(|s| s.clamp(0.0, record.seconds));
        record.held = app.held;
        (record.outcome, record.why) = match app.stopped {
            Some(why) => (Outcome::Fatal, why),
            None => (Outcome::Running, String::new()),
        };
        Ok(())
    }

    /// Notes how far a person's session got, as they say.
    pub(crate) fn played(&self, args: &Args) -> Result<(), String> {
        let [run, stage] = &args.plain[..] else {
            return Err("played needs a run and a stage".into());
        };
        let stage = Stage::ALL.into_iter().find(|s| s.name() == stage).ok_or_else(|| {
            format!("{stage} is no stage: nothing, picture, responds, in-game or playable")
        })?;
        let folder = args.out().join(run);
        let mut record = Record::read(&folder).map_err(|_| format!("{run}: no such run"))?;
        if !record.person {
            return Err(format!("{run} is not a person's session"));
        }
        if record.commit != self.commit {
            return Err(format!(
                "{run} was played on {}, and this lab is {}",
                record.commit, self.commit
            ));
        }
        reached(&record, stage)?;
        record.reached = Some(stage);
        record.write(&folder)?;
        println!("{run}: {}, by a person, on {}", stage.name(), record.commit);
        Ok(())
    }
}

/// Whether what the app saw backs up what the person says.
fn reached(record: &Record, stage: Stage) -> Result<(), String> {
    if stage >= Stage::Picture && record.first_picture.is_none() {
        return Err("the app saw no picture of more than one colour".into());
    }
    if stage >= Stage::Responds && record.held == 0 {
        return Err("no button was held while it ran".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::LAB;

    fn args(list: &[&str]) -> Args {
        let list: Vec<String> = list.iter().map(|s| (*s).to_owned()).collect();
        Args::read(&list, &["app", "out", "state"]).unwrap()
    }

    /// Plays, as `play` does. A script that was just written cannot be started while another
    /// test's process that started at that moment still has it open (Linux's "Text file busy").
    fn play(lab: &Lab, list: &[&str]) -> Result<(), String> {
        for _ in 0..100 {
            match lab.play(&args(list)) {
                Err(why) if why.contains("Text file busy") => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => return result,
            }
        }
        Err("the app could not be started".into())
    }

    /// A folder with a game in the list, and an app that writes `record` as its session's.
    fn setup(name: &str, record: &str) -> (PathBuf, String, String) {
        let base =
            std::env::temp_dir().join(format!("forge-sweep-person-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let game = base.join(format!("{}.rom", crate::tests::LIST_ID));
        std::fs::write(&game, []).unwrap();
        #[cfg(not(windows))]
        let app = {
            let app = base.join("app.sh");
            let script = format!(
                "#!/bin/sh\n[ \"$2\" = --play-record ] && cat > \"$3\" <<'END'\n{record}\nEND\n"
            );
            std::fs::write(&app, script).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            app
        };
        #[cfg(windows)]
        let app = {
            let data = base.join("record.json");
            std::fs::write(&data, record).unwrap();
            let app = base.join("app.cmd");
            let script = "@echo off\r\nif \"%~2\"==\"--play-record\" copy /y \"%~dp0record.json\" \"%~3\" >nul\r\n";
            std::fs::write(&app, script).unwrap();
            app
        };
        let path = |p: &Path| p.display().to_string();
        (base.clone(), path(&game), path(&app))
    }

    #[test]
    fn a_session_is_kept_and_packed_only_after_the_person_says_how_far_it_got() {
        let record = r#"{"version": "testemu 1.0 (0123456)", "seconds": 600.0,
            "first_picture": 0.5, "held": 3000, "stopped": null}"#;
        let (base, game, app) = setup("play", record);
        let out = base.join("out").display().to_string();
        play(&LAB, &[&game, "--app", &app, "--out", &out]).unwrap();
        let run = format!("{}-world-da39a3ee", "a");
        let read = || Record::read(&Path::new(&out).join(&run)).unwrap();
        let kept = read();
        assert!(kept.person && kept.reached.is_none());
        assert_eq!(
            (kept.outcome, kept.held, kept.first_picture),
            (Outcome::Running, 3000, Some(0.5))
        );
        assert!(LAB.played(&args(&[&run, "finished", "--out", &out])).is_err());
        LAB.played(&args(&[&run, "in-game", "--out", &out])).unwrap();
        let published = read().run();
        assert_eq!(
            (published.stage, published.method),
            (Stage::InGame, forge_lab::report::Who::Person)
        );
        let other = Lab { commit: "ba9876543210", ..LAB };
        assert!(other.played(&args(&[&run, "playable", "--out", &out])).is_err(), "another build");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_session_that_nobody_said_how_far_it_got_is_not_packed() {
        let record = r#"{"version": "testemu 1.0", "seconds": 60.0, "first_picture": 0.5,
            "held": 30, "stopped": null}"#;
        let (base, game, app) = setup("pack", record);
        let (database, out) = (base.join("database"), base.join("out").display().to_string());
        std::fs::create_dir_all(database.join("results")).unwrap();
        let emulator = r#"{"schema": 1, "id": "testemu", "system": "test", "system_name": "Test",
            "about": "A test.", "source": "emuforge/testemu", "docs": "/testemu/",
            "media": "/testemu-compatibility/"}"#;
        std::fs::write(database.join("emulator.json"), emulator).unwrap();
        std::fs::write(database.join("titles.json"), "[]\n").unwrap();
        play(&LAB, &[&game, "--app", &app, "--out", &out]).unwrap();
        let pack = |to: &str| {
            let to = base.join(to);
            let list = [
                &*to.display().to_string(),
                "--database",
                &database.display().to_string(),
                "--out",
                &out,
            ]
            .map(str::to_owned);
            LAB.pack(&Args::read(&list, &["database", "out"]).unwrap())?;
            let batch = std::fs::read_dir(&to).unwrap().flatten().map(|e| e.path());
            let mut batch = batch.filter(|p| p.extension().is_some_and(|e| e == "json"));
            let batch = batch.find(|p| !p.ends_with("titles.json")).unwrap();
            let batch: forge_lab::data::Batch =
                serde_json::from_str(&std::fs::read_to_string(batch).unwrap()).unwrap();
            Ok::<_, String>(batch)
        };
        assert_eq!(pack("before").unwrap_err(), "this build has no runs to publish");
        LAB.played(&args(&["a-world-da39a3ee", "playable", "--out", &out])).unwrap();
        let batch = pack("after").unwrap();
        assert_eq!(batch.runs.len(), 1);
        assert!(batch.media.is_none(), "a session has no pictures");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn what_the_person_says_is_checked_against_what_the_app_saw() {
        let record = r#"{"version": "testemu 1.0", "seconds": 30.0, "first_picture": null,
            "held": 0, "stopped": "the CPU met an opcode that it does not know"}"#;
        let (base, game, app) = setup("checked", record);
        let out = base.join("out").display().to_string();
        play(&LAB, &[&game, "--app", &app, "--out", &out]).unwrap();
        let run = "a-world-da39a3ee";
        let kept = Record::read(&Path::new(&out).join(run)).unwrap();
        assert_eq!(kept.outcome, Outcome::Fatal);
        assert!(LAB.played(&args(&[run, "picture", "--out", &out])).is_err());
        LAB.played(&args(&[run, "nothing", "--out", &out])).unwrap();
        assert!(reached(&Record { first_picture: Some(1.0), ..kept }, Stage::Responds).is_err());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn the_app_of_another_build_or_a_game_not_in_the_list_is_refused() {
        let record = r#"{"version": "testemu 1.0 (fedcba9)", "seconds": 1.0,
            "first_picture": null, "held": 0, "stopped": null}"#;
        let (base, game, app) = setup("other", record);
        let out = base.join("out").display().to_string();
        let err = play(&LAB, &[&game, "--app", &app, "--out", &out]).unwrap_err();
        assert!(err.contains("two of one build"), "{err}");
        let stranger = base.join("other.rom");
        std::fs::write(&stranger, []).unwrap();
        let stranger = stranger.display().to_string();
        assert!(play(&LAB, &[&stranger, "--app", &app, "--out", &out]).is_err());
        let _ = std::fs::remove_dir_all(base);
    }
}
