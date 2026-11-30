//! Writing a batch: what a lab publishes of its runs.

use std::io::BufWriter;
use std::path::{Path, PathBuf};

use crate::data::{BATCH_SCHEMA, Batch, Host, Media, Run, SHOWN};
use crate::pack::Pack;
use crate::report::now;

/// A run to publish, and its pictures as JPEG files, no more than [`SHOWN`]. Its number of
/// pictures is set from them.
#[derive(Clone, Debug)]
pub struct Found {
    /// The run.
    pub run: Run,
    /// Its pictures, in the order they were taken.
    pub pictures: Vec<PathBuf>,
}

/// This host, with no more than says what kind of machine it is. `gpu` says what draws.
#[must_use]
pub fn host(gpu: &str) -> Host {
    let info = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let model = info.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split_once(':'));
    let cpu = model.map_or("unknown", |(_, name)| name.trim());
    let short = |text: &str| text.chars().take(80).collect();
    Host {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        cpu: short(cpu),
        gpu: short(gpu),
    }
}

/// Rounds seconds to tenths, as the rest is noise that makes every batch larger.
#[must_use]
pub fn tenths(seconds: f64) -> f64 {
    (seconds * 10.0).round() / 10.0
}

/// Writes a batch to a new folder: its JSON for `results/`, and a tar of its pictures for a
/// release of `repository` (`owner/name`), if it has any.
///
/// # Errors
/// The build cannot be made again by others, something in the batch is not valid, or a file
/// cannot be read or written.
pub fn write(
    to: &Path,
    emulator: &str,
    repository: &str,
    commit: &str,
    host: Host,
    found: Vec<Found>,
) -> Result<Batch, String> {
    if commit.ends_with("-dirty") {
        return Err("this build has local changes, and nobody could build it again to check its results: commit them, build and run the titles again".into());
    }
    if found.is_empty() {
        return Err("this build has no runs to publish".into());
    }
    if let Some(f) = found.iter().find(|f| f.pictures.len() > SHOWN) {
        return Err(format!("{}: more than {SHOWN} pictures", f.run.folder()));
    }
    // With the time, one commit can be packed more than once in a day
    let (date, time) = now();
    let id = format!("{date}-t{}-{commit}-{}-{}", time.replace(':', ""), host.os, host.arch);
    let name = format!("{id}.tar");
    let url = format!("https://github.com/{repository}/releases/download/{id}/{name}");
    let any = found.iter().any(|f| !f.pictures.is_empty());
    let mut batch = Batch {
        schema: BATCH_SCHEMA,
        id: id.clone(),
        date,
        time: Some(time),
        emulator: emulator.into(),
        commit: commit.into(),
        host,
        media: any.then(|| Media { url, sha256: "0".repeat(64), bytes: 0 }),
        runs: Vec::new(),
    };
    for f in &found {
        let pictures = u8::try_from(f.pictures.len()).map_err(|e| e.to_string())?;
        batch.runs.push(Run { pictures, ..f.run.clone() });
    }
    // Nothing is written of a batch that would be refused.
    batch.validate()?;
    let fail = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    std::fs::create_dir(to).map_err(|e| fail(to, e))?;
    if let Some(media) = &mut batch.media {
        let path = to.join(&name);
        let file = std::fs::File::create_new(&path).map_err(|e| fail(&path, e))?;
        let mut tar = Pack::new(BufWriter::new(file));
        for f in &found {
            for (n, picture) in f.pictures.iter().enumerate() {
                let bytes = std::fs::read(picture).map_err(|e| fail(picture, e))?;
                tar.add(&format!("{}/{n}.jpg", f.run.folder()), &bytes)
                    .map_err(|e| fail(&path, e))?;
            }
        }
        (media.sha256, media.bytes) = tar.finish().map_err(|e| fail(&path, e))?;
    }
    batch.validate()?;
    let path = to.join(format!("{id}.json"));
    std::fs::write(&path, lines(&batch)?).map_err(|e| fail(&path, e))?;
    Ok(batch)
}

/// Changes a published batch's file from version 1 to [`BATCH_SCHEMA`], with the time (`HH:MM:SS`,
/// UTC) when its release was published. Nothing else in it changes.
///
/// # Errors
/// It is not of version 1, or it or the time is not valid, or the file cannot be read or written.
pub fn upgrade(path: &Path, time: &str) -> Result<Batch, String> {
    let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(path).map_err(|e| fail(&e))?;
    let old: Batch = serde_json::from_str(&text).map_err(|e| fail(&e))?;
    old.validate().map_err(|e| fail(&e))?;
    if old.schema != 1 {
        return Err(fail(&"is not of version 1"));
    }
    let new = Batch { schema: BATCH_SCHEMA, time: Some(time.into()), ..old };
    new.validate().map_err(|e| fail(&e))?;
    std::fs::write(path, lines(&new)?).map_err(|e| fail(&e))?;
    Ok(new)
}

/// The batch as JSON, with a run on each line, so that git and a reader see what changed.
fn lines(batch: &Batch) -> Result<String, String> {
    let json = |e: serde_json::Error| e.to_string();
    let runs: Result<Vec<_>, _> = batch.runs.iter().map(serde_json::to_string).collect();
    let runs = runs.map_err(json)?.join(",\n");
    let head = Batch { runs: Vec::new(), ..batch.clone() };
    let head = serde_json::to_string(&head).map_err(json)?;
    // It is the last field, so nothing that a batch says can be taken for it.
    let head = head.strip_suffix("\"runs\":[]}").ok_or("the runs are not the last field")?;
    Ok(format!("{head}\"runs\":[\n{runs}\n]}}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{Outcome, Stage, Who};

    fn run(title: &str) -> Run {
        Run {
            title: title.into(),
            release: "usa-12345678".into(),
            backend: "interpreter".into(),
            method: Who::Unattended,
            stage: Stage::Picture,
            outcome: Outcome::Running,
            reason: String::new(),
            seconds: 60.0,
            first_picture: Some(0.5),
            scenes: 3,
            control: None,
            vouched: None,
            movie: None,
            pictures: 9,
        }
    }

    /// A folder that is not there yet, in one of the test's own.
    fn folder(test: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("forge-batch-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir.join("new"), dir)
    }

    fn written(to: &Path, commit: &str, found: Vec<Found>) -> Result<Batch, String> {
        write(to, "testemu", "emuforge/testemu-compatibility", commit, host("none"), found)
    }

    #[test]
    fn an_upgrade_gives_a_batch_its_time_and_changes_nothing_else() {
        let (to, dir) = folder("upgrade");
        let found = vec![
            Found { run: run("one"), pictures: Vec::new() },
            Found { run: run("two"), pictures: Vec::new() },
        ];
        let new = written(&to, "0123456789ab", found).unwrap();
        let path = to.join(format!("{}.json", new.id));
        let old = Batch { schema: 1, time: None, ..new };
        std::fs::write(&path, lines(&old).unwrap()).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        // A wrong time changes nothing
        assert!(upgrade(&path, "25:00:00").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        let upgraded = upgrade(&path, "05:38:10").unwrap();
        assert_eq!(upgraded.time.as_deref(), Some("05:38:10"));
        assert_eq!(Batch { schema: 1, time: None, ..upgraded.clone() }, old);
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(serde_json::from_str::<Batch>(&after).unwrap(), upgraded);
        // All that differs is in the first line, and not in the runs
        assert!(before.lines().skip(1).eq(after.lines().skip(1)));
        // And only once
        assert!(upgrade(&path, "06:00:00").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_batch_is_read_as_it_was_written_and_names_its_pictures() {
        let (to, dir) = folder("whole");
        let picture = dir.join("a.jpg");
        std::fs::write(&picture, b"a picture").unwrap();
        let found = vec![
            Found { run: run("with"), pictures: vec![picture.clone(), picture] },
            Found { run: run("without"), pictures: Vec::new() },
        ];
        let batch = written(&to, "0123456789ab", found).unwrap();
        // Its day, its time and its commit
        let rest = batch.id.strip_prefix(&format!("{}-t", batch.date)).unwrap();
        let (time, rest) = rest.split_once('-').unwrap();
        assert!(time.len() == 6 && time.bytes().all(|b| b.is_ascii_digit()), "{}", batch.id);
        assert!(rest.starts_with("0123456789ab-"), "{}", batch.id);
        assert_eq!(batch.time.as_ref().unwrap().replace(':', ""), time);
        assert_eq!(batch.schema, BATCH_SCHEMA);
        let text = std::fs::read_to_string(to.join(format!("{}.json", batch.id))).unwrap();
        assert_eq!(serde_json::from_str::<Batch>(&text).unwrap(), batch);
        assert_eq!(text.lines().count(), 2 + batch.runs.len(), "one run on each line");
        assert_eq!([batch.runs[0].pictures, batch.runs[1].pictures], [2, 0]);
        let media = batch.media.unwrap();
        let tar = std::fs::read(to.join(format!("{}.tar", batch.id))).unwrap();
        assert_eq!(media.bytes, tar.len() as u64);
        assert!(tar.starts_with(b"with-usa-12345678/0.jpg\0"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn results_need_no_pictures() {
        let (to, dir) = folder("no-pictures");
        let found = vec![Found { run: run("a"), pictures: Vec::new() }];
        let batch = written(&to, "0123456789ab", found).unwrap();
        assert!(batch.media.is_none());
        assert_eq!(std::fs::read_dir(&to).unwrap().count(), 1, "only the results are there");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_is_written_of_what_cannot_be_published() {
        let (to, dir) = folder("refused");
        let one = |title: &str, pictures| Found { run: run(title), pictures };
        let many = vec![PathBuf::from("a.jpg"); SHOWN + 1];
        for (commit, found) in [
            ("0123456789ab-dirty", vec![one("a", Vec::new())]),
            ("0123456789ab", Vec::new()),
            ("0123456789ab", vec![one("a", many)]),
            ("0123456789ab", vec![one("a", Vec::new()), one("a", Vec::new())]),
            ("0123456789ab", vec![one("Not A Word", Vec::new())]),
        ] {
            assert!(written(&to, commit, found).is_err());
            assert!(!to.exists());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn seconds_are_rounded_to_tenths() {
        assert_eq!([1.04, 1.06, 59.96].map(tenths), [1.0, 1.1, 60.0]);
    }
}
