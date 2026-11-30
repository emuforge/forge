//! Works on an emulator's compatibility database:
//!
//! - `forge check DIR` checks it, and says which batch is the newest;
//! - `forge upgrade DIR BATCH HH:MM:SS` gives a batch of version 1 the time (UTC) when its release
//!   was published, and changes nothing else in it;
//! - `forge media DIR` lists the pictures the site shows, a line each: the
//!   pack's SHA-256, its address, its size and the picture's name in it.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use forge_lab::{batch, data};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["upgrade", dir, name, time] = args[..] {
        return upgrade(Path::new(dir), name, time);
    }
    let (media, dir) = match args[..] {
        ["check", dir] => (false, dir),
        ["media", dir] => (true, dir),
        _ => {
            eprintln!(
                "usage: forge check DIR | forge media DIR | forge upgrade DIR BATCH HH:MM:SS"
            );
            return ExitCode::from(2);
        }
    };
    let db = match data::load(Path::new(dir)) {
        Ok(db) => db,
        Err(wrong) => {
            wrong.iter().for_each(|line| eprintln!("{line}"));
            return ExitCode::FAILURE;
        }
    };
    if !media {
        let runs: usize = db.batches.iter().map(|b| b.runs.len()).sum();
        let (titles, batches) = (db.titles.len(), db.batches.len());
        println!("{}: {titles} titles, {batches} batches, {runs} runs, all valid", db.emulator.id);
        if let Some(newest) = db.batches.last() {
            println!("the newest is {}, of commit {}", newest.id, newest.commit);
        }
        return ExitCode::SUCCESS;
    }
    for (folder, (batch, pictures)) in db.shown() {
        let Some(m) = &batch.media else { continue };
        for n in data::chosen(pictures.into()) {
            println!("{}\t{}\t{}\t{folder}/{n}.jpg", m.sha256, m.url, m.bytes);
        }
    }
    ExitCode::SUCCESS
}

fn upgrade(dir: &Path, name: &str, time: &str) -> ExitCode {
    // A batch's name, and never a path
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) {
        eprintln!("{}: not the name of a batch", name.escape_debug());
        return ExitCode::from(2);
    }
    match batch::upgrade(&dir.join("results").join(format!("{name}.json")), time) {
        Ok(batch) => {
            println!("{} says that it was made on {} at {time}", batch.id, batch.date);
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
