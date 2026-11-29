//! Works on an emulator's compatibility database:
//!
//! - `forge check DIR` checks it;
//! - `forge media DIR` lists the pictures the site shows, a line each: the
//!   pack's SHA-256, its address, its size and the picture's name in it.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use forge_lab::data;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (media, dir) = match args[..] {
        ["check", dir] => (false, dir),
        ["media", dir] => (true, dir),
        _ => {
            eprintln!("usage: forge check DIR | forge media DIR");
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
